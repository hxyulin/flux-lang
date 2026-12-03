//! Type inference for one body.

mod closure;
mod coerce;
mod solve;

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
    /// `field_derefs`), a `MethodCall`'s receiver (in its [`Method`] or
    /// `builtin_methods`), or the operand of `*`, itself one.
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
    /// The built-in methods of arrays and slices called, with how many
    /// references the receiver is dereferenced through first.
    pub builtin_methods: ArenaMap<Expr, (BuiltinMethod, u32)>,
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

/// A method of arrays and slices built into the compiler, until `core`
/// can define it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinMethod {
    /// `len`
    Len,
    /// `is_empty`
    IsEmpty,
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
        const_context: (data.is_const && !data.do_not_const_check).then_some("constant functions"),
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
    let ret = ctx.normalize(sig.ret, origin);
    ctx.ret = ret;
    for (i, &pat) in body.lists[body.params].iter().enumerate() {
        let ty = sig.params.get(i).copied().unwrap_or(Ty::ERROR);
        let ty = ctx.normalize(ty, origin);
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
            "statics"
        } else {
            "constants"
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
    let ret = ctx.normalize(ret, data.def_range);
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
    /// "constants" or "constant functions", where only `const fn`s may be
    /// called.
    const_context: Option<&'static str>,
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
            env_projections: owner.env_projections,
            caller_projections: owner.caller_projections,
            self_trait: owner.self_trait,
            projections: Vec::new(),
            registered_impl_projections: FxHashSet::default(),
            definite_impl_projection_checks: FxHashMap::default(),
            normalizing: Vec::new(),
            obligations: Vec::new(),
            deferred_auto_traits: Vec::new(),
            auto_trait_paths: Vec::new(),
            reported_unmet: FxHashSet::default(),
            written_wf: FxHashSet::default(),
            signature_wf: FxHashSet::default(),
            deferred: Vec::new(),
            pending_try_returns: Vec::new(),
            try_outputs: Vec::new(),
            diverging_match_outputs: Vec::new(),
            unsizes: ArenaMap::new(),
            builtin_methods: ArenaMap::new(),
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

/// What `CStr::as_ptr` returns: `*const c_char`, which is `*const i8` on
/// both targets flux supports.
pub fn c_char_ptr() -> Ty {
    Ty::raw_ptr(Mutability::Not, Ty::int(IntTy::I8))
}

#[derive(Debug, Clone, Copy)]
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
        context: &'static str,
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
    /// In a constant or `const fn`: what to call it in E0015.
    const_context: Option<&'static str>,
    // Const rules apply at the operator's expression, including inline consts
    // and runtime closure bodies nested inside a constant.
    const_operators: ArenaMap<Expr, &'static str>,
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
    env_projections: Vec<crate::Projection>,
    /// Equalities from caller proofs only, retaining owner provenance.
    caller_projections: Vec<crate::Projection>,
    /// In a trait's `impl` block, its trait: `Self::Out` is its type.
    self_trait: Option<crate::TraitRef>,
    /// Associated types whose `Self` is not known yet, each standing for
    /// a variable until it is.
    projections: Vec<solve::PendingProjection>,
    /// Selected impl equalities already registered for fully known arguments.
    registered_impl_projections: FxHashSet<(flux_hir::ImplId, crate::GenericArgs)>,
    /// Definite equality checks on closed inputs in this body's caller environment.
    definite_impl_projection_checks: FxHashMap<(flux_hir::ImplId, crate::GenericArgs), bool>,
    /// The associated types being normalized, innermost last: one met
    /// again within its own normalization is rustc's overflow (E0275).
    normalizing: Vec<crate::ty::AliasTy>,
    /// Trait obligations not yet met.
    obligations: Vec<Obligation>,
    deferred_auto_traits: Vec<Obligation>,
    auto_trait_paths: Vec<(Predicate, Option<u32>)>,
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
    builtin_methods: ArenaMap<Expr, (BuiltinMethod, u32)>,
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

    fn overflowing_literal(&mut self, expr: ExprId, range: TextRange, message: String) {
        let level =
            self.source_map
                .lint_node(expr)
                .map_or(flux_hir::LintLevel::Deny, |(file, node)| {
                    self.items
                        .lint_level(self.module, file, node, "overflowing_literals")
                });
        match level {
            flux_hir::LintLevel::Allow => {}
            flux_hir::LintLevel::Expect => {
                if let Some((file, node)) = self.source_map.lint_node(expr) {
                    self.items.fulfill_lint_expectation(
                        self.module,
                        file,
                        node,
                        "overflowing_literals",
                    );
                }
            }
            flux_hir::LintLevel::Warn => self.warnings.push(Diagnostic::new(range, message)),
            flux_hir::LintLevel::Deny | flux_hir::LintLevel::Forbid => self.error(range, message),
        }
    }

    // Variables and unification.

    fn new_var(&mut self, int: bool, origin: TextRange) -> Ty {
        let var = InferVar(self.vars.len() as u32);
        self.vars.push((
            VarValue::Unknown {
                int,
                float: false,
                diverging: false,
            },
            origin,
        ));
        Ty::infer(var)
    }

    /// Gives `var` value `value`, for an open probe to undo.
    fn set_var(&mut self, var: InferVar, value: VarValue) {
        let slot = &mut self.vars[var.0 as usize].0;
        if self.undo_floor.is_some_and(|floor| (var.0 as usize) < floor) {
            self.undo.push((var.0, *slot));
        }
        *slot = value;
    }

    fn float_var(&self, var: InferVar) -> bool {
        matches!(
            self.vars[var.0 as usize].0,
            VarValue::Unknown { float: true, .. }
        )
    }
    fn accepts_var(&self, var: InferVar, ty: Ty) -> bool {
        (!self.unknown(var).0 || ty.as_int().is_some())
            && (!self.float_var(var) || ty.as_float().is_some())
    }
    fn new_float_var(&mut self, origin: TextRange) -> Ty {
        let ty = self.new_var(false, origin);
        let TyKind::Infer(var) = ty.kind() else {
            unreachable!()
        };
        self.set_var(
            var,
            VarValue::Unknown {
                int: false,
                float: true,
                diverging: false,
            },
        );
        ty
    }

    fn root(&mut self, var: InferVar) -> InferVar {
        match self.vars[var.0 as usize].0 {
            VarValue::Link(next) => {
                let root = self.root(next);
                self.set_var(var, VarValue::Link(root));
                root
            }
            _ => var,
        }
    }

    fn unknown(&self, var: InferVar) -> (bool, bool) {
        match self.vars[var.0 as usize].0 {
            VarValue::Unknown { int, diverging, .. } => (int, diverging),
            _ => unreachable!("roots of unresolved variables are unknown"),
        }
    }

    /// `ty` with a known variable at the top replaced by its value.
    fn shallow(&mut self, ty: Ty) -> Ty {
        let TyKind::Infer(var) = ty.kind() else {
            return ty;
        };
        let root = self.root(var);
        match self.vars[root.0 as usize].0 {
            VarValue::Known(ty) => self.shallow(ty),
            _ => Ty::infer(root),
        }
    }

    /// `ty` with every known variable replaced, at any depth.
    fn known(&mut self, ty: Ty) -> Ty {
        #[cfg(test)]
        solve::tests::resolution_step();
        let ty = self.shallow(ty);
        if !ty.has_infer() {
            return ty;
        }
        if let TyKind::FnPtr(sig) = ty.kind()
            && self.inferred_closure_pointers.contains(&ty)
        {
            let sig = sig.map(|ty| self.known(ty));
            if sig.inputs_output.iter().any(|ty| ty.has_infer()) {
                // Keep the inference identity until the binder recipe is ready.
                return ty;
            }
            return self.closure_pointer_type(sig);
        }
        if let TyKind::FnPtr(sig) = ty.kind()
            && let Some(defs) = self.inferred_item_pointers.get(&ty).cloned()
        {
            let sig = sig.map(|ty| self.known(ty));
            let args: Vec<_> = defs
                .iter()
                .map(|def| {
                    def.args
                        .iter()
                        .map(|&ty| self.known(ty))
                        .collect::<Vec<_>>()
                })
                .collect();
            if sig
                .inputs_output
                .iter()
                .chain(args.iter().flatten())
                .any(|ty| ty.has_infer())
            {
                // Keep the original identity until its region rows can be built.
                return ty;
            }
            return self.finish_inferred_item_pointer(sig, &defs, &args);
        }
        ty.map_children(|t| self.known(t))
    }

    /// Whether `ty` contains variable `var`.
    fn occurs(&mut self, var: InferVar, ty: Ty) -> bool {
        let ty = self.shallow(ty);
        match ty.kind() {
            TyKind::Infer(other) => self.root(other) == self.root(var),
            _ if !ty.has_infer() => false,
            _ => ty.children().any(|t| self.occurs(var, t)),
        }
    }

    /// Makes the opaque types of `function`, whose body this is,
    /// variables for their hidden types, with their bounds as
    /// obligations: what the body returns must meet them.
    fn hide_opaques(&mut self, function: FunctionId) {
        let (items, sigs) = (self.items, self.sigs);
        let decls = &items.functions[function].opaques;
        if decls.is_empty() {
            return;
        }
        let identity: Vec<Ty> = (self.generics.iter().enumerate())
            .map(|(i, &name)| Ty::param(i as u32, name))
            .collect();
        self.own_opaque_args = Ty::list(&identity);
        self.own_opaques = decls.iter().map(|d| self.new_var(false, d.range)).collect();
        let Some(opaque_sigs) = sigs.opaques.get(function) else {
            return;
        };
        for ((decl, sig), &var) in decls
            .iter()
            .zip(opaque_sigs.iter())
            .zip(&self.own_opaques.clone())
        {
            let mut args = identity.clone();
            args.push(var);
            for p in sig.predicates.iter() {
                self.register(p.subst(&args), decl.range, solve::ObligationKind::Bound);
            }
            for p in sig.projections.iter() {
                self.register_projection(p.subst(&args), decl.range);
            }
        }
    }

    /// `ty` with the body's own opaque types replaced by their hidden
    /// types' variables.
    fn reveal_own(&self, ty: Ty) -> Ty {
        if self.own_opaques.is_empty() || !ty.has_opaques() {
            return ty;
        }
        let owner = self.owner_fn;
        ty.map_opaques(&mut |o| {
            if Some(o.function) == owner && o.args == self.own_opaque_args {
                self.own_opaques[o.index as usize]
            } else {
                Ty::opaque(o)
            }
        })
    }

    /// Once the body is inferred, the hidden types of its opaque types;
    /// one nothing decided is a cycle (E0720).
    fn hidden_types(&mut self, reported: &mut FxHashSet<InferVar>) -> Vec<Ty> {
        let Some(function) = self.owner_fn else {
            return Vec::new();
        };
        let items = self.items;
        let vars = self.own_opaques.clone();
        let mut out = Vec::new();
        for (decl, var) in items.functions[function].opaques.iter().zip(vars) {
            let shallow = self.shallow(var);
            if let TyKind::Infer(v) = shallow.kind()
                && !self.unknown(v).0
            {
                if !self.tainted && self.diagnostics.is_empty() {
                    self.error(decl.range, "cannot resolve opaque type");
                }
                reported.insert(self.root(v));
                out.push(Ty::ERROR);
                continue;
            }
            out.push(self.resolve(var, reported));
        }
        out
    }

    fn unify(&mut self, a: Ty, b: Ty) -> bool {
        let (a, b) = (self.shallow(a), self.shallow(b));
        if a == b {
            return true;
        }
        match (a.kind(), b.kind()) {
            (TyKind::Error, _) | (_, TyKind::Error) => true,
            (TyKind::Infer(x), TyKind::Infer(y)) => {
                let ((xi, xd), (yi, yd)) = (self.unknown(x), self.unknown(y));
                let (xf, yf) = (self.float_var(x), self.float_var(y));
                if (xi || yi) && (xf || yf) {
                    return false;
                }
                self.set_var(x, VarValue::Link(y));
                self.set_var(
                    y,
                    VarValue::Unknown {
                        int: xi || yi,
                        float: xf || yf,
                        diverging: xd || yd,
                    },
                );
                true
            }
            (TyKind::Infer(var), _) => self.bind_var(var, b),
            (_, TyKind::Infer(var)) => self.bind_var(var, a),
            (TyKind::RawPtr(m, x), TyKind::RawPtr(n, y))
            | (TyKind::Ref(m, x), TyKind::Ref(n, y)) => m == n && self.unify(x, y),
            // The elements learn their type even if the lengths differ.
            (TyKind::Array(x, m), TyKind::Array(y, n)) => self.unify(x, y) && self.unify(m, n),
            (TyKind::Slice(x), TyKind::Slice(y)) => self.unify(x, y),
            (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
                // Every element is unified, even after a mismatch, so that
                // each learns what it can.
                let mut ok = xs.len() == ys.len();
                for (&x, &y) in xs.iter().zip(ys) {
                    ok &= self.unify(x, y);
                }
                ok
            }
            (TyKind::Adt(a, xs), TyKind::Adt(b, ys)) if a == b => {
                let mut ok = true;
                for (&x, &y) in xs.iter().zip(ys) {
                    ok &= self.unify(x, y);
                }
                ok
            }
            (TyKind::Closure(a, xs), TyKind::Closure(b, ys)) if a == b => {
                let mut ok = true;
                for (&x, &y) in xs.iter().zip(ys) {
                    ok &= self.unify(x, y);
                }
                ok
            }
            (TyKind::Alias(a), TyKind::Alias(b)) if a.trait_ == b.trait_ && a.name == b.name => {
                let mut ok = a.owner_lifetimes == b.owner_lifetimes
                    && a.family_lifetimes == b.family_lifetimes
                    && a.args.len() == b.args.len()
                    && a.family_args.len() == b.family_args.len();
                for (&x, &y) in a
                    .args
                    .iter()
                    .chain(a.family_args)
                    .zip(b.args.iter().chain(b.family_args))
                {
                    ok &= self.unify(x, y);
                }
                ok
            }
            (TyKind::Opaque(a), TyKind::Opaque(b))
                if (a.function, a.index) == (b.function, b.index) =>
            {
                let mut ok = true;
                for (&x, &y) in a.args.iter().zip(b.args) {
                    ok &= self.unify(x, y);
                }
                ok
            }
            (TyKind::FnPtr(x), TyKind::FnPtr(y)) => {
                let mut ok = x.is_variadic == y.is_variadic
                    && x.is_unsafe == y.is_unsafe
                    && x.abi == y.abi
                    && x.inputs_output.len() == y.inputs_output.len();
                for (&a, &b) in x.inputs_output.iter().zip(y.inputs_output) {
                    ok &= self.unify(a, b);
                }
                ok
            }
            (TyKind::FnDef(x), TyKind::FnDef(y)) if x.function == y.function => {
                let mut ok = true;
                for (&a, &b) in x.args.iter().zip(y.args) {
                    ok &= self.unify(a, b);
                }
                for (&a, &b) in x.sig.inputs_output.iter().zip(y.sig.inputs_output) {
                    ok &= self.unify(a, b);
                }
                ok
            }
            (TyKind::Dynamic(x), TyKind::Dynamic(y))
                if x.trait_ == y.trait_
                    && x.auto_traits == y.auto_traits
                    && x.assoc_names == y.assoc_names =>
            {
                let mut ok = true;
                for (&a, &b) in x
                    .args
                    .iter()
                    .chain(x.assoc_tys)
                    .zip(y.args.iter().chain(y.assoc_tys))
                {
                    ok &= self.unify(a, b);
                }
                ok
            }
            _ => false,
        }
    }

    fn bind_var(&mut self, var: InferVar, ty: Ty) -> bool {
        if !self.accepts_var(var, ty) {
            return false;
        }
        // A type that would contain itself (`x = Some(x)`) is no type.
        // A hidden type that does (`(f(),)` in `f`) is E0720.
        if ty.has_infer() && self.occurs(var, ty) {
            let root = self.root(var);
            let hidden = self.own_opaques.clone().into_iter().any(
                |h| matches!(self.shallow(h).kind(), TyKind::Infer(v) if self.root(v) == root),
            );
            if !hidden {
                return false;
            }
            let origin = self.vars[var.0 as usize].1;
            self.error(origin, "cannot resolve opaque type");
            self.set_var(root, VarValue::Known(Ty::ERROR));
            return true;
        }
        self.set_var(var, VarValue::Known(ty));
        true
    }

    /// Gives `expr`, and the blocks between it and the value it ends with,
    /// `blamed`, type `ty`: what a tuple has once its elements are
    /// coerced.
    fn retype(&mut self, mut expr: ExprId, blamed: ExprId, ty: Ty) {
        loop {
            self.expr_types.insert(expr, ty);
            match self.body.exprs[expr] {
                Expr::Block {
                    tail: Some(tail), ..
                } if expr != blamed => expr = tail,
                _ => return,
            }
        }
    }

    /// The expression a type mismatch in `expr` is best reported at: the
    /// value a block ends with rather than the whole block.
    fn blame(&self, expr: ExprId) -> ExprId {
        match self.body.exprs[expr] {
            Expr::Block {
                tail: Some(tail), ..
            } => self.blame(tail),
            _ => expr,
        }
    }

    /// Notes that `expr`'s context wants a value of type `ty`.
    fn expect(&mut self, expr: ExprId, ty: Ty) {
        let expr = self.blame(expr);
        self.expected.insert(expr, ty);
    }

    /// Unifies `ty`, the type of expression `expr` before its parts are
    /// inferred, with the type its context wants, if they can be.
    fn meet_expectation(&mut self, expr: ExprId, ty: Ty) {
        // Divergence is a coercion, not equality with an unconstrained result.
        if self.shallow(ty) == Ty::NEVER {
            return;
        }
        // The arguments determine an associated output such as Index::Output.
        // Equating its borrowed inference variable with the expected pointee
        // now would prevent a later deref coercion, for example &Vec<T> to &[T].
        if let TyKind::Ref(_, pointee) = self.shallow(ty).kind() {
            let pointee = self.shallow(pointee);
            if matches!(pointee.kind(), TyKind::Infer(_)) {
                for i in 0..self.projections.len() {
                    if self.shallow(self.projections[i].var) == pointee {
                        return;
                    }
                }
            }
        }
        // Pin::from has an unknown pointer type before its argument is inferred.
        // Keep that argument free to select the sized owner before unsizing.
        if let Some(&expected) = self.expected.get(expr)
            && let Some(pointee) = flux_solve::pin_pointee(self.items, self.known(expected))
            && self.sigs.is_unsized(pointee)
            && let Some(pointer) = flux_solve::pin_pointer(self.items, self.shallow(ty))
            && matches!(self.shallow(pointer).kind(), TyKind::Infer(_))
            && matches!(self.body.exprs[expr], Expr::Call { callee, .. }
            if self.calls.get(callee).is_some_and(|(function, _)| {
                let data = &self.items.functions[*function];
                let owner = match data.owner {
                    Some(flux_hir::Owner::Trait(trait_)) => Some(trait_),
                    Some(flux_hir::Owner::Impl(imp)) => self.sigs.impl_traits.get(imp).map(|tr| tr.trait_),
                    None => None,
                };
                data.name.as_str() == "from"
                    && owner.is_some_and(|trait_| self.items.traits[trait_].lang.is_some_and(|lang| lang.as_str() == "From"))
            }))
        {
            return;
        }
        // A Box, Arc, Rc or NonNull, possibly pinned, of an unsized type is wanted: its constructor still
        // makes a sized owner, coerced after, as rustc only hints
        // its arguments with what is wanted.
        if let Some(&expected) = self.expected.get(expr)
            && let Some((e, t)) = self.pinned_pointees(expected, ty).or_else(|| {
                flux_solve::box_pointee(self.shallow(expected))
                    .zip(flux_solve::box_pointee(self.shallow(ty)))
                    .or_else(|| {
                        crate::shared_pointees(self.items, self.shallow(expected), self.shallow(ty))
                    })
                    .or_else(|| {
                        crate::nonnull_pointee(self.items, self.shallow(expected))
                            .zip(crate::nonnull_pointee(self.items, self.shallow(ty)))
                    })
            })
            && self.sigs.is_unsized(self.shallow(e))
            && !self.sigs.is_unsized(self.shallow(t))
        {
            return;
        }
        // A borrow may unsize a freshly constructed struct after its fields
        // have been inferred. Do not turn the constructor's generic payload
        // into an unsized value before inferring its arguments.
        if let Some(&expected) = self.expected.get(expr)
            && let (TyKind::Adt(a, _), TyKind::Adt(b, _)) =
                (self.shallow(expected).kind(), self.shallow(ty).kind())
            && a == b
            && self.sigs.is_unsized(self.shallow(expected))
            && !self.sigs.is_unsized(self.shallow(ty))
        {
            return;
        }
        if let Some(&expected) = self.expected.get(expr)
            && self.can_unify(ty, expected)
        {
            self.unify(ty, expected);
        }
    }

    /// Whether `a` and `b` would unify, without unifying them.
    fn can_unify(&mut self, a: Ty, b: Ty) -> bool {
        let (a, b) = (self.shallow(a), self.shallow(b));
        if a == b {
            return true;
        }
        match (a.kind(), b.kind()) {
            (TyKind::Error, _) | (_, TyKind::Error) => true,
            (TyKind::Infer(a), TyKind::Infer(b)) => {
                !(self.unknown(a).0 && self.float_var(b) || self.float_var(a) && self.unknown(b).0)
            }
            (TyKind::Infer(var), _) => self.accepts_var(var, b),
            (_, TyKind::Infer(var)) => self.accepts_var(var, a),
            (TyKind::RawPtr(m, x), TyKind::RawPtr(n, y))
            | (TyKind::Ref(m, x), TyKind::Ref(n, y)) => m == n && self.can_unify(x, y),
            (TyKind::Array(x, m), TyKind::Array(y, n)) => {
                self.can_unify(m, n) && self.can_unify(x, y)
            }
            (TyKind::Slice(x), TyKind::Slice(y)) => self.can_unify(x, y),
            (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
                xs.len() == ys.len() && xs.iter().zip(ys).all(|(&x, &y)| self.can_unify(x, y))
            }
            (TyKind::Adt(a, xs), TyKind::Adt(b, ys)) => {
                a == b && xs.iter().zip(ys).all(|(&x, &y)| self.can_unify(x, y))
            }
            (TyKind::Closure(a, xs), TyKind::Closure(b, ys)) => {
                a == b && xs.iter().zip(ys).all(|(&x, &y)| self.can_unify(x, y))
            }
            (TyKind::Alias(a), TyKind::Alias(b)) => {
                a.trait_ == b.trait_
                    && a.name == b.name
                    && a.owner_lifetimes == b.owner_lifetimes
                    && a.family_lifetimes == b.family_lifetimes
                    && a.args.len() == b.args.len()
                    && a.family_args.len() == b.family_args.len()
                    && a.args
                        .iter()
                        .chain(a.family_args)
                        .zip(b.args.iter().chain(b.family_args))
                        .all(|(&x, &y)| self.can_unify(x, y))
            }
            (TyKind::Opaque(a), TyKind::Opaque(b)) => {
                (a.function, a.index) == (b.function, b.index)
                    && a.args
                        .iter()
                        .zip(b.args)
                        .all(|(&x, &y)| self.can_unify(x, y))
            }
            (TyKind::FnPtr(x), TyKind::FnPtr(y)) => {
                x.is_variadic == y.is_variadic
                    && x.is_unsafe == y.is_unsafe
                    && x.abi == y.abi
                    && x.inputs_output.len() == y.inputs_output.len()
                    && (x.inputs_output.iter().zip(y.inputs_output))
                        .all(|(&a, &b)| self.can_unify(a, b))
            }
            (TyKind::FnDef(x), TyKind::FnDef(y)) => {
                x.function == y.function
                    && x.args
                        .iter()
                        .zip(y.args)
                        .all(|(&a, &b)| self.can_unify(a, b))
            }
            (TyKind::Dynamic(x), TyKind::Dynamic(y)) => {
                x.trait_ == y.trait_
                    && x.auto_traits == y.auto_traits
                    && x.assoc_names == y.assoc_names
                    && x.args
                        .iter()
                        .chain(x.assoc_tys)
                        .zip(y.args.iter().chain(y.assoc_tys))
                        .all(|(&a, &b)| self.can_unify(a, b))
            }
            _ => false,
        }
    }

    /// A type for messages: known variables replaced, `{integer}` for an
    /// integer variable and `_` for any other.
    fn describe(&mut self, ty: Ty) -> String {
        let ty = self.shallow(ty);
        match ty.kind() {
            TyKind::Infer(var) if self.float_var(var) => "{float}".to_owned(),
            TyKind::Infer(var) => match self.unknown(var) {
                (true, _) => "{integer}".to_owned(),
                _ => "_".to_owned(),
            },
            TyKind::RawPtr(m, pointee) => {
                let m = if m == Mutability::Mut { "mut" } else { "const" };
                format!("*{m} {}", self.describe(pointee))
            }
            TyKind::Ref(m, pointee) => {
                let m = if m == Mutability::Mut { "mut " } else { "" };
                format!("&{m}{}", self.describe(pointee))
            }
            TyKind::Array(elem, len) => {
                format!("[{}; {}]", self.describe(elem), self.describe(len))
            }
            TyKind::Slice(elem) => format!("[{}]", self.describe(elem)),
            TyKind::Tuple(elements) if !elements.is_empty() => {
                let elements: Vec<String> = elements.iter().map(|&e| self.describe(e)).collect();
                if elements.len() == 1 {
                    format!("({},)", elements[0])
                } else {
                    format!("({})", elements.join(", "))
                }
            }
            TyKind::Adt(adt, args) if !args.is_empty() => {
                let args = flux_ty_ir::ty::adt_display_args(adt.strukt, args);
                if args.is_empty() {
                    return adt.name.to_string();
                }
                let args: Vec<String> = args.iter().map(|&a| self.describe(a)).collect();
                format!("{}<{}>", adt.name, args.join(", "))
            }
            TyKind::FnPtr(sig) => self.describe_sig(sig),
            TyKind::FnDef(def) => {
                let mut text = format!("{} {{{}", self.describe_sig(def.sig), def.name);
                if !def.args.is_empty() {
                    let args: Vec<String> = def.args.iter().map(|&a| self.describe(a)).collect();
                    text.push_str(&format!("::<{}>", args.join(", ")));
                }
                text.push('}');
                text
            }
            TyKind::Alias(alias) => {
                let args: Vec<String> = alias.args.iter().map(|&a| self.describe(a)).collect();
                let trait_args = if args.len() > 1 {
                    format!("<{}>", args[1..].join(", "))
                } else {
                    String::new()
                };
                let family_args: Vec<String> =
                    std::iter::repeat_n("'_".to_owned(), alias.family_lifetimes as usize)
                        .chain(alias.family_args.iter().map(|&a| self.describe(a)))
                        .collect();
                let family = if family_args.is_empty() {
                    String::new()
                } else {
                    format!("<{}>", family_args.join(", "))
                };
                format!(
                    "<{} as {}{trait_args}>::{}{family}",
                    args[0], alias.trait_name, alias.name
                )
            }
            _ => ty.to_string(),
        }
    }

    /// `fn(A, B) -> R` for messages, as [`Self::describe`] describes
    /// types.
    fn describe_sig(&mut self, sig: crate::FnSigTy) -> String {
        let mut params: Vec<String> = sig.params().iter().map(|&p| self.describe(p)).collect();
        if sig.is_variadic {
            params.push("...".into());
        }
        let unsafety = if sig.is_unsafe { "unsafe " } else { "" };
        let abi = match sig.abi {
            flux_hir::Abi::Rust => String::new(),
            abi => format!("extern \"{}\" ", abi.name()),
        };
        let mut text = format!("{unsafety}{abi}fn({})", params.join(", "));
        if self.shallow(sig.ret()) != Ty::UNIT {
            text.push_str(&format!(" -> {}", self.describe(sig.ret())));
        }
        text
    }

    fn mismatch(&mut self, expected: Ty, actual: Ty, range: TextRange) {
        if let (TyKind::Array(x, want), TyKind::Array(y, got)) =
            (self.shallow(expected).kind(), self.shallow(actual).kind())
            && let (want, got) = (self.shallow(want), self.shallow(got))
            && !self.can_unify(want, got)
            && self.can_unify(x, y)
        {
            self.error(
                range,
                format!(
                    "mismatched types: expected an array with a size of {want}, found one with a size of {got}"
                ),
            );
            return;
        }
        // The unknown parts are not reported again.
        let mut unknown = Vec::new();
        self.unknown_vars(expected, &mut unknown);
        self.unknown_vars(actual, &mut unknown);
        for var in unknown {
            let root = self.root(var);
            self.reported_vars.insert(root);
        }
        // An opaque type is "opaque type" there, as rustc names it.
        let mut name = |ty: Ty| match self.shallow(ty).kind() {
            TyKind::Opaque(_) => "opaque type".to_owned(),
            _ => format!("`{}`", self.describe(ty)),
        };
        let (expected, actual) = (name(expected), name(actual));
        self.error(
            range,
            format!("mismatched types: expected {expected}, found {actual}"),
        );
    }

    fn resolve_type_ref(&mut self, ty_ref: TypeRefId) -> Ty {
        self.resolve_body_type(ty_ref, false, false)
    }

    fn resolve_body_type(&mut self, ty_ref: TypeRefId, local: bool, argument: bool) -> Ty {
        self.resolve_body_type_with(ty_ref, local, argument, false)
    }

    fn resolve_body_type_with(
        &mut self,
        ty_ref: TypeRefId,
        local: bool,
        argument: bool,
        infer_path_lifetimes: bool,
    ) -> Ty {
        self.type_modules.insert(ty_ref, self.module);
        let range = self
            .source_map
            .types
            .get(ty_ref)
            .copied()
            .unwrap_or_default();
        let self_supertraits =
            flux_solve::traits::associated_self_bounds(self.sigs, self.self_trait, self.self_ty);
        let inherited_proof = flux_solve::traits::RigidSolver::new(
            self.items,
            self.sigs,
            &self.param_env,
            &self.caller_projections,
            &self.unsized_params,
        );
        let self_inherited_types = flux_solve::traits::associated_self_types(
            self.items,
            self.sigs,
            &self_supertraits,
            Some(&inherited_proof),
        );
        let scope = TypeScope {
            opaque_self: None,
            self_ty: self.self_ty,
            self_impl: self.owner_fn.and_then(|f| self.items.impl_of(f)),
            self_supertraits: &self_supertraits,
            self_inherited_types: &self_inherited_types,
            generics: &self.generics,
            consts: &self.const_params,
            signature_of: None,
            in_fn_pointer: false,
            defer_projection_sizes: false,
            size_sigs: Some(self.sigs),
            in_trait_bound: false,
            in_associated_output_bound: false,
            bounds: &self.param_env,
            lifetime_bounds: &[],
            self_trait: self.self_trait,
            self_types: &[],
            defaults: Some(&self.sigs.trait_defaults),
            struct_fields: Some(&self.sigs.structs),
            lens: Some(&self.lens),
            function: None,
            unsized_params: &self.unsized_params,
        };
        let ty = resolve_or_report_with(
            self.items,
            self.module,
            &self.body.types[ty_ref],
            scope,
            range,
            &mut self.diagnostics,
            infer_path_lifetimes,
        );
        self.check_written_lifetimes(ty_ref, ty, local, argument);
        let ty = self.fill_placeholders(ty, range);
        if (infer_path_lifetimes
            || (ty.has_infer()
                && matches!(&self.body.types[ty_ref], flux_hir::TypeRef::Path(path) if path.qself.is_some())))
            && let TyKind::Alias(alias) = ty.kind()
        {
            self.body_aliases.insert(ty_ref, alias);
        }
        if ty.has_aliases() {
            let body = self.body;
            self.require_alias_traits(ty, Some(&body.types[ty_ref]), range);
        }
        let ty = self.normalize(ty, range);
        self.register_wf(ty, range, true);
        ty
    }

    /// Checks the lifetimes written in type `ty_ref` of the body, which
    /// resolved to `ty`: each must be in scope, and a struct's as many
    /// as it has. Elided ones are inferred by the borrow checker; flux
    /// enforces explicit static and represented enclosing-binder annotations in MIR.
    fn check_written_lifetimes(&mut self, ty_ref: TypeRefId, ty: Ty, local: bool, argument: bool) {
        let written = &self.body.types[ty_ref];
        let mut found = Vec::new();
        crate::regions::lifetimes_in(written, &mut found);
        if found.is_empty() {
            return;
        }
        let mut names: Vec<Option<Symbol>> = Vec::new();
        let mut declared = Vec::new();
        let owner = match self.owner_fn {
            Some(f) => self.items.functions[f].owner,
            None => match self.closure_owner {
                crate::ClosureOwner::Const(konst) => self.items.consts[konst].owner,
                crate::ClosureOwner::Function(_) => None,
            },
        };
        let owner_lifetimes = self
            .items
            .owner_generics(owner)
            .map_or(0, |g| g.lifetimes.len());
        for generics in self
            .items
            .owner_generics(owner)
            .into_iter()
            .chain(self.owner_fn.map(|f| &self.items.functions[f].generics))
        {
            names.extend(generics.lifetimes.iter().map(|l| Some(l.name)));
            declared.extend(
                generics
                    .lifetimes
                    .iter()
                    .map(|l| crate::regions::LifetimeName {
                        name: Some(l.name),
                        range: l.range,
                    }),
            );
        }
        // An impl self type may add anonymous owner regions after its named
        // lifetimes. Method lifetimes follow the complete owner prefix, not
        // just the number of lifetimes written in the impl's generic list.
        let metadata = self.owner_fn.and_then(|f| self.sigs.regions.fns.get(f));
        let represented_owner = metadata.is_some_and(|metadata| {
            let owner = metadata.owner as usize;
            owner >= owner_lifetimes
                && metadata.names.get(..owner_lifetimes) == Some(&declared[..owner_lifetimes])
                && metadata
                    .names
                    .get(owner..owner + declared.len() - owner_lifetimes)
                    == Some(&declared[owner_lifetimes..])
        });
        if represented_owner {
            names = metadata
                .unwrap()
                .names
                .iter()
                .map(|name| name.name)
                .collect();
        }
        let mut walker = self.body_walker();
        walker.names = names;
        walker.body = local || argument;
        walker.infer_objects = local || argument;
        walker.scope = TypeScope {
            self_ty: self.self_ty,
            self_impl: walker.scope.self_impl,
            generics: &self.generics,
            consts: &self.const_params,
            bounds: &self.param_env,
            defaults: Some(&self.sigs.trait_defaults),
            struct_fields: Some(&self.sigs.structs),
            ..TypeScope::default()
        };
        let regions = walker.regions(written, ty);
        let errors = std::mem::take(&mut walker.errors);
        // Local named rows already flow through let_regions into MIR's
        // annotation constraints, including closures whose annotations retain
        // the enclosing function's binder identity in MIR.
        let represented_local = local
            && represented_owner
            && metadata.is_some_and(|metadata| {
                regions.len() == crate::regions::slots(self.items, ty)
                    && regions.iter().all(|r| match *r {
                        crate::regions::Region::Erased | crate::regions::Region::Static => true,
                        crate::regions::Region::Param(index) => {
                            (index as usize) < metadata.names.len()
                        }
                        crate::regions::Region::Late(_) => false,
                    })
            });
        let unsupported = errors.is_empty()
            && !represented_local
            && regions.iter().any(|&r| {
                r != crate::regions::Region::Erased
                    && !(local && r == crate::regions::Region::Static)
            });
        for (range, message) in errors {
            self.error(range, message);
        }
        if unsupported
            && !argument
            && let Some(l) = found
                .iter()
                .find(|l| !l.is_anonymous() && !(local && l.is_static()))
        {
            self.error(
                l.range,
                "named lifetimes in types in bodies are not supported yet",
            );
        }
    }

    /// [`InferenceResult::expr_regions`], after reporting the lifetime
    /// arguments of expression paths that flux cannot relate to regions:
    /// on functions and methods themselves, on traits and in patterns, and
    /// on constants whose owner lifetimes cannot be erased.
    fn constructor_regions(
        &mut self,
        calls: &ArenaMap<Expr, Instance>,
        consts: &ArenaMap<Expr, ConstInstance>,
        const_arg_regions: &ArenaMap<Expr, crate::regions::TypeArgRegions>,
    ) -> ArenaMap<Expr, Box<[crate::regions::Region]>> {
        const UNSUPPORTED: &str = "lifetime arguments in expressions are not supported yet";
        let body = self.body;
        let mut call_of = FxHashMap::default();
        for (expr, data) in body.exprs.iter() {
            if let Expr::Call { callee, .. } = data {
                call_of.insert(*callee, expr);
            }
        }
        let mut out = ArenaMap::new();
        for (expr, generics) in body.generic_args.iter() {
            let (item, ty) = (generics.item.as_ref(), generics.ty.as_ref());
            let named_call = item.is_some_and(|item| !item.lifetimes.is_empty())
                && (call_of.contains_key(&expr)
                    || matches!(body.exprs[expr], Expr::MethodCall { .. }))
                && calls.get(expr).is_some_and(|instance| {
                    crate::regions::named_call_lifetimes(self.items, self.sigs, instance.function)
                        .is_some()
                });
            // Which of the path's argument lists are related to regions, as
            // the constructor's type or an inherent function's self type.
            let (item_ok, ty_ok) = match body.exprs[expr] {
                Expr::Record { .. } | Expr::Path(Res::Struct(_) | Res::Variant(..))
                    if !generics.self_type =>
                {
                    // `instantiate_adt` takes the item's, else the type's.
                    let written = item.or(ty);
                    let constructor_ty = generics.qualified_constructor.or(generics.alias);
                    let value = match body.exprs[expr] {
                        Expr::Record { .. } => Some(expr),
                        _ => call_of.get(&expr).copied().or_else(|| {
                            let ty = self.expr_types.get(expr).copied();
                            ty.filter(|t| matches!(t.kind(), TyKind::Adt(..)))
                                .map(|_| expr)
                        }),
                    };
                    let value_ty = value.and_then(|v| self.expr_types.get(v).copied());
                    if let (Some(value), Some(value_ty)) = (value, value_ty) {
                        let regions = if let Some(constructor_ty) = constructor_ty {
                            self.written_type_regions(constructor_ty, value_ty)
                        } else {
                            written.and_then(|written| self.written_adt_regions(written, value_ty))
                        };
                        if let Some(regions) = regions
                            && regions.iter().any(|r| *r != crate::regions::Region::Erased)
                        {
                            out.insert(value, regions);
                        }
                    } else if value.is_none() {
                        let mut lifetimes =
                            written.map_or_else(Vec::new, |w| self.written_lifetimes(w));
                        if let Some(constructor_ty) = constructor_ty {
                            crate::regions::lifetimes_in(
                                &body.types[constructor_ty],
                                &mut lifetimes,
                            );
                        }
                        if lifetimes.iter().any(|l| !l.is_anonymous()) {
                            let message = "lifetimes in function item values are not supported yet";
                            self.report_walker_errors(vec![(self.range(expr), message.to_owned())]);
                        }
                    }
                    (item.is_some(), item.is_none())
                }
                // The self type's are in `call_regions`.
                Expr::Path(Res::Function(_)) => (
                    named_call,
                    calls
                        .get(expr)
                        .is_some_and(|i| self.items.impl_of(i.function).is_some()),
                ),
                Expr::MethodCall { .. } => (named_call, false),
                // Written in the path's type, which `call_regions` has, or
                // reported where it is resolved.
                Expr::Path(Res::Assoc { trait_: None, .. }) => (named_call, true),
                Expr::Path(Res::Assoc { .. }) if const_arg_regions.get(expr).is_some() => {
                    (false, true)
                }
                // The trait's, which `call_regions` has at a call of one of
                // its functions.
                Expr::Path(Res::Assoc {
                    trait_: Some(t), ..
                }) if calls.get(expr).is_some_and(|i| {
                    self.items.functions[i.function].owner == Some(flux_hir::Owner::Trait(t))
                }) =>
                {
                    (named_call, true)
                }
                Expr::Path(Res::Assoc { .. }) => (named_call, false),
                _ => (false, false),
            };
            for (args, ok) in [(item, item_ok), (ty, ty_ok)] {
                if let Some(args) = args
                    && !ok
                    && let (Some(first), Some(last)) =
                        (args.lifetimes.first(), args.lifetimes.last())
                {
                    self.error(
                        TextRange::new(first.range.start(), last.range.end()),
                        UNSUPPORTED,
                    );
                }
            }
            // A by-name constant's owner arguments have no region rows.
            if let Expr::Path(Res::Const(_)) = body.exprs[expr]
                && let Some(ty) = ty
            {
                let mut found = Vec::new();
                for &t in &ty.types {
                    crate::regions::lifetimes_in(&body.types[t], &mut found);
                }
                if let Some(l) = found.iter().find(|l| !l.is_anonymous()) {
                    self.error(
                        l.range,
                        "named lifetimes in types in bodies are not supported yet",
                    );
                }
            }
        }
        for (expr, data) in body.exprs.iter() {
            if let Expr::Record {
                target: RecordTarget::Associated(written),
                ..
            } = data
                && let Some(&ty) = self.expr_types.get(expr)
                && !ty.has_error()
                && crate::regions::slots(self.items, ty) != 0
            {
                let range = self
                    .source_map
                    .types
                    .get(*written)
                    .copied()
                    .unwrap_or_default();
                if let Some(row) = self.self_family_record_regions(*written, ty) {
                    if row.iter().any(|&r| r != crate::regions::Region::Erased) {
                        out.insert(expr, row);
                    }
                } else {
                    self.error(
                        range,
                        "lifetimes in associated record constructors are not supported yet",
                    );
                }
            }
            // Constant operands carry static regions. Check the written
            // owner before allowing an associated constant to use that model.
            if let Expr::Path(Res::Assoc {
                ty: Some(written), ..
            }) = data
                && calls.get(expr).is_none()
                && const_arg_regions.get(expr).is_none()
            {
                let mut found = Vec::new();
                crate::regions::lifetimes_in(&body.types[*written], &mut found);
                if let Some(l) = found.iter().find(|l| !l.is_anonymous())
                    && !consts.get(expr).is_some_and(|instance| {
                        self.constant_owner_regions_hold(*written, *instance, &found)
                    })
                {
                    self.error(
                        l.range,
                        "named lifetimes in types in bodies are not supported yet",
                    );
                }
            }
        }
        for (_, generics) in body.pat_generic_args.iter() {
            for args in [&generics.item, &generics.ty].into_iter().flatten() {
                if let (Some(first), Some(last)) = (args.lifetimes.first(), args.lifetimes.last()) {
                    self.error(
                        TextRange::new(first.range.start(), last.range.end()),
                        "lifetime arguments in patterns are not supported yet",
                    );
                }
            }
        }
        out
    }

    /// Transfer the selected family's lifetimes to the record. An inherited
    /// family needs a definite impl whose header has no unresolved inputs.
    fn self_family_record_regions(
        &self,
        written: TypeRefId,
        ty: Ty,
    ) -> Option<Box<[crate::regions::Region]>> {
        use crate::regions::Region;
        let function = self.owner_fn?;
        let enclosing = self.items.impl_of(function)?;
        let &alias = self.body_aliases.get(written)?;
        let flux_hir::TypeRef::Path(path) = &self.body.types[written] else {
            return None;
        };
        let &[prefix, name] = path.segments.as_ref() else {
            return None;
        };
        if prefix != flux_intern::kw::SelfUpper
            || path.qself.is_some()
            || path.anchor != flux_hir::PathAnchor::Plain
        {
            return None;
        }
        if name != alias.name || !alias.family_args.is_empty() {
            return None;
        }
        let imp = if self.items.impls[enclosing].trait_ == Some(alias.trait_) {
            enclosing
        } else {
            if alias.owner_lifetimes != 0
                || !alias.args.iter().all(|&ty| {
                    !ty.has_infer() && crate::regions::is_closed_region_free(self.items, ty)
                })
            {
                return None;
            }
            let proof = flux_solve::traits::RigidSolver::new(self.items, self.sigs, &[], &[], &[]);
            let (imp, args) = proof.select_impl(flux_solve::traits::alias_predicate(alias))?;
            let rows = self.sigs.regions.impls.get(imp)?;
            if !args.is_empty()
                || !rows.names.is_empty()
                || !rows.bounds.is_empty()
                || !rows.projection_bounds.is_empty()
                || rows.bound_selfs.iter().any(|row| !row.is_empty())
                || rows.bound_traits.iter().any(|row| {
                    row.bound != 0
                        || !row.lifetimes.is_empty()
                        || row.args.iter().any(|row| !row.is_empty())
                })
            {
                return None;
            }
            imp
        };
        let metadata = self.sigs.regions.impls.get(imp)?;
        let args = path.args(1);
        let declaration = self.sigs.regions.traits.get(alias.trait_)?;
        let (_, declaration) = declaration.families.iter().find(|(n, _)| *n == name)?;
        let (_, family) = metadata.families.iter().find(|(n, _)| *n == name)?;
        let &(_, output) = self
            .sigs
            .impl_types
            .get(imp)?
            .iter()
            .find(|(n, _)| *n == name)?;
        let definition = self.items.impls[imp]
            .types
            .iter()
            .find(|ty| ty.name == name)?;
        let signature = self.sigs.regions.fns.get(function)?;
        if !definition.generics.params.is_empty()
            || args.is_some_and(|args| !args.types.is_empty())
            || alias.family_lifetimes as usize != definition.generics.lifetimes.len()
            || !declaration.outlives.is_empty()
            || !family.outlives.is_empty()
            || !family.selections.is_empty()
            || output != ty
            || family.value.len() != crate::regions::slots(self.items, ty)
            || family.owner as usize != metadata.names.len()
            || signature.names.get(..family.owner as usize) != Some(metadata.names.as_ref())
        {
            return None;
        }
        let mut walker = self.body_walker();
        let local: Vec<_> = match args {
            Some(args) if !args.lifetimes.is_empty() => args
                .lifetimes
                .iter()
                .map(|&arg| walker.named(arg))
                .collect(),
            _ => vec![Region::Erased; alias.family_lifetimes as usize],
        };
        if !walker.errors.is_empty() {
            return None;
        }
        family
            .value
            .iter()
            .map(|&region| match region {
                Region::Static => Some(Region::Static),
                Region::Param(index) if index < family.owner => Some(region),
                Region::Param(index) => {
                    let chosen = local.get((index - family.owner) as usize).copied()?;
                    // Fresh annotation slots are independent. A repeated
                    // family lifetime needs one shared choice.
                    (chosen != Region::Erased
                        || family.value.iter().filter(|&&r| r == region).count() == 1)
                        .then_some(chosen)
                }
                Region::Erased | Region::Late(_) => None,
            })
            .collect()
    }

    /// Check a written constant owner before lowering the result as a
    /// constant operand with static regions.
    fn constant_owner_regions_hold(
        &self,
        written: TypeRefId,
        instance: ConstInstance,
        lifetimes: &[LifetimeRef],
    ) -> bool {
        use crate::regions::{Outlives, Region};
        let (imp, impl_args, owner, predicate) = match self.items.consts[instance.konst].owner {
            Some(flux_hir::Owner::Impl(imp)) => {
                let Some(&template) = self.sigs.impls.get(imp) else {
                    return false;
                };
                (imp, instance.args, template.subst(instance.args), None)
            }
            Some(flux_hir::Owner::Trait(trait_)) => {
                let trait_data = &self.items.traits[trait_];
                let Some(trait_sig) = self.sigs.traits.get(trait_) else {
                    return false;
                };
                if !trait_sig.header_projections.is_empty()
                    || !trait_sig.supertraits.is_empty()
                    || self
                        .sigs
                        .trait_predicates
                        .get(trait_)
                        .is_some_and(|p| !p.is_empty())
                    || instance.args.len() != 1 + trait_data.generics.len()
                    || !instance.args[1..].iter().copied().all(|ty| {
                        crate::regions::slots(self.items, ty) == 0
                            && self.closed_const_owner_type(ty)
                    })
                {
                    return false;
                }
                let goal = flux_solve::traits::trait_self_predicate(self.items, trait_)
                    .subst(instance.args);
                let Some((imp, args)) =
                    flux_solve::traits::select_definite_impl(self.items, self.sigs, goal)
                else {
                    return false;
                };
                (imp, Ty::list(&args), goal.self_ty, Some(goal))
            }
            None => return false,
        };
        let Some(block) = self.sigs.regions.impls.get(imp) else {
            return false;
        };
        let represented = |&region| match region {
            Region::Static => true,
            Region::Param(index) => (index as usize) < block.names.len(),
            Region::Erased | Region::Late(_) => false,
        };
        if block.self_ty.len() != crate::regions::slots(self.items, self.sigs.impls[imp])
            || !block.self_ty.iter().all(represented)
            || (predicate.is_none() && !block.trait_lifetimes.is_empty())
            || block.trait_args.iter().any(|row| !row.is_empty())
            || block.header_selections.iter().any(|row| !row.is_empty())
            || !block.projection_bounds.is_empty()
            || !crate::regions::closed_impl_predicates_hold(self.items, self.sigs, imp, impl_args)
            || self
                .sigs
                .impl_projections
                .get(imp)
                .is_some_and(|p| !p.is_empty())
        {
            return false;
        }
        if !matches!(owner.kind(), TyKind::Adt(..) | TyKind::Ref(..))
            || !self.closed_const_owner_type(owner)
        {
            return false;
        }

        let mut walker = self.body_walker();
        let constant_impl = match self.closure_owner {
            crate::ClosureOwner::Const(konst) => self.items.consts[konst]
                .owner
                .and_then(flux_hir::Owner::as_impl)
                .and_then(|imp| self.sigs.regions.impls.get(imp)),
            crate::ClosureOwner::Function(_) => None,
        };
        if let Some(caller) = constant_impl {
            walker.names = caller.names.iter().map(|n| n.name).collect();
        }
        walker.infer_unknown_owners = false;
        walker.expand_alias_selections = true;
        walker.selections = Some(Vec::new());
        walker.module = self
            .type_modules
            .get(written)
            .copied()
            .unwrap_or(self.module);
        let row = walker.regions(&self.body.types[written], owner);
        if row.is_empty()
            || !row
                .iter()
                .all(|r| matches!(r, Region::Static | Region::Param(_)))
            || !walker.errors.is_empty()
            || !walker.selected_inputs.is_empty()
            || walker.selections.is_some_and(|s| !s.is_empty())
        {
            return false;
        }
        if block.bounds.is_empty()
            && block.trait_lifetimes.is_empty()
            && row.iter().all(|&r| r == Region::Static)
            && lifetimes.iter().all(|l| l.is_static() || l.is_anonymous())
        {
            return true;
        }
        if row.len() != block.self_ty.len() || !self.constant_result_is_static(instance) {
            return false;
        }

        let assumptions = self
            .owner_fn
            .and_then(|f| self.sigs.regions.fns.get(f))
            .map(|f| &*f.outlives)
            .or_else(|| constant_impl.map(|i| &*i.outlives))
            .unwrap_or_default();
        let outlives = |a, b| {
            matches!(a, Region::Static | Region::Param(_))
                && matches!(b, Region::Static | Region::Param(_))
                && crate::regions::outlives_known(Outlives::Region(a, b), assumptions)
        };
        let mut bindings = vec![None; block.names.len()];
        for (&declared, &written) in block.self_ty.iter().zip(&row) {
            let required = match declared {
                Region::Param(i) => *bindings[i as usize].get_or_insert(written),
                r => r,
            };
            if !outlives(written, required) || !outlives(required, written) {
                return false;
            }
        }
        let map = |r| match r {
            Region::Param(i) => bindings.get(i as usize).copied().flatten(),
            Region::Static => Some(r),
            _ => None,
        };
        if !block.bounds.iter().all(|bound| {
            matches!(*bound, Outlives::Region(a, b)
                if map(a).zip(map(b)).is_some_and(|(a, b)| outlives(a, b)))
        }) {
            return false;
        }
        let requirements = if let Some(predicate) = predicate {
            // The selected impl's trait lifetimes must follow from the
            // written Self occurrence. A lifetime absent from that
            // occurrence cannot be inferred from an erased constant value.
            let Some(trait_lifetimes) = block
                .trait_lifetimes
                .iter()
                .copied()
                .map(map)
                .collect::<Option<Box<_>>>()
            else {
                return false;
            };
            let regions = crate::regions::TraitRefRegions {
                lifetimes: trait_lifetimes,
                args: vec![Box::default(); predicate.trait_ref.args.len()].into(),
                ..Default::default()
            };
            let Some(requirements) = crate::regions::trait_requirements(
                self.items, self.sigs, &predicate, &row, &regions,
            ) else {
                return false;
            };
            requirements
        } else {
            let mut requirements = Vec::new();
            crate::regions::implied_outlives_with_static(
                self.items,
                self.sigs,
                owner,
                &row,
                Some(Region::Static),
                &mut requirements,
            );
            requirements
        };
        requirements
            .iter()
            .all(|requirement| matches!(*requirement, Outlives::Region(a, b) if outlives(a, b)))
    }

    /// Both the trait contract and the chosen definition must have a static
    /// result. Substitution must preserve the declared result's region slots.
    fn constant_result_is_static(&self, instance: ConstInstance) -> bool {
        let selected = flux_solve::traits::resolve_const(self.items, self.sigs, instance);
        [instance, selected].into_iter().all(|instance| {
            let Some(&template) = self.sigs.consts.get(instance.konst) else {
                return false;
            };
            let ty = template.subst(instance.args);
            self.closed_const_owner_type(ty)
                && self
                    .sigs
                    .regions
                    .consts
                    .get(instance.konst)
                    .is_some_and(|row| {
                        row.len() == crate::regions::slots(self.items, ty)
                            && row.iter().all(|r| *r == crate::regions::Region::Static)
                    })
        })
    }

    /// Check the type constructors for obligations that the erased
    /// well-formedness check cannot decide. All region slots are checked
    /// separately against the written type.
    fn closed_const_owner_type(&self, ty: Ty) -> bool {
        match ty.kind() {
            TyKind::Adt(adt, args) => {
                if self
                    .sigs
                    .struct_predicates
                    .get(adt.strukt)
                    .is_some_and(|p| !p.is_empty())
                    || self
                        .sigs
                        .struct_projections
                        .get(adt.strukt)
                        .is_some_and(|p| !p.is_empty())
                {
                    return false;
                }
                let params = &self.items.structs[adt.strukt].generics.params;
                return args.len() == params.len()
                    && args.iter().zip(params).all(|(&arg, param)| {
                        if param.is_const() {
                            // A symbolic const argument selects a value, but
                            // contributes no type or lifetime obligation.
                            matches!(arg.kind(), TyKind::Param(_) | TyKind::Value(_))
                        } else {
                            self.closed_const_owner_type(arg)
                        }
                    });
            }
            TyKind::Dynamic(object) => {
                if crate::fn_trait_kind(self.items, object.trait_).is_none()
                    || ty
                        .children()
                        .any(|ty| crate::regions::slots(self.items, ty) != 0)
                {
                    return false;
                }
            }
            TyKind::Alias(_)
            | TyKind::Closure(..)
            | TyKind::Error
            | TyKind::FnDef(_)
            | TyKind::Infer(_)
            | TyKind::Opaque(_)
            | TyKind::Param(_) => return false,
            _ => {}
        }
        ty.children()
            .all(|child| self.closed_const_owner_type(child))
    }

    /// A walker of the body's written types, whose lifetimes are those of
    /// the function the body is of.
    fn body_walker(&self) -> crate::regions::Walker<'_> {
        let signature = self
            .owner_fn
            .and_then(|f| self.sigs.regions.fns.get(f));
        let names = signature.map_or_else(Vec::new, |r| r.names.iter().map(|n| n.name).collect());
        let mut walker = crate::regions::Walker::new(self.items, self.module, names);
        walker.body = true;
        walker.signatures = Some(self.sigs);
        walker.caller_projections = &self.caller_projections;
        walker.caller_outlives = signature
            .map(|r| r.outlives.as_ref())
            .or_else(|| {
                let crate::ClosureOwner::Const(id) = self.closure_owner else {
                    return None;
                };
                match self.items.consts[id].owner? {
                    flux_hir::Owner::Impl(owner) => self
                        .sigs
                        .regions
                        .impls
                        .get(owner)
                        .map(|r| r.outlives.as_ref()),
                    flux_hir::Owner::Trait(owner) => self
                        .sigs
                        .regions
                        .traits
                        .get(owner)
                        .map(|r| r.outlives.as_ref()),
                }
            })
            .unwrap_or_default();
        walker.infer_objects = true;
        walker.infer_unknown_owners = true;
        let owner_impl = self.owner_fn.and_then(|f| self.items.impl_of(f));
        walker.self_regions = owner_impl
            .and_then(|imp| self.sigs.regions.impls.get(imp))
            .map(|r| &*r.self_ty);
        if let Some(imp) = owner_impl
            && let Some(regions) = self.sigs.regions.impls.get(imp)
        {
            walker.self_types = &regions.types;
            walker.self_projection_owner = self
                .sigs
                .impl_traits
                .get(imp)
                .map(|tr| (tr.trait_, regions.trait_lifetimes.clone()));
        } else if let Some(f) = self.owner_fn
            && let Some(flux_hir::Owner::Trait(owner)) = self.items.functions[f].owner
            && let Some(regions) = self.sigs.regions.fns.get(f)
        {
            walker.self_projection_owner = Some((
                owner,
                (0..regions.owner)
                    .map(crate::regions::Region::Param)
                    .collect(),
            ));
        }
        walker.scope = TypeScope {
            self_ty: self.self_ty,
            self_impl: owner_impl,
            self_trait: self.self_trait,
            self_types: owner_impl
                .and_then(|imp| self.sigs.impl_types.get(imp))
                .map_or(&[], |types| types.as_ref()),
            generics: &self.generics,
            consts: &self.const_params,
            bounds: &self.param_env,
            defaults: Some(&self.sigs.trait_defaults),
            struct_fields: Some(&self.sigs.structs),
            ..TypeScope::default()
        };
        walker
    }

    /// Reports the walker's `errors` that are not reported yet.
    fn report_walker_errors(&mut self, errors: Vec<(TextRange, String)>) {
        for (range, message) in errors {
            if !self
                .diagnostics
                .iter()
                .any(|d| d.range == range && d.message == message)
            {
                self.error(range, message);
            }
        }
    }

    /// Outside a function, a named lifetime in an expression's path has no
    /// region the borrow checker knows: reported, and true, if `found` has one.
    fn unrepresented_lifetimes(&mut self, found: &[flux_hir::LifetimeRef]) -> bool {
        if self.owner_fn.is_some() {
            return false;
        }
        let Some(l) = found.iter().find(|l| !l.is_anonymous() && !l.is_static()) else {
            return false;
        };
        self.error(
            l.range,
            "lifetime arguments in expressions are not supported yet",
        );
        true
    }

    /// The regions of the lifetime arguments `written` for trait `t`, as
    /// many as it has: inferred if none is written.
    fn written_trait_lifetimes(
        &mut self,
        t: flux_hir::TraitId,
        written: &SegmentArgs,
    ) -> Option<Box<[crate::regions::Region]>> {
        let got = written.lifetimes.len();
        if got == 0 || self.unrepresented_lifetimes(&written.lifetimes) {
            return None;
        }
        let want = self.items.traits[t].generics.lifetimes.len();
        if got != want {
            let verb = if got == 1 { "was" } else { "were" };
            let plural = |n: usize| if n == 1 { "" } else { "s" };
            self.error(
                written.segment,
                format!(
                    "trait takes {want} lifetime argument{} but {got} lifetime argument{} {verb} supplied",
                    plural(want),
                    plural(got)
                ),
            );
            return None;
        }
        let mut walker = self.body_walker();
        let regions = written.lifetimes.iter().map(|&l| walker.named(l)).collect();
        let errors = walker.errors;
        self.report_walker_errors(errors);
        Some(regions)
    }

    fn constant_arg_regions(
        &mut self,
        expr: ExprId,
        instance: ConstInstance,
    ) -> Option<crate::regions::TypeArgRegions> {
        let owner = match self.items.consts[instance.konst].owner? {
            flux_hir::Owner::Trait(owner) => owner,
            flux_hir::Owner::Impl(imp) if self.items.impls[imp].trait_ref.is_none() => {
                let Expr::Path(Res::Assoc { ty: Some(written), trait_: None, .. }) =
                    self.body.exprs[expr]
                else {
                    return None;
                };
                let mut lifetimes = Vec::new();
                crate::regions::lifetimes_in(&self.body.types[written], &mut lifetimes);
                if lifetimes.iter().all(|lifetime| lifetime.is_anonymous() || lifetime.is_static()) {
                    return None;
                }
                let owner = self.sigs.impls.get(imp)?.subst(instance.args);
                let row = self.written_associated_receiver_regions(expr, written, owner, None)?;
                if row.is_empty() || row.iter().all(|r| *r == crate::regions::Region::Erased) {
                    return None;
                }
                return Some(vec![(crate::regions::IMPL_SELF_ARG, row)]);
            }
            flux_hir::Owner::Impl(_) => return None,
        };
        let carries_regions = !self.items.traits[owner].generics.lifetimes.is_empty()
            || instance
                .args
                .iter()
                .any(|&ty| crate::regions::slots(self.items, ty) != 0);
        if !carries_regions {
            return None;
        }
        let const_impl = match self.closure_owner {
            crate::ClosureOwner::Const(id) => self.items.consts[id]
                .owner
                .and_then(flux_hir::Owner::as_impl),
            crate::ClosureOwner::Function(_) => None,
        };
        let mut tables = Vec::new();
        if let Expr::Path(Res::Assoc { ty, trait_, .. }) = self.body.exprs[expr] {
            if let Some(written) = ty
                && let Some(&self_ty) = instance.args.first()
                && let Some(row) =
                    self.written_associated_receiver_regions(expr, written, self_ty, const_impl)
            {
                tables.push((0, row));
            }
            if trait_ == Some(owner)
                && let Some(written) = self.body.generic_args.get(expr).and_then(|g| g.ty.as_ref())
            {
                for (index, (&ty, &written)) in
                    instance.args[1..].iter().zip(&written.types).enumerate()
                {
                    if let Some(row) = self.written_type_regions_in(written, ty, const_impl, false)
                    {
                        tables.push((index as u32 + 1, row));
                    }
                }
                if let Some(row) = self.written_trait_lifetimes(owner, written) {
                    tables.push((crate::regions::TRAIT_LIFETIMES_ARG, row));
                }
            }
        }
        tables.retain(|(_, row)| row.iter().any(|r| *r != crate::regions::Region::Erased));
        Some(tables)
    }

    /// The lifetimes written in generic arguments `written`, `'_` aside.
    fn written_lifetimes(&self, written: &SegmentArgs) -> Vec<flux_hir::LifetimeRef> {
        let mut found = written.lifetimes.to_vec();
        for &t in &written.types {
            crate::regions::lifetimes_in(&self.body.types[t], &mut found);
        }
        found.retain(|l| !l.is_anonymous());
        found
    }

    fn inferred_body_alias(&mut self, written: TypeRefId) -> Option<crate::AliasTy> {
        let alias = *self.body_aliases.get(written)?;
        let known = self.known(Ty::alias(alias));
        if known.has_infer() {
            return None;
        }
        match known.kind() {
            TyKind::Alias(alias) => Some(alias),
            _ => None,
        }
    }

    /// Convert the written self type's regions into the function item's
    /// owner and type argument slots. The self type can reorder or repeat them.
    fn function_item_self_regions(
        &self,
        def: crate::FnDefTy,
        written: &[crate::regions::Region],
        row: &mut [crate::regions::Region],
    ) -> Option<()> {
        use crate::regions::{Region, instantiate, slots};

        #[derive(Clone, Copy)]
        enum Slot {
            Item(usize),
            Static,
            Untracked,
        }

        let imp = self.items.impl_of(def.function)?;
        let self_ty = *self.sigs.impls.get(imp)?;
        let regions = self.sigs.regions.impls.get(imp)?;
        let owner = def.owner_lifetimes as usize;
        let mut starts = Vec::with_capacity(def.args.len() + 1);
        starts.push(def.fixed_region_count());
        for &arg in def.args {
            starts.push(starts.last()? + slots(self.items, arg));
        }
        let mut self_slots = Vec::new();
        instantiate(
            self.items,
            self_ty,
            &regions.self_ty,
            &mut |region| match region {
                Region::Param(i) if (i as usize) < owner => Slot::Item(i as usize),
                Region::Static => Slot::Static,
                _ => Slot::Untracked,
            },
            &|index| {
                let index = index as usize;
                starts
                    .get(index)
                    .zip(starts.get(index + 1))
                    .map_or_else(Vec::new, |(&start, &end)| {
                        (start..end).map(Slot::Item).collect()
                    })
            },
            &mut self_slots,
        );
        if self_slots.len() != written.len() {
            return None;
        }
        for (slot, &region) in self_slots.into_iter().zip(written) {
            if region == Region::Erased {
                continue;
            }
            match slot {
                Slot::Item(i) if matches!(row[i], Region::Erased) || row[i] == region => {
                    row[i] = region;
                }
                Slot::Static if region == Region::Static => {}
                _ => return None,
            }
        }
        Some(())
    }

    /// The slots of `ty`, the body's type `written` resolved.
    fn written_type_regions(
        &mut self,
        written: TypeRefId,
        ty: Ty,
    ) -> Option<Box<[crate::regions::Region]>> {
        self.written_type_regions_in(written, ty, None, false)
    }

    fn written_associated_receiver_regions(
        &mut self,
        expr: ExprId,
        written: TypeRefId,
        ty: Ty,
        const_impl: Option<flux_hir::ImplId>,
    ) -> Option<Box<[crate::regions::Region]>> {
        let qualified = self
            .body
            .generic_args
            .get(expr)
            .is_some_and(|args| args.qualified);
        self.written_type_regions_in(written, ty, const_impl, !qualified)
    }

    fn written_type_regions_in(
        &mut self,
        written: TypeRefId,
        ty: Ty,
        const_impl: Option<flux_hir::ImplId>,
        infer_root_type_arguments: bool,
    ) -> Option<Box<[crate::regions::Region]>> {
        let mut found = Vec::new();
        crate::regions::lifetimes_in(&self.body.types[written], &mut found);
        let const_header = const_impl
            .or_else(|| {
                let crate::ClosureOwner::Const(id) = self.closure_owner else {
                    return None;
                };
                self.items.consts[id].owner.and_then(flux_hir::Owner::as_impl)
            })
            .and_then(|imp| self.sigs.regions.impls.get(imp));
        if const_header.is_none() && self.unrepresented_lifetimes(&found) {
            return None;
        }
        let inferred = self.inferred_body_alias(written);
        let mut walker = self.body_walker();
        walker.infer_root_type_arguments = infer_root_type_arguments;
        if let Some(header) = const_header {
            walker.names = header.names.iter().map(|n| n.name).collect();
            walker.self_regions = Some(&header.self_ty);
            walker.self_types = &header.types;
        }
        if ty.has_aliases()
            && let Some(function) = self.owner_fn
        {
            let declaration = &self.items.functions[function];
            walker.module = declaration.loc.module;
            if let Some(generics) = self.items.owner_generics(declaration.owner) {
                walker.add_projection_bounds(generics);
            }
            walker.add_projection_bounds(&declaration.generics);
        }
        walker.inferred_root_alias = inferred;
        walker.module = self
            .type_modules
            .get(written)
            .copied()
            .unwrap_or(self.module);
        let regions = walker.regions(&self.body.types[written], ty);
        let errors = walker.errors;
        self.report_walker_errors(errors);
        Some(regions)
    }

    /// The slots of `ty`, a struct or enum named in an expression's path
    /// with the generic arguments `written`: `S<'a, &'b T>` in
    /// `S::<'a, &'b T> { .. }` or `S::<'a, &'b T>::f`. Type arguments
    /// left out, and `'_`, are inferred.
    fn written_adt_regions(
        &mut self,
        written: &SegmentArgs,
        ty: Ty,
    ) -> Option<Box<[crate::regions::Region]>> {
        let found = self.written_lifetimes(written);
        if (found.is_empty() && written.lifetimes.is_empty())
            || self.unrepresented_lifetimes(&found)
        {
            return None;
        }
        let TyKind::Adt(adt, args) = ty.kind() else {
            if ty != Ty::ERROR
                && let Some(&l) = found.first().or(written.lifetimes.first())
            {
                self.error(
                    l.range,
                    "lifetime arguments in expressions are not supported yet",
                );
            }
            return None;
        };
        let def = &self.items.structs[adt.strukt];
        let want = def.generics.lifetimes.len();
        let kind = if def.is_enum() { "enum" } else { "struct" };
        let mut walker = self.body_walker();
        let mut out = Vec::new();
        let got = written.lifetimes.len();
        if got != 0 && got != want {
            let verb = if got == 1 { "was" } else { "were" };
            let plural = |n: usize| if n == 1 { "" } else { "s" };
            walker.errors.push((
                written.segment,
                format!(
                    "{kind} takes {want} lifetime argument{} but {got} lifetime argument{} {verb} supplied",
                    plural(want),
                    plural(got)
                ),
            ));
        }
        if got == want {
            for &l in &written.lifetimes {
                out.push(walker.named(l));
            }
        } else {
            out.extend(std::iter::repeat_n(crate::regions::Region::Erased, want));
        }
        for (i, &arg) in args.iter().enumerate() {
            let n = crate::regions::slots(self.items, arg);
            match written.types.get(i) {
                Some(&t) if n > 0 => out.extend(walker.regions(&self.body.types[t], arg)),
                _ => out.extend(std::iter::repeat_n(crate::regions::Region::Erased, n)),
            }
        }
        let errors = walker.errors;
        self.report_walker_errors(errors);
        Some(out.into())
    }

    /// `ty` with each `_` in it a new variable.
    fn fill_placeholders(&mut self, ty: Ty, origin: TextRange) -> Ty {
        if !ty.has_infer() {
            return ty;
        }
        match ty.kind() {
            TyKind::Infer(_) => self.new_var(false, origin),
            TyKind::FnPtr(signature) if signature.regions.is_some() => {
                self.fill_pointer_placeholders(signature, origin)
            }
            TyKind::Dynamic(object) if let Some(signature) = object.callable_signature() => {
                // The callable recipe and its trait arguments repeat the
                // same written types, including the single Output wildcard.
                let callable = self.fill_pointer_placeholders(signature, origin);
                let TyKind::FnPtr(signature) = callable.kind() else {
                    return callable;
                };
                Ty::new(TyKind::Dynamic(crate::DynTy {
                    args: Ty::list(&[Ty::tuple(signature.params())]),
                    assoc_tys: Ty::list(&[signature.ret()]),
                    callable: Some(callable),
                    ..object
                }))
            }
            _ => ty.map_children(|t| self.fill_placeholders(t, origin)),
        }
    }

    /// A pointer's recipe and signature share each captured wildcard. Filling
    /// them independently would leave extra, unconstrained inference variables.
    fn fill_pointer_placeholders(&mut self, signature: crate::FnSigTy, origin: TextRange) -> Ty {
        fn rebuild(
            cx: &mut Ctx<'_>,
            ty: Ty,
            recipe: (&[crate::FnRegion], &mut usize),
            captures: (&[Ty], &[Ty]),
            projections: (
                &[crate::FnProjection],
                &[(crate::AliasTy, Vec<crate::FnRegion>)],
            ),
            origin: TextRange,
        ) -> Ty {
            let (row, next) = recipe;
            if let Some(crate::FnRegion::Projection(index)) = row.get(*next)
                && projections
                    .0
                    .get(*index as usize)
                    .is_some_and(|p| Ty::alias(p.alias) == ty)
            {
                *next += 1;
                return Ty::alias(projections.1[*index as usize].0);
            }
            if let Some(crate::FnRegion::Type(index)) = row.get(*next)
                && captures.0.get(*index as usize) == Some(&ty)
            {
                *next += 1;
                return captures.1[*index as usize];
            }
            match ty.kind() {
                TyKind::Ref(mutable, inner) => {
                    *next += 1;
                    Ty::new(TyKind::Ref(
                        mutable,
                        rebuild(cx, inner, (row, next), captures, projections, origin),
                    ))
                }
                TyKind::Adt(adt, args) => {
                    *next += cx.items.structs[adt.strukt].generics.lifetimes.len();
                    Ty::new(TyKind::Adt(
                        adt,
                        crate::ty::map_list(args, |ty| {
                            rebuild(cx, ty, (row, next), captures, projections, origin)
                        }),
                    ))
                }
                TyKind::Array(inner, length) => Ty::array_of(
                    rebuild(cx, inner, (row, next), captures, projections, origin),
                    cx.fill_placeholders(length, origin),
                ),
                TyKind::Dynamic(object) => {
                    *next += crate::regions::object_own_slots(cx.items, object);
                    Ty::new(TyKind::Dynamic(object.map(|ty| {
                        rebuild(cx, ty, (row, next), captures, projections, origin)
                    })))
                }
                _ => ty
                    .map_children(|ty| rebuild(cx, ty, (row, next), captures, projections, origin)),
            }
        }
        let recipe = signature
            .regions
            .expect("pointer recipe checked before filling wildcards");
        let captures: Vec<_> = recipe
            .types
            .iter()
            .map(|&ty| self.fill_placeholders(ty, origin))
            .collect();
        fn replace_captured(ty: Ty, before: &[Ty], after: &[Ty]) -> Ty {
            if let Some(index) = before.iter().position(|&old| old == ty) {
                after[index]
            } else {
                ty.map_children(|child| replace_captured(child, before, after))
            }
        }
        let projections: Vec<_> = recipe
            .projections
            .iter()
            .map(|p| {
                (
                    p.alias
                        .map_args(|arg| replace_captured(arg, recipe.types, &captures)),
                    p.inputs.to_vec(),
                )
            })
            .collect();
        let types: Vec<_> = signature
            .inputs_output
            .iter()
            .zip(recipe.inputs_output)
            .map(|(&ty, row)| {
                rebuild(
                    self,
                    ty,
                    (row, &mut 0),
                    (recipe.types, &captures),
                    (recipe.projections, &projections),
                    origin,
                )
            })
            .collect();
        let rows: Vec<_> = recipe
            .inputs_output
            .iter()
            .map(|row| row.to_vec())
            .collect();
        Ty::new(TyKind::FnPtr(crate::FnSigTy {
            inputs_output: Ty::list(&types),
            regions: Some(crate::FnPtrRegions::intern_with_projections(
                recipe.bound,
                recipe.free,
                &rows,
                &captures,
                &projections,
            )),
            ..signature
        }))
    }

    // Generic items.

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
        let self_supertraits =
            flux_solve::traits::associated_self_bounds(self.sigs, self.self_trait, self.self_ty);
        let inherited_proof = flux_solve::traits::RigidSolver::new(
            self.items,
            self.sigs,
            &self.param_env,
            &self.caller_projections,
            &self.unsized_params,
        );
        let self_inherited_types = flux_solve::traits::associated_self_types(
            self.items,
            self.sigs,
            &self_supertraits,
            Some(&inherited_proof),
        );
        let scope = TypeScope {
            opaque_self: None,
            self_ty: self.self_ty,
            self_impl: self.owner_fn.and_then(|f| self.items.impl_of(f)),
            self_supertraits: &self_supertraits,
            self_inherited_types: &self_inherited_types,
            generics: &self.generics,
            consts: &self.const_params,
            signature_of: None,
            in_fn_pointer: false,
            defer_projection_sizes: false,
            size_sigs: Some(self.sigs),
            in_trait_bound: false,
            in_associated_output_bound: false,
            bounds: &self.param_env,
            lifetime_bounds: &[],
            self_trait: self.self_trait,
            self_types: &[],
            defaults: Some(&self.sigs.trait_defaults),
            struct_fields: Some(&self.sigs.structs),
            lens: Some(&self.lens),
            function: None,
            unsized_params: &self.unsized_params,
        };
        let mut errors = Vec::new();
        let ty = crate::resolve_generic_arg(
            self.items,
            self.module,
            declaration_module,
            Some(param),
            &self.body.types[ty_ref],
            scope,
            range,
            &mut errors,
        );
        for (at, message) in errors {
            self.error(at, message);
        }
        self.fill_placeholders(ty, range)
    }

    /// Struct or enum `strukt` as used by expression `at`, whose generic
    /// arguments are those written there, `Self`'s, or new variables.
    fn instantiate_struct(
        &mut self,
        strukt: StructId,
        at: Option<ExprId>,
        origin: TextRange,
    ) -> Ty {
        let generics = at.and_then(|e| self.body.generic_args.get(e));
        self.instantiate_adt(strukt, generics, true, origin)
    }

    /// Struct or enum `strukt` with the generic arguments of a path,
    /// after the struct, or after the enum or its variant (`E::<T>::A`,
    /// `E::A::<T>`).
    /// In an expression (`expr`), written lifetimes are left to
    /// [`InferenceResult::expr_regions`]; in a pattern they are not
    /// supported.
    fn instantiate_adt(
        &mut self,
        strukt: StructId,
        generics: Option<&flux_hir::PathGenerics>,
        expr: bool,
        origin: TextRange,
    ) -> Ty {
        let def = &self.items.structs[strukt];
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
        let written = generics.and_then(|g| g.item.clone().or_else(|| g.ty.clone()));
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
        let start = starts[variant as usize] as usize;
        for (i, v) in values.into_iter().enumerate() {
            all[start + i] = v;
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
            enabled.iter().any(|own| {
                own == feature
                    || match own.as_str() {
                        "sha3" => matches!(feature.as_str(), "sha2" | "neon"),
                        "sha2" | "rdm" => feature.as_str() == "neon",
                        "aes" if cfg!(target_arch = "aarch64") => feature.as_str() == "neon",
                        "avx512bf16" | "avx512bitalg" | "avx512bw" | "avx512cd" | "avx512dq" | "avx512f"
                        | "avx512fp16" | "avx512ifma" | "avx512vbmi" | "avx512vbmi2" | "avx512vl" | "avx512vnni"
                        | "avx512vpopcntdq" => {
                            let implies_bw = feature.as_str() == "avx512bw"
                                && matches!(own.as_str(), "avx512bf16" | "avx512bitalg" | "avx512fp16" | "avx512vbmi" | "avx512vbmi2");
                            implies_bw
                                || matches!(
                                    feature.as_str(),
                                    "avx512f"
                                        | "avx2"
                                        | "avx"
                                        | "f16c"
                                        | "fma"
                                        | "sse4.2"
                                        | "sse4.1"
                                        | "ssse3"
                                        | "sse3"
                                        | "sse2"
                                        | "sse"
                                )
                        }
                        "vpclmulqdq" => matches!(
                            feature.as_str(),
                            "avx"
                                | "pclmulqdq"
                                | "sse4.2"
                                | "sse4.1"
                                | "ssse3"
                                | "sse3"
                                | "sse2"
                                | "sse"
                        ),
                        "aes" | "sha" | "pclmulqdq" | "kl" | "widekl" => {
                            matches!(feature.as_str(), "sse" | "sse2")
                                || own.as_str() == "widekl" && feature.as_str() == "kl"
                        }
                        "xsavec" | "xsaveopt" | "xsaves" => feature.as_str() == "xsave",
                        "avx2" | "avxifma" | "avxneconvert" | "avxvnni" | "avxvnniint8" | "avxvnniint16"
                        | "sha512" | "sm4" | "vaes" => matches!(
                            feature.as_str(),
                            "avx2" | "avx" | "sse4.2" | "sse4.1" | "ssse3" | "sse3" | "sse2" | "sse"
                        ) || own.as_str() == "vaes" && feature.as_str() == "aes",
                        "avx" | "fma" | "f16c" | "sm3" => {
                            (own.as_str() != "avx" && feature.as_str() == "avx")
                                || matches!(feature.as_str(),
                                    "sse4.2" | "sse4.1" | "ssse3" | "sse3" | "sse2" | "sse")
                        }
                        "sse4.2" => matches!(
                            feature.as_str(),
                            "sse4.1" | "ssse3" | "sse3" | "sse2" | "sse"
                        ),
                        "sse4.1" => matches!(feature.as_str(), "ssse3" | "sse3" | "sse2" | "sse"),
                        "sse4a" => matches!(feature.as_str(), "sse3" | "sse2" | "sse"),
                        "ssse3" => matches!(feature.as_str(), "sse3" | "sse2" | "sse"),
                        "sse3" => matches!(feature.as_str(), "sse2" | "sse"),
                        "sse2" => feature.as_str() == "sse",
                        _ => false,
                    }
            })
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
        if self.const_context == Some("constants") {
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
        if pattern.has_aliases() {
            return self.probe(|cx| {
                let args: Vec<_> = (0..cx.items.impls[owner].generics.len())
                    .map(|_| cx.new_var(false, TextRange::default()))
                    .collect();
                cx.unify_impl_type(pattern.subst(&args), ty, 0)
            });
        }
        self.impl_applies_in(pattern, ty, &mut Vec::new())
    }

    fn impl_applies_in(&mut self, pattern: Ty, ty: Ty, seen: &mut Vec<(u32, Ty)>) -> bool {
        let ty = self.shallow(ty);
        match (pattern.kind(), ty.kind()) {
            (TyKind::Error, _) | (_, TyKind::Error) => true,
            (TyKind::Param(p), _) => match seen.iter().find(|&&(i, _)| i == p.index) {
                Some(&(_, first)) => self.can_unify(first, ty),
                None => {
                    seen.push((p.index, ty));
                    true
                }
            },
            (_, TyKind::Infer(var)) => self.accepts_var(var, pattern),
            (TyKind::Adt(a, xs), TyKind::Adt(b, ys)) => {
                a == b
                    && xs
                        .iter()
                        .zip(ys)
                        .all(|(&x, &y)| self.impl_applies_in(x, y, seen))
            }
            (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
                xs.len() == ys.len()
                    && xs
                        .iter()
                        .zip(ys)
                        .all(|(&x, &y)| self.impl_applies_in(x, y, seen))
            }
            (TyKind::Ref(m, x), TyKind::Ref(n, y))
            | (TyKind::RawPtr(m, x), TyKind::RawPtr(n, y)) => {
                m == n && self.impl_applies_in(x, y, seen)
            }
            (TyKind::Array(x, m), TyKind::Array(y, n)) => {
                self.impl_applies_in(m, n, seen) && self.impl_applies_in(x, y, seen)
            }
            (TyKind::Slice(x), TyKind::Slice(y)) => self.impl_applies_in(x, y, seen),
            _ => pattern == ty,
        }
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
        let kind = match (data.owner, data.has_self) {
            (Some(flux_hir::Owner::Trait(_)), false) => "associated function",
            (_, true) => "method",
            (Some(_), false) => "associated function",
            (None, false) => "function",
        };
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

    // Patterns.

    /// Checks `pat` against a value of type `expected` and gives its
    /// bindings their types; `uninit` for a `let` without a value.
    fn check_pat(&mut self, pat: PatId, expected: Ty, uninit: bool) {
        self.check_pat_in(pat, expected, BindingMode::Move, uninit);
    }

    /// Checks `pat` against a value of type `expected`, binding by
    /// `mode` unless a binding says otherwise. Patterns that are not
    /// bindings, wildcards or reference patterns see through references
    /// (`Some(x)` matching a `&Option<i32>`), and then bind by reference.
    fn check_pat_in(&mut self, pat: PatId, expected: Ty, mode: BindingMode, uninit: bool) {
        let (body, items) = (self.body, self.items);
        let range = self.source_map.pats.get(pat).copied().unwrap_or_default();
        // A pattern constrains the selected value, not an unresolved spelling
        // of its associated type. The normalizer preserves abstract caller
        // projections and registers pending obligations for inferred inputs.
        let expected = self.normalize(expected, range);
        let legacy = self
            .source_map
            .pat_editions
            .get(pat)
            .copied()
            .unwrap_or_else(|| items.edition(self.module))
            != flux_syntax::Edition::E2024;
        // Named string constants have the same reference-pattern behavior as
        // string literals. Infer the path once before deciding whether to peel.
        let path_ty = match body.pats[pat] {
            Pat::Expr(e) if matches!(body.exprs[e], Expr::Path(_)) => {
                self.const_pats.insert(e);
                Some(self.infer_expr(e))
            }
            _ => None,
        };
        let (resolved, constructor_ty) = match body.pats[pat] {
            Pat::ProjectedVariant { owner, name, fields } => {
                let (pattern, ty) = self.projected_variant_pattern(owner, name, fields, range);
                (Some(pattern), Some(ty))
            }
            Pat::Expr(expr)
                if let Some(&(strukt, variant)) = self.associated_variants.get(expr)
                    && let Some(ty) = path_ty =>
            {
                self.const_pats.remove(&expr);
                self.check_projected_pattern_regions(ty, range);
                if items.externally_non_exhaustive_variant(strukt, variant, self.module) {
                    self.error(range, format!("variant `{}` is private", items.structs[strukt].variant(variant).name));
                }
                if let Some(args) = body.generic_args.get(expr).and_then(|g| g.item.as_ref())
                    && (!args.types.is_empty() || !args.lifetimes.is_empty())
                {
                    self.error(args.range, "generic arguments are not allowed on this variant");
                }
                (Some(Pat::Unit(strukt, variant)), Some(ty))
            }
            _ => (None, None),
        };
        if let Some(pattern) = &resolved {
            self.resolved_patterns.insert(pat, pattern.clone());
        }
        let pattern = resolved.as_ref().unwrap_or(&body.pats[pat]);
        let string_constant = path_ty == Some(Ty::new(TyKind::Ref(Mutability::Not, Ty::STR)));
        let slice_constant = path_ty.and_then(crate::slice_pattern_element).is_some();
        // Reference literals (`"a"`, `b"a"`) also match without peeling.
        let reference_literal = |e: ExprId| {
            matches!(
                body.exprs[e],
                Expr::Literal(Literal::Str(_) | Literal::ByteStr(_) | Literal::CStr(_))
            )
        };
        let sees_through = match *pattern {
            Pat::Expr(e) => !reference_literal(e) && !string_constant && !slice_constant,
            Pat::Tuple { .. }
            | Pat::Slice { .. }
            | Pat::TupleStruct { .. }
            | Pat::Record { .. }
            | Pat::Unit(..)
            | Pat::Range { .. } => true,
            _ => false,
        };
        let (expected, mode) =
            if sees_through && self.source_map.assignment_patterns.get(pat).is_none() {
                self.peel_refs(pat, expected, mode)
            } else {
                (expected, mode)
            };
        self.pat_types.insert(pat, expected);
        match pattern {
            Pat::Missing | Pat::Wild => {}
            Pat::Bind { binding, sub } => {
                let data = &body.bindings[*binding];
                let own = body.alt_by_ref.get(pat).copied().unwrap_or(data.by_ref);
                if !legacy && mode != BindingMode::Move && (own.is_some() || data.mutable) {
                    let message = if own.is_some() {
                        "cannot explicitly borrow within an implicitly-borrowing pattern"
                    } else {
                        "cannot mutably bind by value within an implicitly-borrowing pattern"
                    };
                    let at = TextRange::new(range.start(), (range.start() + 3).min(range.end()));
                    self.mode_errors.push((at, message));
                }
                let by_ref = match (own, mode) {
                    (Some(true), _) => Some(Mutability::Mut),
                    (Some(false), _) => Some(Mutability::Not),
                    (None, _) if legacy && data.mutable => None,
                    (None, BindingMode::Move) => None,
                    (None, BindingMode::Ref(m)) => Some(m),
                };
                let ty = match by_ref {
                    Some(m) => Ty::new(TyKind::Ref(m, expected)),
                    None => expected,
                };
                // A later alternative of an or-pattern binds the same.
                match self.binding_types.get(*binding).copied() {
                    Some(bound) => {
                        if !self.unify(bound, ty) {
                            self.mismatch(bound, ty, range);
                        }
                    }
                    None => {
                        self.binding_types.insert(*binding, ty);
                    }
                }
                if let Some(m) = by_ref {
                    self.pat_refs.insert(pat, m);
                }
                if uninit {
                    self.uninit_bindings.insert(*binding);
                }
                if let Some(sub) = sub {
                    self.check_pat_in(*sub, expected, mode, uninit);
                }
            }
            Pat::Ref {
                pat: inner,
                mutable,
            } => {
                if !legacy && mode != BindingMode::Move {
                    let at = TextRange::new(range.start(), (range.start() + 1).min(range.end()));
                    self.mode_errors.push((
                        at,
                        "cannot explicitly dereference within an implicitly-borrowing pattern",
                    ));
                }
                let m = if *mutable {
                    Mutability::Mut
                } else {
                    Mutability::Not
                };
                let pointee = match self.shallow(expected).kind() {
                    TyKind::Ref(found, pointee) if found == m => pointee,
                    TyKind::Ref(..) => {
                        self.error(range, "mismatched types: types differ in mutability");
                        Ty::ERROR
                    }
                    TyKind::Infer(var) if !self.unknown(var).0 => {
                        let pointee = self.new_var(false, range);
                        self.unify(expected, Ty::new(TyKind::Ref(m, pointee)));
                        pointee
                    }
                    TyKind::Error => Ty::ERROR,
                    _ => {
                        let expected = self.describe(expected);
                        let found = if *mutable { "&mut _" } else { "&_" };
                        self.error(
                            range,
                            format!("mismatched types: expected `{expected}`, found `{found}`"),
                        );
                        Ty::ERROR
                    }
                };
                self.check_pat_in(*inner, pointee, BindingMode::Move, uninit);
            }
            Pat::Or(alternatives) => {
                for &alt in self.body.lists[*alternatives].iter() {
                    self.check_pat_in(alt, expected, mode, uninit);
                }
            }
            Pat::Expr(expr) => {
                if let Expr::Unary { .. } = body.exprs[*expr] {
                    self.negated_pats.insert(*expr);
                }
                if let Expr::Literal(Literal::CStr(_)) = body.exprs[*expr] {
                    self.error(range, "c string literals in patterns are not supported yet");
                }
                // A string is compared with `<str as PartialEq>::eq`, a
                // call like an operator's.
                if (matches!(body.exprs[*expr], Expr::Literal(Literal::Str(_))) || string_constant)
                    && let Some((_, eq)) = self.lang_fn(BinaryOp::Cmp(CmpOp::Eq))
                {
                    self.overloads.insert(*expr, (eq, vec![Ty::STR, Ty::STR]));
                }
                if let Some(context) = self.const_context
                    && self.overloads.contains(*expr)
                {
                    self.const_operators.insert(*expr, context);
                }
                if let Expr::Path(_) = body.exprs[*expr] {
                    self.deferred.push(Deferred::ConstPat {
                        expr: *expr,
                        in_range: false,
                    });
                }
                let ty = path_ty.unwrap_or_else(|| self.infer_expr(*expr));
                // Byte literals are fixed arrays, but Rust also permits them
                // as exact-length patterns on shared byte slices. This is a
                // pattern relation, not a value coercion or reference peel.
                let byte_slice = matches!(body.exprs[*expr], Expr::Literal(Literal::ByteStr(_)))
                    && match self.shallow(expected).kind() {
                        TyKind::Ref(Mutability::Not, pointee) => match self.shallow(pointee).kind()
                        {
                            TyKind::Slice(elem) => self.unify(elem, Ty::int(IntTy::U8)),
                            _ => false,
                        },
                        _ => false,
                    };
                if !byte_slice && !self.unify(expected, ty) {
                    self.mismatch(expected, ty, range);
                }
            }
            Pat::Range { start, end, .. } => {
                for &end in start.iter().chain(end) {
                    if let Expr::Path(_) = body.exprs[end] {
                        self.const_pats.insert(end);
                        self.deferred.push(Deferred::ConstPat {
                            expr: end,
                            in_range: true,
                        });
                    }
                    let ty = self.infer_expr(end);
                    if !self.unify(expected, ty) {
                        self.mismatch(expected, ty, self.range(end));
                    }
                }
                self.deferred.push(Deferred::RangePat { pat, ty: expected });
            }
            Pat::Slice {
                prefix,
                slice,
                suffix,
            } => {
                let count = prefix.len() + suffix.len();
                let (elem, rest_ty) = match self.shallow(expected).kind() {
                    TyKind::Infer(var)
                        if slice.is_none() && !self.unknown(var).0 && !self.float_var(var) =>
                    {
                        // An exact pattern determines an array's length even
                        // before the scrutinee's element type is known.
                        let elem = self.new_var(false, range);
                        let ty = Ty::array_of(elem, Ty::usize_value(count as u64));
                        self.unify(expected, ty);
                        (elem, Ty::ERROR)
                    }
                    TyKind::Array(elem, len) => {
                        if slice.is_none() && matches!(self.shallow(len).kind(), TyKind::Infer(_)) {
                            self.unify(len, Ty::usize_value(count as u64));
                        }
                        match self.shallow(len).as_usize() {
                            Some(n) if slice.is_none() && count != n as usize => {
                                self.error(
                                    range,
                                    format!(
                                        "pattern requires {count} element{} but array has {n}",
                                        plural(count)
                                    ),
                                );
                                (elem, Ty::ERROR)
                            }
                            Some(n) if count > n as usize => {
                                self.error(
                                range,
                                format!(
                                    "pattern requires at least {count} element{} but array has {n}",
                                    plural(count)
                                ),
                            );
                                (elem, Ty::ERROR)
                            }
                            Some(n) => {
                                let rest = Ty::usize_value(n - count as u64);
                                (elem, Ty::array_of(elem, rest))
                            }
                            None => {
                                self.error(
                                    range,
                                    "cannot pattern-match on an array without a fixed length",
                                );
                                (elem, Ty::ERROR)
                            }
                        }
                    }
                    TyKind::Slice(elem) => (elem, expected),
                    TyKind::Error => (Ty::ERROR, Ty::ERROR),
                    _ => {
                        let found = self.describe(expected);
                        self.error(
                            range,
                            format!("expected an array or slice, found `{found}`"),
                        );
                        (Ty::ERROR, Ty::ERROR)
                    }
                };
                for &p in self.body.lists[*prefix]
                    .iter()
                    .chain(self.body.lists[*suffix].iter())
                {
                    self.check_pat_in(p, elem, mode, uninit);
                }
                if let Some(slice) = slice {
                    self.check_pat_in(*slice, rest_ty, mode, uninit);
                }
            }
            Pat::Tuple { pats, rest } => {
                let elements = match self.shallow(expected).kind() {
                    TyKind::Tuple(elements) => {
                        let fits = match rest {
                            Some(_) => pats.len() <= elements.len(),
                            None => pats.len() == elements.len(),
                        };
                        if !fits {
                            let (want, got) = (elements.len(), pats.len());
                            self.error(
                                range,
                                format!(
                                    "mismatched types: expected a tuple with {want} element{}, found one with {got} element{}",
                                    plural(want),
                                    plural(got)
                                ),
                            );
                        }
                        fits.then_some(elements)
                    }
                    TyKind::Error => None,
                    TyKind::Infer(_) if rest.is_none() => {
                        let vars: Vec<Ty> = self.body.lists[*pats]
                            .iter()
                            .map(|&p| {
                                let range = self.source_map.pats.get(p).copied();
                                self.new_var(false, range.unwrap_or_default())
                            })
                            .collect();
                        let tuple = Ty::tuple(&vars);
                        self.unify(expected, tuple);
                        Some(tuple_elements(tuple))
                    }
                    TyKind::Infer(_) => {
                        self.error(range, "type annotations needed");
                        None
                    }
                    _ => {
                        let found: Vec<&str> = self.body.lists[*pats].iter().map(|_| "_").collect();
                        let found = match found.len() {
                            1 => "(_,)".to_owned(),
                            _ => format!("({})", found.join(", ")),
                        };
                        let expected = self.describe(expected);
                        self.error(
                            range,
                            format!("mismatched types: expected `{expected}`, found `{found}`"),
                        );
                        None
                    }
                };
                self.check_tuple_pats(&self.body.lists[*pats], *rest, elements, mode, uninit);
            }
            Pat::TupleStruct {
                strukt,
                variant,
                pats,
                rest,
            } => {
                if !items.structs[*strukt].is_enum()
                    && items.externally_non_exhaustive(*strukt, self.module)
                {
                    self.error(
                        range,
                        "cannot match non-exhaustive tuple struct outside its defining crate",
                    );
                }
                let generics = body.pat_generic_args.get(pat);
                let ty = constructor_ty
                    .unwrap_or_else(|| self.instantiate_adt(*strukt, generics, false, range));
                let of_error = self.shallow(expected) == Ty::ERROR;
                if !self.unify(ty, expected) {
                    self.mismatch(expected, ty, range);
                }
                let mut fields = self.variant_fields_of(ty, *variant, range);
                // What matches a value whose type is an error has errors
                // for types, as in rustc.
                if of_error {
                    fields = Ty::list(&vec![Ty::ERROR; fields.len()]);
                }
                self.register_struct_bounds(ty, &[], range);
                let fits = match rest {
                    Some(_) => pats.len() <= fields.len(),
                    None => pats.len() == fields.len(),
                };
                if !fits {
                    let (want, got) = (fields.len(), pats.len());
                    // rustc points at the fields, not the whole pattern.
                    let range = self.body.lists[*pats]
                        .first()
                        .and_then(|&p| self.source_map.pats.get(p).copied())
                        .unwrap_or(range);
                    let what = if items.structs[*strukt].is_enum() {
                        "tuple variant"
                    } else {
                        "tuple struct"
                    };
                    self.error(
                        range,
                        format!(
                            "this pattern has {got} field{}, but the corresponding {what} has {want} field{}",
                            plural(got),
                            plural(want)
                        ),
                    );
                }
                self.check_tuple_pats(
                    &self.body.lists[*pats],
                    *rest,
                    fits.then_some(fields),
                    mode,
                    uninit,
                );
            }
            Pat::Record {
                strukt,
                variant,
                fields,
                rest,
            } => {
                let generics = body.pat_generic_args.get(pat);
                let ty = constructor_ty
                    .unwrap_or_else(|| self.instantiate_adt(*strukt, generics, false, range));
                self.register_struct_bounds(ty, &[], range);
                let of_error = self.shallow(expected) == Ty::ERROR;
                if !self.unify(ty, expected) {
                    self.mismatch(expected, ty, range);
                }
                let mut field_types = self.variant_fields_of(ty, *variant, range);
                if of_error {
                    field_types = Ty::list(&vec![Ty::ERROR; field_types.len()]);
                }
                let def = items.structs[*strukt].variant(*variant);
                if !rest && items.externally_non_exhaustive_variant(*strukt, *variant, self.module)
                {
                    self.error(range, "`..` required with variant marked as non-exhaustive");
                }
                if !rest
                    && !items.structs[*strukt].is_enum()
                    && items.externally_non_exhaustive(*strukt, self.module)
                {
                    self.error(range, "`..` required with struct marked as non-exhaustive");
                }
                let names = self.source_map.pat_fields.get(pat);
                let mut private = Vec::new();
                let mut mentioned = Vec::new();
                let mut unknown = false;
                for (i, &(name, field_pat)) in self.body.lists[*fields].iter().enumerate() {
                    let (name_range, field_range) = names
                        .and_then(|n| n.get(i))
                        .copied()
                        .unwrap_or((range, range));
                    let field_ty = match def.field(name) {
                        _ if mentioned.contains(&name) => {
                            self.error(
                                field_range,
                                format!("field `{name}` bound multiple times in the pattern"),
                            );
                            Ty::ERROR
                        }
                        Some((index, _)) => field_types.get(index).copied().unwrap_or(Ty::ERROR),
                        None => {
                            let message = format!(
                                "{} `{}` does not have a field named `{name}`",
                                def.what(),
                                def.path()
                            );
                            self.error(name_range, message);
                            unknown = true;
                            Ty::ERROR
                        }
                    };
                    if let Some((_, field)) = def.field(name)
                        && !items.is_visible(field.vis, self.module)
                        && !mentioned.contains(&name)
                    {
                        private.push((name, name_range));
                    }
                    mentioned.push(name);
                    self.check_pat_in(field_pat, field_ty, mode, uninit);
                }
                self.private_fields(def.name, &private);
                // rustc reports unknown fields instead of missing ones.
                if !rest && !unknown {
                    let missing: Vec<Symbol> = def
                        .fields
                        .iter()
                        .map(|f| f.name)
                        .filter(|name| !mentioned.contains(name))
                        .collect();
                    if !missing.is_empty() {
                        // Unlike struct expressions, every field is listed.
                        let names: Vec<String> = missing.iter().map(|n| format!("`{n}`")).collect();
                        let message = format!(
                            "pattern does not mention field{} {}",
                            plural(names.len()),
                            names.join(", ")
                        );
                        self.error(range, message);
                    }
                }
            }
            Pat::Unit(strukt, _) => {
                if !items.structs[*strukt].is_enum()
                    && items.externally_non_exhaustive(*strukt, self.module)
                {
                    self.error(
                        range,
                        "cannot match non-exhaustive unit struct outside its defining crate",
                    );
                }
                let generics = body.pat_generic_args.get(pat);
                let ty = constructor_ty
                    .unwrap_or_else(|| self.instantiate_adt(*strukt, generics, false, range));
                if !self.unify(ty, expected) {
                    self.mismatch(expected, ty, range);
                }
            }
            Pat::ProjectedVariant { .. } => unreachable!("pattern resolved before type checking"),
        }
    }

    fn projected_variant_pattern(
        &mut self,
        owner: TypeRefId,
        name: Symbol,
        fields: VariantPatternFields,
        range: TextRange,
    ) -> (Pat, Ty) {
        let ty = self.resolve_path_type(owner, true, true);
        let ty = self.normalize(ty, range);
        let TyKind::Adt(adt, _) = ty.kind() else {
            if !ty.has_error() {
                self.error(range, format!("expected enum type, found `{ty}`"));
            }
            return (Pat::Missing, Ty::ERROR);
        };
        let strukt = adt.strukt;
        let Some(variant) = self.items.structs[strukt].variant_named(name) else {
            self.error(range, format!("no variant named `{name}` in `{ty}`"));
            return (Pat::Missing, Ty::ERROR);
        };
        self.check_projected_pattern_regions(ty, range);
        let def = self.items.structs[strukt].variant(variant);
        let pattern = match fields {
            VariantPatternFields::Tuple { pats, rest } if def.kind == StructKind::Tuple => {
                if self.items.externally_non_exhaustive_variant(strukt, variant, self.module) {
                    self.error(range, format!("variant `{name}` is private"));
                }
                Pat::TupleStruct { strukt, variant, pats, rest }
            }
            VariantPatternFields::Tuple { .. } => {
                self.error(range, format!("expected tuple variant, found {} `{name}`", def.what()));
                Pat::Missing
            }
            VariantPatternFields::Record { fields, rest } => {
                Pat::Record { strukt, variant, fields, rest }
            }
        };
        (pattern, ty)
    }

    fn check_projected_pattern_regions(&mut self, ty: Ty, range: TextRange) {
        if crate::regions::slots(self.items, ty) != 0 {
            self.error(range, "lifetimes in projected variant patterns are not supported yet");
        }
    }

    /// `expected` without the references a pattern sees through, and the
    /// binding mode that leaves: by reference, mutable only if every
    /// reference was.
    fn peel_refs(
        &mut self,
        pat: PatId,
        mut expected: Ty,
        mut mode: BindingMode,
    ) -> (Ty, BindingMode) {
        let mut derefs = 0;
        while let TyKind::Ref(m, pointee) = self.shallow(expected).kind() {
            expected = pointee;
            derefs += 1;
            mode = match mode {
                BindingMode::Ref(Mutability::Not) => BindingMode::Ref(Mutability::Not),
                _ => BindingMode::Ref(m),
            };
        }
        if derefs > 0 {
            self.pat_derefs.insert(pat, derefs);
        }
        (expected, mode)
    }

    /// The fields of a tuple or tuple struct pattern against the types of
    /// `elements`, if they fit.
    fn check_tuple_pats(
        &mut self,
        pats: &[PatId],
        rest: Option<u32>,
        elements: Option<&[Ty]>,
        mode: BindingMode,
        uninit: bool,
    ) {
        for (i, &pat) in pats.iter().enumerate() {
            let ty = match (elements, rest) {
                (Some(elements), Some(rest)) if i >= rest as usize => {
                    elements[elements.len() - (pats.len() - i)]
                }
                (Some(elements), _) => elements[i],
                (None, _) => Ty::ERROR,
            };
            self.check_pat_in(pat, ty, mode, uninit);
        }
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
        let ty = self.infer_expr_inner(id);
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
                        TyKind::Tuple(elements) => name
                            .as_str()
                            .parse::<usize>()
                            .ok()
                            .filter(|i| i.to_string() == name.as_str())
                            .and_then(|i| elements.get(i).map(|&ty| (i, ty))),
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
                {
                    let target = self.normalize(receiver, self.range(id));
                    let target = self.shallow(target);
                    if let TyKind::Adt(adt, _) = target.kind()
                        && let Some(variant) = self.items.structs[adt.strukt].variant_named(*name)
                    {
                        let kind = self.items.structs[adt.strukt].variant(variant).kind;
                        if kind == StructKind::Unit {
                            self.associated_variants.insert(id, (adt.strukt, variant));
                            self.meet_expectation(id, target);
                            return target;
                        }
                        if kind == StructKind::Tuple
                            && !self.const_pats.contains(&id)
                            && let Some(&ctor) = self.items.ctor_fns.get(&(adt.strukt, variant))
                        {
                            if crate::regions::slots(self.items, target) != 0 {
                                self.error(self.range(id), "lifetimes in projected tuple variant constructors are not supported yet");
                                return Ty::ERROR;
                            }
                            if self.items.externally_non_exhaustive_variant(
                                adt.strukt,
                                variant,
                                self.module,
                            ) {
                                self.error(self.range(id), "cannot use non-exhaustive variant constructor outside its defining crate");
                                return Ty::ERROR;
                            }
                            if let Some(written) =
                                self.body.generic_args.get(id).and_then(|g| g.item.as_ref())
                                && (!written.types.is_empty() || !written.lifetimes.is_empty())
                            {
                                self.error(
                                    written.range,
                                    "generic arguments are not allowed on this variant",
                                );
                            }
                            return self.fn_item(id, ctor, Some(target), None);
                        }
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
                StructKind::Unit => self.instantiate_struct(*strukt, Some(id), self.range(id)),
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
                        let ty = self.instantiate_struct(*strukt, Some(id), self.range(id));
                        self.meet_expectation(id, ty);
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
                if let Some(&module) = body.block_modules.get(id) {
                    self.module = module;
                }
                self.unsafe_depth += u32::from(*is_unsafe);
                // An inline constant is checked as constants are.
                let const_block = body.const_blocks.get(id).is_some();
                let outer_context = self.const_context;
                if const_block {
                    self.const_context = Some("constants");
                }
                let ty = self.infer_block(&self.body.lists[*stmts], *tail);
                self.const_context = outer_context;
                self.unsafe_depth -= u32::from(*is_unsafe);
                self.module = outer;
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
                let then_ty = self.infer_expr(*then_branch);
                match else_branch {
                    None => {
                        self.coerce(then_ty, Ty::UNIT, *then_branch);
                        Ty::UNIT
                    }
                    Some(else_branch) => {
                        if let Some(expected) = expected {
                            self.expect(*else_branch, expected);
                        }
                        let else_ty = self.infer_expr(*else_branch);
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
                // A raw pointer to a static, through its fields, is made
                // without reading it, and so is safe, as in rustc.
                let mut place = *expr;
                while let Expr::Field { expr, .. } = &body.exprs[place] {
                    place = *expr;
                }
                let of_static = matches!(body.exprs[place], Expr::Path(Res::Static(_)));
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
                // Rustc gives an unsuffixed literal the cast's integer
                // expectation through parentheses, negation and bitwise not.
                let mut literal = *expr;
                while let Expr::Unary {
                    op: UnaryOp::Neg | UnaryOp::Not,
                    operand,
                } = body.exprs[literal]
                {
                    literal = operand;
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
                let inner = self.normalize(arg(args, 0), whole);
                let inner = self.shallow(inner);
                let poll = |ty: Ty| Ty::adt(adt.strukt, adt.name, &[ty]);
                match inner.kind() {
                    TyKind::Adt(r, r_args) if Some(r.strukt) == result => {
                        (poll(arg(r_args, 0)), TryResidual::Result(arg(r_args, 1)))
                    }
                    TyKind::Adt(o, o_args) if Some(o.strukt) == option => {
                        let some = self.normalize(arg(o_args, 0), whole);
                        match self.shallow(some).kind() {
                            TyKind::Adt(r, r_args) if Some(r.strukt) == result => (
                                poll(Ty::adt(o.strukt, o.name, &[arg(r_args, 0)])),
                                TryResidual::Result(arg(r_args, 1)),
                            ),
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
            TyKind::Infer(var) if !self.unknown(var).0 => {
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
            Some("constants") => {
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
                let inner = self.normalize(arg(args, 0), whole);
                let inner = self.shallow(inner);
                match inner.kind() {
                    TyKind::Adt(o, o_args) if Some(o.strukt) == option => {
                        let inner = self.normalize(arg(o_args, 0), whole);
                        let inner = self.shallow(inner);
                        match inner.kind() {
                            TyKind::Adt(r, _) if Some(r.strukt) == result => inner,
                            _ => ret,
                        }
                    }
                    TyKind::Adt(r, _) if Some(r.strukt) == result => inner,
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
        // Whether an arm was coerced to the type of those before it.
        let mut coerced = false;
        // As rustc's `CoerceMany`, once an arm does not fit, the match's
        // type is an error, which the arms after it are not reported for.
        let mut failed = false;
        for arm in arms {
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
                    // `unify` may fail where `can_unify` held, on a
                    // variable that occurs twice.
                    let unified = if self.can_unify(first, arm_ty) {
                        let unified = self.unify(first, arm_ty);
                        let tail = self.blame(arm.body);
                        if unified
                            && matches!(self.shallow(first).kind(), TyKind::Ref(Mutability::Mut, _))
                            && self.reborrows.get(tail).is_none()
                            && self.unsizes.get(tail).is_none()
                        {
                            // The previous arm supplies a coercion target,
                            // even when the new arm has the same erased type.
                            self.coerce(arm_ty, first, arm.body);
                        }
                        unified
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
        let mut diverges = false;
        for stmt in stmts {
            if diverges {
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
                            diverges |= self.shallow(ty) == Ty::NEVER;
                            declared
                        }
                        (None, Some(init)) => {
                            let ty = self.infer_expr(init);
                            if self.shallow(ty) == Ty::NEVER {
                                diverges = true;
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
                    self.check_pat(pat, ty, init.is_none());
                    if let Some(init) = init {
                        self.mutable_pattern_place(pat, init);
                    }
                    if let Some(else_branch) = else_branch {
                        self.expect(else_branch, Ty::NEVER);
                        let else_ty = self.infer_expr(else_branch);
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
                    diverges |= self.shallow(ty) == Ty::NEVER;
                }
            }
        }
        if diverges {
            self.const_context = None;
        }
        let ty = match tail {
            Some(tail) => self.infer_expr(tail),
            None if diverges => Ty::NEVER,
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
        // `can_unify` checks each occurrence of a variable on its own:
        // `(a, a)` and `(i32, u8)` can unify, but `unify` fails.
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

    fn infer_call(&mut self, id: ExprId, callee: ExprId, args: &[ExprId]) -> Ty {
        let found = match self.body.exprs[callee] {
            Expr::Path(Res::Function(function)) => self.select_path_fn(callee, function),
            Expr::Path(Res::Assoc { ty, trait_, name }) => {
                let receiver = ty.map(|written| self.resolve_assoc_self(callee, written));
                if trait_.is_none()
                    && let Some(receiver) = receiver
                {
                    let target = self.normalize(receiver, self.range(callee));
                    let target = self.shallow(target);
                    if let TyKind::Adt(adt, _) = target.kind()
                        && let Some(variant) = self.items.structs[adt.strukt].variant_named(name)
                    {
                        let range = self.range(callee);
                        if self.items.externally_non_exhaustive_variant(
                            adt.strukt,
                            variant,
                            self.module,
                        ) {
                            self.error(
                                range,
                                "cannot create non-exhaustive variant outside its defining crate",
                            );
                        }
                        if let Some(written) = self
                            .body
                            .generic_args
                            .get(callee)
                            .and_then(|g| g.item.as_ref())
                            && (!written.types.is_empty() || !written.lifetimes.is_empty())
                        {
                            self.error(
                                written.range,
                                "generic arguments are not allowed on this variant",
                            );
                        }
                        self.associated_variants.insert(id, (adt.strukt, variant));
                        return self.infer_constructor(
                            id,
                            callee,
                            adt.strukt,
                            variant,
                            args,
                            Some(target),
                        );
                    }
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
            self.meet_expectation(id, sig.ret);
        }
        // What the function's own arguments make of its return type must
        // meet its structs' bounds; its block's were checked with it.
        let first_own = flux_solve::traits::owner_param_count(self.items, data.owner) as u32;
        let ret = self.sigs.fns[function].ret;
        if (first_own..first_own + data.generics.len() as u32)
            .any(|i| crate::mentions_param(ret, i))
        {
            self.register_wf(sig.ret, self.range(id), false);
        }
        let (want, got) = (sig.params.len(), args.len());
        let arity_ok = if data.is_variadic {
            got >= want
        } else {
            got == want
        };
        if !arity_ok {
            let at_least = if data.is_variadic { "at least " } else { "" };
            let verb = if got == 1 { "was" } else { "were" };
            self.error(
                self.range(callee),
                format!(
                    "this function takes {at_least}{want} argument{} but {got} argument{} {verb} supplied",
                    plural(want),
                    plural(got)
                ),
            );
        }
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
            let what = if data.owner.is_some() {
                "associated function"
            } else {
                "function"
            };
            let name = self.items.function_path(data);
            self.error(
                self.range(id),
                format!("cannot call non-const {what} `{name}` in {context}"),
            );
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
        let args = if let Some((strukt, _)) = data.ctor {
            // A tuple constructor can name the ADT's arguments on its owner
            // segment, such as `Result::<T, E>::Ok`.
            let owner =
                target.unwrap_or_else(|| self.instantiate_struct(strukt, Some(expr), range));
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
            && !self.unknown(var).0
        {
            // A new constraint, such as the shape of a match pattern,
            // may have selected a conversion that supplies the callable.
            self.select_obligations();
            callable = self.autoderef(ty).0;
        }
        match callable.kind() {
            TyKind::FnDef(def) => self.call_value(id, callee, def.sig, Some(def.function), args),
            TyKind::FnPtr(sig) => self.call_value(id, callee, sig, None, args),
            TyKind::Infer(var) if !self.unknown(var).0 => {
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
        let (want, got) = (params.len(), args.len());
        if (sig.is_variadic && got < want) || (!sig.is_variadic && want != got) {
            let at_least = if sig.is_variadic { "at least " } else { "" };
            let verb = if got == 1 { "was" } else { "were" };
            self.error(
                self.range(callee),
                format!(
                    "this function takes {at_least}{want} argument{} but {got} argument{} {verb} supplied",
                    plural(want),
                    plural(got)
                ),
            );
        }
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
                    let data = &self.items.functions[f];
                    let what = if data.owner.is_some() {
                        "associated function"
                    } else {
                        "function"
                    };
                    let name = self.items.function_path(data);
                    self.error(
                        self.range(id),
                        format!("cannot call non-const {what} `{name}` in {context}"),
                    );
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
        let selected = match items.impl_of(function).and_then(|o| items.impls[o].target) {
            Some(target_struct @ flux_hir::ImplTarget::Struct(s))
                if !items.structs[s].generics.is_empty() =>
            {
                let candidates = items.assoc.get(&(target_struct, data.name));
                let candidates = candidates.map_or(&[][..], |v| v);
                let candidates = candidates.iter().filter_map(|&item| match item {
                    flux_hir::AssocItem::Function(f) => Some(f),
                    flux_hir::AssocItem::Const(_) => None,
                });
                self.select(candidates, target)
            }
            _ => self.select(std::iter::once(function), target),
        };
        match selected {
            Ok(function) => Some((function, target, None)),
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
        let ty = target
            .unwrap_or_else(|| self.instantiate_struct(strukt, Some(callee), self.range(callee)));
        self.meet_expectation(call, ty);
        let fields = self.variant_fields_of(ty, variant, self.range(callee));
        if fields.len() != args.len() {
            let (want, got) = (fields.len(), args.len());
            let verb = if got == 1 { "was" } else { "were" };
            let what = if def.enum_name.is_some() {
                "enum variant"
            } else {
                "struct"
            };
            self.error(
                self.range(callee),
                format!(
                    "this {what} takes {want} argument{} but {got} argument{} {verb} supplied",
                    plural(want),
                    plural(got)
                ),
            );
        }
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
        if matches!(ty.kind(), TyKind::Infer(var) if !self.unknown(var).0) {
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
            TyKind::Infer(var) if !self.unknown(var).0 => {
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
                TyKind::Infer(var) if !self.unknown(var).0 => {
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
            // A shared key can dereference to a type accepted by Index.
            // Keep exact argument and simple reborrows ahead of that search.
            if let TyKind::Ref(_, mut pointee) = index_ty.kind() {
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
    /// overloaded indexing it goes through, without a dereference
    /// between, calls `IndexMut::index_mut`, as rustc's
    /// `convert_place_derefs_to_mutable` decides once it knows.
    fn mutable_place(&mut self, expr: ExprId, assign: bool, site: TextRange) {
        self.mutable_place_in(expr, assign, site, false);
    }

    /// [`Self::mutable_place`], where `past_deref` says the place is
    /// already behind a reference: its overloaded dereferences become
    /// `DerefMut`'s, all of them, as rustc's do, but its indexing stays
    /// `Index::index` past a reference, which the borrow checker checks.
    fn mutable_place_in(&mut self, expr: ExprId, assign: bool, site: TextRange, past_deref: bool) {
        let items = self.items;
        let index = items.lang_traits.get(&Symbol::intern("index")).copied();
        let index_mut = items.lang_traits.get(&Symbol::intern("index_mut")).copied();
        let index_fn = index.and_then(|t| items.traits[t].function(items, Symbol::intern("index")));
        let index_mut_fn =
            index_mut.and_then(|t| items.traits[t].function(items, Symbol::intern("index_mut")));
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
                    if !past_deref
                        && let (Some(index_mut), Some(index_mut_fn)) = (index_mut, index_mut_fn)
                        && let Some((function, args)) = self.overloads.get(place).cloned()
                        && Some(function) == index_fn
                    {
                        let (ty, index_ty) = (args[0], args[1]);
                        let range = site;
                        let known = !self.has_unknown(ty) && !self.has_unknown(index_ty);
                        if known
                            && !self.probe(|cx| cx.may_hold(ty, index_mut, Some(&[index_ty]), 0))
                        {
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
        if matches!(base_ty.kind(), TyKind::Infer(var) if !self.unknown(var).0)
            && name.as_str().parse::<usize>().is_ok()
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
                TyKind::Tuple(elements) => name
                    .as_str()
                    .parse::<usize>()
                    .ok()
                    .filter(|i| i.to_string() == name.as_str() && *i < elements.len())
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
            TyKind::Tuple(elements) => name
                .as_str()
                .parse::<usize>()
                .ok()
                .filter(|i| i.to_string() == name.as_str())
                .and_then(|i| Some((i, *elements.get(i)?))),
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
                self.instantiate_struct(strukt, Some(id), origin),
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
        self.meet_expectation(id, ty);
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

    /// "no associated function or constant named `name` found for struct
    /// `S` in the current scope", and for an enum, whose variants are
    /// looked for too, "no variant, associated function, or constant".
    pub(super) fn not_found(&mut self, target: Option<Ty>, name: Symbol) -> String {
        let is_enum = target.is_some_and(|t| {
            matches!(self.shallow(t).kind(), TyKind::Adt(adt, _) if self.sigs.is_enum(adt.strukt))
        });
        let what = target.map_or("this type".to_owned(), |t| self.describe_kind(t));
        let items = if is_enum {
            "variant, associated function, or constant"
        } else {
            "associated function or constant"
        };
        format!("no {items} named `{name}` found for {what} in the current scope")
    }

    /// Reports the fields of struct `name` that are private here, in one
    /// error, as rustc does.
    fn private_fields(&mut self, name: Symbol, private: &[(Symbol, TextRange)]) {
        let Some(&(_, range)) = private.first() else {
            return;
        };
        let names: Vec<Symbol> = private.iter().map(|&(n, _)| n).collect();
        let message = match names.as_slice() {
            [one] => format!("field `{one}` of struct `{name}` is private"),
            _ => format!("{} of struct `{name}` are private", list_fields(&names)),
        };
        self.error(range, message);
    }

    /// Only `CStr::as_ptr` exists so far, until flux has `impl` blocks and
    /// its own core library.
    fn infer_method_call(
        &mut self,
        id: ExprId,
        receiver: ExprId,
        method: Symbol,
        args: &[ExprId],
    ) -> Ty {
        let ty = self.probe_method_call(id, receiver, method, args);
        // The arguments not inferred with the method's signature, which
        // was not found.
        for &arg in args {
            if self.expr_types.get(arg).is_none() {
                self.infer_expr(arg);
            }
        }
        ty
    }

    fn probe_method_call(
        &mut self,
        id: ExprId,
        receiver: ExprId,
        method: Symbol,
        args: &[ExprId],
    ) -> Ty {
        // The arguments wait for the method's signature, which says
        // what each should be.
        let receiver_ty = self.infer_expr(receiver);
        let mut receiver_ty = self.shallow(receiver_ty);
        if let TyKind::Infer(var) = receiver_ty.kind() {
            if !self.unknown(var).0 && !self.float_var(var) {
                // A pattern can fix the iterator's item shape before its
                // associated equality fixes the method receiver.
                self.select_obligations();
            } else if (0..self.projections.len())
                .any(|index| self.shallow(self.projections[index].var) == receiver_ty)
            {
                self.select_projections();
            }
            receiver_ty = self.shallow(receiver_ty);
        }
        if receiver_ty == Ty::ERROR {
            return Ty::ERROR;
        }
        let name_range = self
            .source_map
            .expr_fields
            .get(id)
            .and_then(|names| names.first())
            .copied()
            .unwrap_or_else(|| self.range(id));
        // Each type the receiver dereferences to, outermost first, as
        // rustc probes: methods whose `self` is that type, then a
        // reference to it; at each, its inherent methods before those of
        // traits.
        let mut base = receiver_ty;
        let mut derefs = 0;
        let mut steps: Vec<OverloadedDeref> = Vec::new();
        let receiver_range = self.range(receiver);
        // The first type the method exists for, if only through blocks
        // whose bounds do not hold.
        let mut unmet = None;
        let mut fallback = None;
        let mut private_method = false;
        let items = self.items;
        let traits = items.trait_fns.contains_key(&method);
        let inherent = |ty: Ty| {
            impl_target(items, ty)
                .and_then(|t| items.assoc.get(&(t, method)))
                .map_or(&[][..], |v| v)
        };
        loop {
            for mode in [None, Some(Mutability::Not), Some(Mutability::Mut)] {
                let mut blocked = None;
                match self.probe_method(
                    base,
                    mode,
                    method,
                    inherent(base),
                    traits,
                    (method.as_str() == "into_iter").then(|| self.expression_edition(id)),
                    &mut private_method,
                    &mut blocked,
                ) {
                    Ok(Some((function, trait_args, target, through))) => {
                        let (d, mode) = if through {
                            let TyKind::Ref(m, _) = base.kind() else {
                                unreachable!()
                            };
                            (derefs + 1, Some(m))
                        } else {
                            (derefs, mode)
                        };
                        self.record_overloaded_derefs(id, &steps);
                        return self.check_method(
                            id,
                            receiver,
                            function,
                            (target, d, false, mode),
                            trait_args,
                            args,
                            name_range,
                        );
                    }
                    Ok(None) => {}
                    Err(()) => {
                        self.error(name_range, "multiple applicable items in scope");
                        return Ty::ERROR;
                    }
                }
                if let Some((function, target, through)) = blocked
                    && fallback.is_none()
                {
                    let (depth, borrow) = match base.kind() {
                        TyKind::Ref(m, _) if through => (derefs + 1, Some(m)),
                        _ => (derefs, mode),
                    };
                    fallback = Some((function, (target, depth, false, borrow), steps.len()));
                }
            }
            if unmet.is_none()
                && (self.exists_unmet(base, method, true)
                    || self.exists_unmet_for_ref(base, method))
            {
                unmet = Some(base);
            }
            // Not past the recursion limit, as rustc's autoderef stops.
            match self
                .deref_step(base, receiver_range)
                .filter(|_| derefs < 128)
            {
                Some((next, overloaded)) => {
                    if overloaded {
                        steps.push(OverloadedDeref {
                            step: derefs,
                            mutability: Mutability::Not,
                            ty: base,
                            target: next,
                        });
                    }
                    base = next;
                    derefs += 1;
                }
                None => break,
            }
        }
        // Past the last dereference, an array unsizes to a slice, which
        // only a reference may take (rustc's probe's final step).
        if let TyKind::Array(elem, _) = base.kind() {
            let slice = Ty::new(TyKind::Slice(elem));
            for mode in [Mutability::Not, Mutability::Mut] {
                let mut blocked = None;
                match self.probe_method(
                    slice,
                    Some(mode),
                    method,
                    inherent(slice),
                    traits,
                    None,
                    &mut private_method,
                    &mut blocked,
                ) {
                    Ok(Some((function, trait_args, target, _))) => {
                        self.record_overloaded_derefs(id, &steps);
                        return self.check_method(
                            id,
                            receiver,
                            function,
                            (target, derefs, true, Some(mode)),
                            trait_args,
                            args,
                            name_range,
                        );
                    }
                    Ok(None) => {}
                    Err(()) => {
                        self.error(name_range, "multiple applicable items in scope");
                        return Ty::ERROR;
                    }
                }
                if let Some((function, target, _)) = blocked
                    && fallback.is_none()
                {
                    fallback = Some((function, (target, derefs, true, Some(mode)), steps.len()));
                }
            }
            if unmet.is_none()
                && (self.exists_unmet(slice, method, true)
                    || self.exists_unmet_for_ref(slice, method))
            {
                unmet = Some(slice);
            }
        }
        // Check the rejected candidate with the call's full inference context
        // if probing found no alternative receiver. That check can resolve
        // projections using the arguments or report the unsatisfied bound.
        if let Some((function, adjustment, depth)) = fallback {
            self.record_overloaded_derefs(id, &steps[..depth]);
            return self.check_method(id, receiver, function, adjustment, None, args, name_range);
        }
        if let TyKind::Array(..) | TyKind::Slice(_) = base.kind() {
            let builtin = match method.as_str() {
                "len" => Some((BuiltinMethod::Len, Ty::int(IntTy::Usize))),
                "is_empty" => Some((BuiltinMethod::IsEmpty, Ty::BOOL)),
                _ => None,
            };
            if let Some((builtin, ret)) = builtin {
                if !args.is_empty() {
                    let got = args.len();
                    let verb = if got == 1 { "was" } else { "were" };
                    self.error(
                        name_range,
                        format!(
                            "this method takes 0 arguments but {got} argument{} {verb} supplied",
                            plural(got)
                        ),
                    );
                }
                self.builtin_methods.insert(id, (builtin, derefs));
                self.record_overloaded_derefs(id, &steps);
                return ret;
            }
        }
        // Built in: as_ptr discards the CStr reference's length metadata.
        if receiver_ty == c_str_ref() && method.as_str() == "as_ptr" {
            if !args.is_empty() {
                let got = args.len();
                let verb = if got == 1 {
                    "argument was"
                } else {
                    "arguments were"
                };
                self.error(
                    self.range(id),
                    format!("`as_ptr` takes 0 arguments but {got} {verb} supplied"),
                );
            }
            return c_char_ptr();
        }
        // A type made of an error was reported where the error is.
        if receiver_ty.has_error() {
            return Ty::ERROR;
        }
        if private_method {
            self.error(name_range, format!("method `{method}` is private"));
            return Ty::ERROR;
        }
        // A receiver whose type is not known after other errors is not
        // reported, as below.
        if let Some(ty) = unmet
            && matches!(self.shallow(ty).kind(), TyKind::Infer(_))
            && self.tainted()
        {
            return Ty::ERROR;
        }
        if let Some(ty) = unmet {
            let what = self.describe_kind(ty);
            self.error(
                name_range,
                format!(
                    "the method `{method}` exists for {what}, but its trait bounds were not satisfied"
                ),
            );
            return Ty::ERROR;
        }
        // A method some trait has is missing, as rustc would say;
        // flux's `core` has only some of the primitive types' methods.
        let in_some_trait = self.items.traits.values().any(|t| {
            t.function(self.items, method)
                .is_some_and(|f| self.items.functions[f].has_self)
        });
        let other = matches!(base.kind(), TyKind::Tuple(_) | TyKind::RawPtr(..));
        if in_some_trait && (other || impl_target(self.items, base).is_some())
            || base.has_params()
            || matches!(base.kind(), TyKind::Opaque(_) | TyKind::Dynamic(_))
        {
            let what = match base.kind() {
                TyKind::Adt(adt, _)
                    if receiver_ty == base && self.other_instance_has(base, method) =>
                {
                    let data = &self.items.structs[adt.strukt];
                    let kind = if data.is_enum() { "enum" } else { "struct" };
                    format!("{kind} `{}{}`", adt.name, data.generics)
                }
                _ => self.describe_kind(receiver_ty),
            };
            self.error(
                name_range,
                format!("no method named `{method}` found for {what} in the current scope"),
            );
            return Ty::ERROR;
        }
        if let Some(target) = impl_target(self.items, base) {
            if matches!(target, flux_hir::ImplTarget::Primitive(_)) {
                let what = self.describe(receiver_ty);
                self.error(
                    name_range,
                    format!("the method `{method}` on `{what}` is not supported yet"),
                );
                return Ty::ERROR;
            }
            let what = self.describe_kind(receiver_ty);
            self.error(
                name_range,
                format!("no method named `{method}` found for {what} in the current scope"),
            );
            return Ty::ERROR;
        }
        // A receiver whose type is not known, after other errors (whose
        // types are errors), is not reported, as rustc reports what needs
        // annotations only in bodies without errors.
        if matches!(self.shallow(base).kind(), TyKind::Infer(_)) && self.tainted() {
            return Ty::ERROR;
        }
        let ty = self.describe(receiver_ty);
        let message = match receiver_ty.kind() {
            TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Bool
            | TyKind::Tuple(_)
            | TyKind::RawPtr(..) => {
                format!("methods on `{ty}` are not supported yet")
            }
            _ => format!("the method `{method}` on `{ty}` is not supported yet"),
        };
        self.error(name_range, message);
        Ty::ERROR
    }

    /// The method at receiver candidate `ty`, borrowed as `mode` says:
    /// inherent, else of a trait (with the trait's generic arguments if
    /// a bound gives them). The final flag requests a pointee reborrow
    /// when the candidate itself is a reference. `Err` if several (E0034).
    #[allow(clippy::type_complexity)]
    #[expect(
        clippy::too_many_arguments,
        reason = "method probing shares receiver adjustments and rejected-candidate diagnostics"
    )]
    fn probe_method(
        &mut self,
        ty: Ty,
        mode: Option<Mutability>,
        name: Symbol,
        inherent: &[flux_hir::AssocItem],
        traits: bool,
        into_iter_edition: Option<flux_syntax::Edition>,
        private_seen: &mut bool,
        blocked: &mut Option<(FunctionId, Ty, bool)>,
    ) -> Result<Option<(FunctionId, Option<crate::GenericArgs>, Ty, bool)>, ()> {
        let (items, sigs) = (self.items, self.sigs);
        // A candidate is the actual receiver type, not just impl Self:
        // `self` on `&T` and `&self` on `T` compete at the same step.
        // Keep impl Self separate from the receiver adjustment: a
        // method on the pointee reborrows rather than moving it.
        let through = match (mode, ty.kind()) {
            (None, TyKind::Ref(m, pointee)) => Some((self.shallow(pointee), Some(m), true)),
            _ => None,
        };
        let candidates = [Some((ty, mode, false)), through];
        let mut inherent_found = None;
        for (target, mode, through) in candidates.into_iter().flatten() {
            let inherent = if through {
                impl_target(items, target)
                    .and_then(|t| items.assoc.get(&(t, name)))
                    .map_or(&[][..], |v| v)
            } else {
                inherent
            };
            let functions = inherent.iter().filter_map(|&item| match item {
                flux_hir::AssocItem::Function(f)
                    if items.functions[f].has_self
                        && self_mode(sigs, f) == mode
                        && !wrapped_self(items, sigs, f) =>
                {
                    Some(f)
                }
                _ => None,
            });
            let (functions, hidden): (Vec<_>, Vec<_>) =
                functions.partition(|&f| items.is_visible(items.functions[f].loc.vis, self.module));
            *private_seen |= self.select(hidden.into_iter(), Some(target)).is_ok();
            match self.select(functions.into_iter(), Some(target)) {
                Ok(function) => {
                    if inherent_found.is_some() {
                        return Err(());
                    }
                    inherent_found = Some((function, None, target, through));
                }
                Err(2..) => return Err(()),
                Err(_) => {}
            }
        }
        if let Some((function, _, target, through)) = inherent_found {
            if self.inherent_bounds_possible(function, target) {
                return Ok(inherent_found);
            }
            // An unavailable inherent method must not prevent a trait method
            // at a later receiver adjustment from being selected.
            blocked.get_or_insert((function, target, through));
        }
        // A receiver that wraps Self in pointers (`self: Box<Self>`,
        // `self: &Arc<Self>`) belongs to the wrapped type's impl, while
        // the argument is this candidate, borrowed as `mode` says.
        let mut outer = match mode {
            None => ty,
            Some(m) => Ty::new(TyKind::Ref(m, ty)),
        };
        let mut shape = Vec::new();
        while let Some((wrap, inner)) = flux_solve::receiver_wrap(items, outer) {
            shape.push(wrap);
            let pointee = self.shallow(inner);
            outer = pointee;
            if !flux_solve::is_wrapped_receiver(&shape) {
                continue;
            }
            let wrapped = |f: FunctionId| {
                items.functions[f].has_self
                    && receiver_shape(items, sigs, f).as_deref() == Some(&shape[..])
            };
            let functions = impl_target(items, pointee)
                .and_then(|target| items.assoc.get(&(target, name)))
                .into_iter()
                .flatten()
                .filter_map(|&item| match item {
                    flux_hir::AssocItem::Function(f) if wrapped(f) => Some(f),
                    _ => None,
                })
                .collect::<Vec<_>>();
            let (functions, hidden): (Vec<_>, Vec<_>) = functions
                .into_iter()
                .partition(|&f| items.is_visible(items.functions[f].loc.vis, self.module));
            *private_seen |= self.select(hidden.into_iter(), Some(pointee)).is_ok();
            match self.select(functions.into_iter(), Some(pointee)) {
                Ok(function) if self.inherent_bounds_possible(function, pointee) => {
                    return Ok(Some((function, None, pointee, false)));
                }
                Ok(function) => {
                    blocked.get_or_insert((function, pointee, false));
                }
                Err(2..) => return Err(()),
                Err(_) => {}
            }
            if traits {
                let functions: Vec<_> = self
                    .trait_items(pointee, name, true)
                    .into_iter()
                    .filter(|&(f, _)| wrapped(f))
                    .collect();
                match functions.as_slice() {
                    [(f, args)] => {
                        return Ok(Some((*f, args.map(|args| args.args), pointee, false)));
                    }
                    [] => {}
                    _ => return Err(()),
                }
            }
        }
        if !traits {
            return Ok(None);
        }
        let mut found = Vec::new();
        for (target, mode, through) in candidates.into_iter().flatten() {
            found.extend(
                self.trait_items(target, name, true)
                    .into_iter()
                    .filter(|&(f, _)| self_mode(sigs, f) == mode && !wrapped_self(items, sigs, f))
                    .map(|(f, t)| (f, t, target, through)),
            );
            // An autoref also admits a by-value method whose Self is
            // the borrowed type; it borrows the original place.
            if let Some(m) = mode
                && !through
            {
                let borrowed = Ty::new(TyKind::Ref(m, target));
                found.extend(
                    self.trait_items(borrowed, name, true)
                        .into_iter()
                        .filter(|&(f, _)| {
                            self_mode(sigs, f).is_none() && !wrapped_self(items, sigs, f)
                        })
                        .map(|(f, t)| (f, t, borrowed, false)),
                );
            }
        }
        if let Some(edition) = into_iter_edition {
            found.retain(|&(function, _, target, _)| {
                let skip_owned = match target.kind() {
                    TyKind::Array(..) => matches!(
                        edition,
                        flux_syntax::Edition::E2015 | flux_syntax::Edition::E2018
                    ),
                    _ => {
                        edition != flux_syntax::Edition::E2024
                            && flux_solve::box_pointee(target)
                                .is_some_and(|ty| matches!(ty.kind(), TyKind::Slice(_)))
                    }
                };
                if !skip_owned {
                    return true;
                }
                let owner = match items.functions[function].owner {
                    Some(flux_hir::Owner::Trait(trait_)) => Some(trait_),
                    Some(flux_hir::Owner::Impl(imp)) => sigs.impl_traits.get(imp).map(|t| t.trait_),
                    None => None,
                };
                !owner.is_some_and(|trait_| {
                    items.traits[trait_]
                        .lang
                        .is_some_and(|name| name.as_str() == "IntoIterator")
                })
            });
        }
        // Caller bounds on a type parameter and the principal/supertrait
        // members of an object precede unrelated in-scope extension traits.
        // Keep every preferred method so genuine ambiguity remains an error.
        let mut preferred = |&(_, t, target, _): &(_, Option<crate::TraitRef>, Ty, bool)| {
            t.is_some_and(|bound| match self.shallow(target).kind() {
                TyKind::Param(_) => true,
                TyKind::Dynamic(object) => {
                    flux_solve::objects::supertraits_of(items, object.trait_)
                        .contains(&bound.trait_)
                }
                _ => false,
            })
        };
        if found.iter().any(&mut preferred) {
            found.retain(preferred);
        }
        match found.as_slice() {
            [] => Ok(None),
            [(function, trait_ref, target, through)] => Ok(Some((
                *function,
                trait_ref.map(|t| t.args),
                *target,
                *through,
            ))),
            _ => Err(()),
        }
    }

    /// A call of `function` with `base` as Self. The receiver adjustment
    /// is separate: borrowing may produce Self itself, or a reference to it.
    #[allow(clippy::too_many_arguments)]
    fn check_method(
        &mut self,
        id: ExprId,
        receiver: ExprId,
        function: FunctionId,
        (base, derefs, unsize, autoref): (Ty, u32, bool, Option<Mutability>),
        trait_args: Option<&[Ty]>,
        args: &[ExprId],
        name_range: TextRange,
    ) -> Ty {
        let data = &self.items.functions[function];
        if flux_solve::traits::is_destructor(self.items, function) {
            self.error(name_range, "explicit use of destructor method");
        }
        // A trait object has its trait's methods but those that need
        // `Self: Sized`, and cannot be moved into one taking `self`.
        if let TyKind::Dynamic(d) = self.shallow(base).kind()
            && matches!(data.owner, Some(flux_hir::Owner::Trait(_)))
        {
            if !flux_solve::objects::is_dispatchable(self.items, function) {
                self.error(
                    name_range,
                    format!(
                        "the `{}` method cannot be invoked on a trait object",
                        data.name
                    ),
                );
                return Ty::ERROR;
            }
            if flux_solve::traits::self_by_value(self.items, function) {
                let object = Ty::new(TyKind::Dynamic(d));
                self.error(
                    self.range(receiver),
                    format!("cannot move a value of type `{object}`"),
                );
                return Ty::ERROR;
            }
        }
        self.check_fn_trait_method(function, name_range);
        let generic_args = self.instantiate_fn(id, function, Some(base), trait_args, name_range);
        if self.pending_const_arguments(&generic_args) {
            self.infer_args(args);
            return Ty::ERROR;
        }
        if !self.items.is_visible(data.loc.vis, self.module) {
            self.error(name_range, format!("method `{}` is private", data.name));
        }
        let sig = &self.instance_sig(function, &generic_args);
        self.check_signature_privacy(sig, id);
        if let Some(flux_hir::Owner::Trait(trait_)) = data.owner
            && matches!(self.shallow(sig.ret).kind(), TyKind::Infer(_))
            && let Some(&expected) = self.expected.get(id)
            && matches!(self.shallow(expected).kind(), TyKind::Adt(..))
            && !self.sigs.is_unsized(self.shallow(expected))
        {
            let goal =
                flux_solve::traits::trait_self_predicate(self.items, trait_).subst(&generic_args);
            // Prefer a viable impl with the expected result. If that shape
            // cannot satisfy the trait, select an impl before coercing its
            // output, as for Box<T> coerced to Box<dyn Trait>.
            if self.probe(|cx| {
                cx.unify(sig.ret, expected)
                    && cx.may_hold(goal.self_ty, trait_, Some(goal.trait_ref.args), 0)
            }) {
                self.meet_expectation(id, sig.ret);
            }
        }
        // The bounds first: an `impl` block they select may tell the
        // trait's generic arguments, and so the parameters' and return
        // types (`str: PartialOrd<?R>` is `str: PartialOrd<str>`, so
        // `a.partial_cmp(&b)` coerces `&&str` to `&str`).
        let site = CallSite {
            callee: name_range,
            whole: self.range(id),
            receiver: Some(receiver),
            args,
            qself: None,
            expr: id,
        };
        self.register_call_bounds(function, &generic_args, site, Some(base));
        self.select_obligations();
        let sig = &self.instance_sig(function, &generic_args);
        // The result context constrains generic parameters before defaults
        // such as `&[]` fix them to an array reference (`map_or`).
        self.meet_expectation(id, sig.ret);
        // The arguments other than closures, each coerced to its
        // parameter, as rustc checks them; closures follow, once the
        // others told what they can (`fold(0i32, |acc, x| ..)`'s `acc`).
        let of_trait = matches!(data.owner, Some(flux_hir::Owner::Trait(_)));
        for (i, &arg) in args.iter().enumerate() {
            if self.is_closure(arg) {
                continue;
            }
            let param = sig.params.get(i + 1).copied();
            let before = param
                .filter(|param| of_trait && i + 1 < args.len() && param.has_infer())
                .map(|param| self.known(param));
            if let Some(param) = param {
                self.expect(arg, param);
            }
            let ty = self.infer_expr(arg);
            if let Some(param) = param {
                self.coerce_call_argument(ty, param, arg, function, i + 1);
                // An earlier argument can select the trait impl and supply
                // the coercion target for the next argument.
                if before.is_some_and(|before| before != self.known(param)) {
                    self.select_obligations();
                }
            }
        }
        if let Some(context) = self.const_context
            && (data.const_unstable || of_trait)
        {
            self.deferred.push(Deferred::ConstUnstable {
                function,
                args: Ty::list(&generic_args),
                call: TextRange::new(name_range.start(), self.range(id).end()),
                whole: self.range(id),
                context,
            });
        } else if let Some(context) = self.const_context
            && !data.is_const
        {
            let name = self.items.function_path(data);
            let range = TextRange::new(name_range.start(), self.range(id).end());
            self.error(
                range,
                format!("cannot call non-const method `{name}` in {context}"),
            );
        }
        let sig = &self.instance_sig(function, &generic_args);
        self.meet_expectation(id, sig.ret);
        // A by-value method on `&mut T` reborrows its receiver, just as
        // passing that reference to an ordinary `&mut T` parameter does.
        let (derefs, autoref) = if autoref.is_none()
            && !wrapped_self(self.items, self.sigs, function)
            && matches!(self.shallow(base).kind(), TyKind::Ref(Mutability::Mut, _))
        {
            (derefs + 1, Some(Mutability::Mut))
        } else {
            (derefs, autoref)
        };
        if autoref == Some(Mutability::Mut) {
            // As rustc's `convert_place_derefs_to_mutable` of the
            // receiver: its overloaded dereferences, and if it is used
            // as it is, the overloaded indexing in it.
            let range = self.range(receiver);
            self.make_derefs_mutable(id, range);
            // Built-in Box dereferences still own the indexed value. Only a
            // real reference boundary stops conversion to IndexMut.
            let through_ref = self.derefs_through_ref(id, receiver, derefs);
            self.mutable_place_in(receiver, false, range, through_ref);
        }
        self.methods.insert(
            id,
            Method {
                function,
                derefs,
                autoref,
                unsize,
            },
        );
        let params = &sig.params[1..];
        self.hint_closure_args(function, &generic_args, params, args, name_range);
        // What can be selected first, as rustc does before checking
        // closures: their parameters may be associated types that an
        // `impl` block's bounds decide (`Copied<I>`'s `Item`).
        if args.iter().any(|&arg| self.is_closure(arg)) {
            self.select_obligations();
        }
        for (&arg, &param) in args.iter().zip(params) {
            if self.is_closure(arg) {
                self.expect(arg, param);
                self.infer_expr(arg);
            }
        }
        if params.len() != args.len() {
            let (want, got) = (params.len(), args.len());
            let verb = if got == 1 { "was" } else { "were" };
            self.error(
                name_range,
                format!(
                    "this method takes {want} argument{} but {got} argument{} {verb} supplied",
                    plural(want),
                    plural(got)
                ),
            );
        }
        for (&arg, &param) in args.iter().zip(params) {
            if self.is_closure(arg) {
                let ty = self.expr_types.get(arg).copied().unwrap_or(Ty::ERROR);
                self.coerce(ty, param, arg);
            }
        }
        self.select_obligations();
        if self.function_needs_unsafe(function, id) && self.unsafe_depth == 0 {
            let name = self.items.function_path(&self.items.functions[function]);
            self.error(
                self.range(id),
                format!("call to unsafe function `{name}` is unsafe and requires unsafe function or block"),
            );
        }
        sig.ret
    }

    fn infer_binary(&mut self, id: ExprId, op: BinaryOp, lhs: ExprId, rhs: ExprId) -> Ty {
        match op {
            BinaryOp::Logic(_) => {
                for operand in [lhs, rhs] {
                    let ty = self.infer_expr(operand);
                    self.coerce(ty, Ty::BOOL, operand);
                }
                Ty::BOOL
            }
            BinaryOp::Cmp(_) => {
                let ty = self.infer_expr(lhs);
                // Select the nominal operand's comparison contract before
                // its RHS constructor is inferred. Its arguments are then
                // ordinary coercion sites, rather than an already-built ADT.
                if matches!(self.shallow(ty).kind(), TyKind::Adt(..)) {
                    let rhs_expected = self.new_var(false, self.range(rhs));
                    if let Some(result) = self.overload(id, op, ty, (rhs, rhs_expected)) {
                        self.expect(rhs, rhs_expected);
                        let actual = self.infer_expr(rhs);
                        self.coerce(actual, rhs_expected, rhs);
                        self.select_obligations();
                        return result;
                    }
                }
                let rhs_ty = self.infer_expr(rhs);
                if let Some(ty) = self.overload(id, op, ty, (rhs, rhs_ty)) {
                    return ty;
                }
                if self.is_primitive_operand(ty)
                    || matches!(self.shallow(ty).kind(), TyKind::RawPtr(..))
                {
                    self.coerce(rhs_ty, ty, rhs);
                }
                if matches!(self.shallow(ty).kind(), TyKind::RawPtr(..))
                    && self.const_context.is_some()
                {
                    self.error(
                        self.range(id),
                        "pointers cannot be reliably compared during const eval",
                    );
                }
                self.deferred.push(Deferred::Binary {
                    expr: id,
                    op,
                    ty,
                    rhs: rhs_ty,
                });
                Ty::BOOL
            }
            BinaryOp::Arith(arith) => self.infer_arith(id, op, arith, lhs, rhs),
            BinaryOp::Assign(arith) => {
                let previous = self.union_write;
                if arith.is_none() {
                    self.union_write = Some(lhs);
                }
                let ty = self.infer_expr(lhs);
                self.union_write = previous;
                if arith.is_none() {
                    // Field/index autodereferences are known only after the
                    // left expression has been inferred.
                    self.check_place(id, lhs, true);
                }
                self.mutable_place(lhs, true, self.range(id));
                match arith {
                    None => {
                        self.expect(rhs, ty);
                        let rhs_ty = self.infer_expr(rhs);
                        self.coerce(rhs_ty, ty, rhs);
                    }
                    Some(arith) => {
                        self.infer_arith(id, op, arith, lhs, rhs);
                        // An overloaded one borrows `lhs` mutably, which
                        // the borrow check checks.
                        if self.overloads.get(id).is_none() {
                            self.check_place(id, lhs, false);
                        }
                    }
                }
                Ty::UNIT
            }
        }
    }

    /// `lhs op rhs` where `lhs` is a struct, a generic parameter, an
    /// associated type or a reference, or an integer or `bool` with a
    /// reference on the right: a call of the method of the operator's
    /// trait (`Add::add`, `PartialEq::eq`, `AddAssign::add_assign`), whose
    /// bound `L: Add<R>` is an obligation, with the type of the result;
    /// `None` for the built-in operators. As in rustc, the right operand
    /// is checked against what the `impl` block selected says it is.
    fn overload(
        &mut self,
        id: ExprId,
        op: BinaryOp,
        lhs: Ty,
        (rhs, rhs_ty): (ExprId, Ty),
    ) -> Option<Ty> {
        let operand = self.shallow(lhs);
        // Tuples compare through `core`'s impls (`()` built in), and
        // have no others, reported as for structs. An unresolved associated
        // output also needs a trait goal: builtin operand coercion would bind
        // it before the producing operator has selected its implementation.
        let overloadable = matches!(
            operand.kind(),
            TyKind::Adt(..)
                | TyKind::Param(_)
                | TyKind::Alias(_)
                | TyKind::Opaque(_)
                | TyKind::Ref(..)
                | TyKind::Array(..)
                | TyKind::Slice(_)
                | TyKind::Str
                | TyKind::CStr
                | TyKind::Tuple([_, ..])
        ) || matches!(
            (operand.kind(), op),
            (TyKind::FnPtr(_), BinaryOp::Cmp(_))
        ) || matches!(operand.kind(), TyKind::Infer(var) if !self.unknown(var).0 && !self.float_var(var));
        let op_range = self.source_map.ops.get(id).copied().unwrap_or_default();
        if let BinaryOp::Cmp(_) = op
            && let Some(message) = self.cmp_ref_error(op, operand, rhs_ty)
        {
            self.error(op_range, message);
            return Some(Ty::BOOL);
        }
        // `core` does not compare pointers yet, by reference either.
        if let (BinaryOp::Cmp(_), TyKind::Ref(..)) = (op, operand.kind()) {
            let mut leaf = operand;
            while let TyKind::Ref(_, pointee) = leaf.kind() {
                leaf = self.shallow(pointee);
            }
            if let TyKind::RawPtr(..) = leaf.kind() {
                self.error(self.range(id), "comparing pointers is not supported yet");
                return Some(Ty::BOOL);
            }
        }
        // `1 + &2` and `x += &1`, through `core`'s `impl Add<&i32> for
        // i32`. A comparison wants the same type on both sides.
        let primitive = matches!(
            operand.kind(),
            TyKind::Int(_) | TyKind::Float(_) | TyKind::Bool
        ) || matches!(operand.kind(), TyKind::Infer(var) if self.unknown(var).0 || self.float_var(var));
        let reference_rhs = primitive
            && !matches!(op, BinaryOp::Cmp(_))
            && matches!(self.shallow(rhs_ty).kind(), TyKind::Ref(..));
        if !overloadable && !reference_rhs {
            // An integer or `bool` on the left and another type on the
            // right: no `impl` block of `core`'s takes it.
            let other = match self.shallow(rhs_ty).kind() {
                TyKind::Adt(..) | TyKind::Param(_) | TyKind::Alias(_) | TyKind::Opaque(_) => true,
                TyKind::Char => operand != Ty::CHAR,
                _ => false,
            };
            let primitive = self.is_primitive_operand(operand) && operand != Ty::ERROR;
            // Unless the program implements it: `impl Add<S> for i32`.
            if other
                && primitive
                && let Some((t, function)) = self.lang_fn(op)
                && self.probe(|cx| cx.may_hold(lhs, t, Some(&[rhs_ty]), 0))
            {
                let range = match op {
                    BinaryOp::Assign(_) => self.range(id),
                    _ => op_range,
                };
                let trait_ref = crate::TraitRef {
                    trait_: t,
                    name: self.items.traits[t].name,
                    args: Ty::list(&[rhs_ty]),
                };
                self.register(
                    trait_ref.with_self(lhs),
                    range,
                    solve::ObligationKind::Bound,
                );
                self.overloads.insert(id, (function, vec![lhs, rhs_ty]));
                self.select_obligations();
                return Some(match op {
                    BinaryOp::Cmp(_) => Ty::BOOL,
                    BinaryOp::Assign(_) => Ty::UNIT,
                    _ => self.output(trait_ref, lhs, range),
                });
            }
            if other && primitive && !matches!(op, BinaryOp::Assign(_)) {
                let (l, r) = (self.describe(lhs), self.describe(rhs_ty));
                let message = match op {
                    BinaryOp::Cmp(_) => format!("can't compare `{l}` with `{r}`"),
                    _ => binary_error(op, &l, &r),
                };
                self.error(op_range, message);
                return Some(match op {
                    BinaryOp::Cmp(_) => Ty::BOOL,
                    _ => Ty::ERROR,
                });
            }
            // Two integer types: `core` has no `impl Add<u8> for i32`.
            if let (Some(a), Some(b), BinaryOp::Arith(arith)) =
                (operand.as_int(), self.shallow(rhs_ty).as_int(), op)
                && a != b
                && !matches!(arith, ArithOp::Shl | ArithOp::Shr)
            {
                let (l, r) = (self.describe(lhs), self.describe(rhs_ty));
                self.error(op_range, binary_error(op, &l, &r));
            }
            return None;
        }
        let result = match op {
            BinaryOp::Cmp(_) => Ty::BOOL,
            BinaryOp::Assign(_) => Ty::UNIT,
            _ => Ty::ERROR,
        };
        // `&a == &b` compares `a` with `b`. `&a < &b` does too, but
        // `core`'s one `impl PartialOrd<&B> for &A` says first what `b`
        // must be, as in rustc.
        let (mut lhs_cmp, mut rhs_cmp) = (lhs, rhs_ty);
        if let (BinaryOp::Cmp(CmpOp::Eq | CmpOp::Ne), TyKind::Ref(_, a), TyKind::Ref(_, b)) =
            (op, operand.kind(), self.shallow(rhs_ty).kind())
        {
            (lhs_cmp, rhs_cmp) = (a, b);
            self.compared_refs.insert(id, ());
        }
        let Some((t, function)) = self.lang_fn(op) else {
            let (lhs, rhs) = (self.describe(lhs), self.describe(rhs_ty));
            self.error(op_range, binary_error(op, &lhs, &rhs));
            return Some(result);
        };
        // Reported if not: its result is then an error.
        let holds = self.may_implement(lhs_cmp, t);
        // rustc reports a compound assignment whose trait the left side
        // does not implement at all (E0368) at the whole expression, and
        // other unmet operators (E0369, E0277) at the operator.
        let range = match op {
            BinaryOp::Assign(_) if !holds => self.range(id),
            _ => op_range,
        };
        // `&a == &b` where `a` has some `PartialEq`: through `core`'s
        // `impl PartialEq<&B> for &A where A: PartialEq<B>`, whose bound
        // is what fails.
        if holds && lhs_cmp != lhs {
            let trait_ref = crate::TraitRef {
                trait_: t,
                name: self.items.traits[t].name,
                args: Ty::list(&[rhs_cmp]),
            };
            self.register(
                trait_ref.with_self(lhs_cmp),
                range,
                solve::ObligationKind::Bound,
            );
            self.overloads
                .insert(id, (function, vec![lhs_cmp, rhs_cmp]));
            self.select_obligations();
            self.builtin_operands(op, lhs, (rhs, rhs_ty));
            return Some(result);
        }
        let r = self.new_var(false, self.range(rhs));
        // An array with a slice, or the reverse: the right side is what
        // it is, as the compiler's impls for them say.
        if self.array_slice_eq(lhs, rhs_ty) {
            self.unify(r, rhs_ty);
        }
        let trait_ref = crate::TraitRef {
            trait_: t,
            name: self.items.traits[t].name,
            args: Ty::list(&[r]),
        };
        // With no `impl` block for the left operand at all, rustc reports
        // the operator (E0369, E0368); with some, the unmet bound (E0277),
        // in the words of its trait's `on_unimplemented`.
        let kind = if holds {
            solve::ObligationKind::Bound
        } else {
            solve::ObligationKind::Operator {
                op: solve::Op::Binary(op),
                lhs,
                rhs: rhs_ty,
            }
        };
        self.register(trait_ref.with_self(lhs_cmp), range, kind);
        self.select_obligations();
        if matches!(self.shallow(r).kind(), TyKind::Infer(_)) {
            self.unify(r, rhs_cmp);
        } else if rhs_cmp == rhs_ty {
            self.coerce(rhs_ty, r, rhs);
        } else if !self.unify(r, rhs_cmp) {
            let range = self.range(rhs);
            self.mismatch(Ty::new(TyKind::Ref(Mutability::Not, r)), rhs_ty, range);
        }
        let mut args = vec![lhs_cmp, r];
        if let (BinaryOp::Cmp(_), TyKind::Ref(_, a), TyKind::Ref(_, b)) =
            (op, self.shallow(lhs).kind(), self.shallow(r).kind())
        {
            args = vec![a, b];
            self.compared_refs.insert(id, ());
        }
        self.overloads.insert(id, (function, args));
        self.select_obligations();
        // With the right operand's type the trait wants, as rustc does.
        let builtin = self.builtin_operands(op, lhs, (rhs, r));
        // An unmet bound (reported) has no `Output`.
        let met = holds && {
            let (lhs_cmp, r) = (self.known(lhs_cmp), self.known(r));
            self.probe(|cx| cx.may_hold(lhs_cmp, t, Some(&[r]), 0))
        };
        Some(match (op, builtin) {
            (BinaryOp::Arith(_), Some(ty)) => ty,
            (BinaryOp::Arith(_), None) if met => self.output(trait_ref, lhs, range),
            _ => result,
        })
    }

    /// rustc's `enforce_builtin_binop_types`: where the operands of an
    /// operator are, past one shared reference each, both integers (or
    /// both `bool`s for `&`, `|` and `^`, or scalars for `==` and `!=`),
    /// they must have the same type, except for shifts, as the built-in
    /// operator's do, and the result has the left one's type. A mismatch
    /// is E0308 at the right operand, besides the unmet trait bound
    /// (`&i32 + u8` is both). That type, for arithmetic.
    fn builtin_operands(
        &mut self,
        op: BinaryOp,
        lhs: Ty,
        (rhs, rhs_ty): (ExprId, Ty),
    ) -> Option<Ty> {
        let peel = |cx: &mut Self, ty: Ty| match cx.shallow(ty).kind() {
            TyKind::Ref(Mutability::Not, pointee) => cx.shallow(pointee),
            _ => cx.shallow(ty),
        };
        let (l, r) = (peel(self, lhs), peel(self, rhs_ty));
        let integral = |cx: &mut Self, ty: Ty| match ty.kind() {
            TyKind::Int(_) => true,
            TyKind::Infer(var) => cx.unknown(var).0,
            _ => false,
        };
        let both_integral = integral(self, l) && integral(self, r);
        let floating = |cx: &mut Self, ty: Ty| match ty.kind() {
            TyKind::Float(_) => true,
            TyKind::Infer(v) => cx.float_var(v),
            _ => false,
        };
        let both_float = floating(self, l) && floating(self, r);
        let same = match op {
            BinaryOp::Arith(ArithOp::Shl | ArithOp::Shr)
            | BinaryOp::Assign(Some(ArithOp::Shl | ArithOp::Shr)) => {
                return both_integral.then_some(l);
            }
            BinaryOp::Arith(arith) | BinaryOp::Assign(Some(arith)) => {
                let bitwise = matches!(arith, ArithOp::BitAnd | ArithOp::BitOr | ArithOp::BitXor);
                both_integral
                    || (!bitwise && both_float)
                    || (bitwise && l == Ty::BOOL && r == Ty::BOOL)
            }
            BinaryOp::Cmp(_) => {
                let scalar = |cx: &mut Self, ty: Ty| {
                    integral(cx, ty)
                        || floating(cx, ty)
                        || matches!(ty.kind(), TyKind::Bool | TyKind::Char | TyKind::RawPtr(..))
                };
                scalar(self, l) && scalar(self, r)
            }
            _ => false,
        };
        if !same {
            return None;
        }
        if !self.unify(l, r) {
            let range = self.range(rhs);
            self.mismatch(l, r, range);
        }
        Some(l)
    }

    /// The trait of operator `op` and its method: `Add` and `Add::add`.
    fn lang_fn(&self, op: BinaryOp) -> Option<(flux_hir::TraitId, FunctionId)> {
        let (lang, method) = lang_method(op)?;
        let t = *self.items.lang_traits.get(&Symbol::intern(lang))?;
        let f = self.items.traits[t].function(self.items, Symbol::intern(method))?;
        Some((t, f))
    }

    /// rustc's error for comparing `lhs` with `rhs` where `core`'s impls
    /// for references cannot apply: a reference with something else
    /// ("can't compare `&S` with `S`", or E0369 if the referent has no
    /// `PartialEq` at all), or an integer of unknown type with a
    /// reference, which rustc names by its fallback type.
    /// Whether `lhs == rhs` is one of the compiler's comparisons of an
    /// array with a slice or a reference to one, either way round.
    fn array_slice_eq(&mut self, lhs: Ty, rhs: Ty) -> bool {
        let (lhs, rhs) = (self.shallow_ref(lhs), self.shallow_ref(rhs));
        !matches!(
            (lhs.kind(), rhs.kind()),
            (TyKind::Array(..), TyKind::Array(..))
        ) && array_eq_elems(lhs, rhs).is_some()
    }

    fn cmp_ref_error(&mut self, op: BinaryOp, lhs: Ty, rhs: Ty) -> Option<String> {
        let rhs = self.shallow(rhs);
        let unknown = |cx: &mut Self, ty: Ty| match ty.kind() {
            TyKind::Infer(var) => Some(cx.unknown(var).0),
            _ => None,
        };
        let is_ref = |ty: Ty| matches!(ty.kind(), TyKind::Ref(..));
        let eq = *self.items.lang_traits.get(&Symbol::intern("eq"))?;
        let equality = matches!(op, BinaryOp::Cmp(CmpOp::Eq | CmpOp::Ne));
        // A reference to a slice with an array: `s == [1, 2]`.
        if self.array_slice_eq(lhs, rhs) {
            return None;
        }
        // An impl for the reference itself: `alloc`'s `&str == String`.
        if equality
            && is_ref(lhs)
            && unknown(self, rhs).is_none()
            && self.probe(|cx| cx.may_hold(lhs, eq, Some(&[rhs]), 0))
        {
            return None;
        }
        match lhs.kind() {
            TyKind::Ref(_, pointee)
                if equality && !is_ref(rhs) && unknown(self, rhs) != Some(false) =>
            {
                if rhs == Ty::ERROR || pointee == Ty::ERROR {
                    return None;
                }
                let (l, r) = (self.describe(lhs), self.describe(rhs));
                Some(if self.may_implement(pointee, eq) {
                    format!("can't compare `{l}` with `{r}`")
                } else {
                    binary_error(op, &l, &r)
                })
            }
            TyKind::Infer(_) if unknown(self, lhs) == Some(true) && is_ref(rhs) => {
                Some(format!("can't compare `i32` with `{}`", self.describe(rhs)))
            }
            _ => None,
        }
    }

    /// `-a` or `!a` where `a` is a struct, a generic parameter, an
    /// associated type or a reference: `Neg::neg(a)` or `Not::not(a)`.
    fn overload_unary(&mut self, id: ExprId, op: UnaryOp, ty: Ty) -> Option<Ty> {
        if !matches!(
            self.shallow(ty).kind(),
            TyKind::Adt(..)
                | TyKind::Param(_)
                | TyKind::Alias(_)
                | TyKind::Opaque(_)
                | TyKind::Ref(..)
        ) {
            return None;
        }
        let range = self.range(id);
        let (lang, method, text) = match op {
            UnaryOp::Neg => ("neg", "neg", "-"),
            UnaryOp::Not => ("not", "not", "!"),
            UnaryOp::Deref => return None,
        };
        let found = self
            .items
            .lang_traits
            .get(&Symbol::intern(lang))
            .and_then(|&t| {
                Some((
                    t,
                    self.items.traits[t].function(self.items, Symbol::intern(method))?,
                ))
            });
        let Some((t, function)) = found else {
            let ty = self.describe(ty);
            self.error(
                range,
                format!("cannot apply unary operator `{text}` to type `{ty}`"),
            );
            return Some(Ty::ERROR);
        };
        let holds = self.may_implement(ty, t);
        let trait_ref = crate::TraitRef {
            trait_: t,
            name: self.items.traits[t].name,
            args: &[],
        };
        self.register(
            trait_ref.with_self(ty),
            range,
            solve::ObligationKind::Operator {
                op: solve::Op::Unary(op),
                lhs: ty,
                rhs: ty,
            },
        );
        self.overloads.insert(id, (function, vec![ty]));
        self.select_obligations();
        Some(if holds {
            self.output(trait_ref, ty, range)
        } else {
            Ty::ERROR
        })
    }

    /// `<ty as Tr>::Output`, normalized.
    fn output(&mut self, trait_ref: crate::TraitRef, ty: Ty, range: TextRange) -> Ty {
        let alias =
            flux_solve::traits::alias_of(self.items, trait_ref, ty, Symbol::intern("Output"));
        self.normalize(Ty::alias(alias), range)
    }

    /// Whether the operators on a left operand of type `ty` are the
    /// built-in ones, whose right operand has the same type. Other types'
    /// operators come from traits, which say what the right operand is.
    fn is_primitive_operand(&mut self, ty: Ty) -> bool {
        !matches!(
            self.shallow(ty).kind(),
            TyKind::Ref(..)
                | TyKind::Adt(..)
                | TyKind::Closure(..)
                | TyKind::Tuple([_, ..])
                | TyKind::RawPtr(..)
        )
    }

    /// `lhs op rhs` for an arithmetic or bitwise `op`, also the compound
    /// assignment `lhs op= rhs` (then `lhs` was already inferred).
    fn infer_arith(
        &mut self,
        id: ExprId,
        op: BinaryOp,
        arith: ArithOp,
        lhs: ExprId,
        rhs: ExprId,
    ) -> Ty {
        let ty = match self.expr_types.get(lhs) {
            Some(&ty) => ty,
            None => self.infer_expr(lhs),
        };
        let rhs_ty = self.infer_expr(rhs);
        if let Some(ty) = self.overload(id, op, ty, (rhs, rhs_ty)) {
            return ty;
        }
        if matches!(arith, ArithOp::Shl | ArithOp::Shr) {
            self.deferred.push(Deferred::ShiftAmount {
                expr: rhs,
                ty: rhs_ty,
            });
        } else if self.is_primitive_operand(ty) {
            self.coerce(rhs_ty, ty, rhs);
        } else {
            // A trait would give the result's type; the deferred check
            // reports the operator.
            self.deferred.push(Deferred::Binary {
                expr: id,
                op,
                ty,
                rhs: rhs_ty,
            });
            return Ty::ERROR;
        }
        self.deferred.push(Deferred::Binary {
            expr: id,
            op,
            ty,
            rhs: rhs_ty,
        });
        ty
    }

    /// The left side of an assignment must be a local or a field of one;
    /// a local without `mut` only if it was declared without a value
    /// (`let x; x = 1;`). Assignments to fields are checked with
    /// initialization, in MIR.
    fn check_place(&mut self, assignment: ExprId, lhs: ExprId, plain: bool) {
        if plain && let Expr::Tuple(fields) = self.body.exprs[lhs] {
            let body = self.body;
            for field in body.lists[fields].iter().copied() {
                self.check_place(assignment, field, true);
            }
            return;
        }
        self.mutable_place(lhs, true, self.range(assignment));
        match self.body.exprs[lhs] {
            Expr::Field { .. }
            | Expr::Index { .. }
            | Expr::Unary {
                op: UnaryOp::Deref, ..
            } => {
                // A field or element of a local, or anything behind a
                // pointer.
                let mut base = lhs;
                loop {
                    match self.body.exprs[base] {
                        Expr::Field { expr, .. } => {
                            // A call returning a reference (or a Deref owner)
                            // supplies a place behind its implicit dereference.
                            // MIR checks whether that place is mutable.
                            if self.field_derefs.get(base).is_some() {
                                return;
                            }
                            base = expr;
                        }
                        Expr::Index { base: inner, .. } => {
                            // Behind a pointer, or what `index_mut`
                            // returns a reference to.
                            if self.field_derefs.get(base).is_some()
                                || self.overloads.get(base).is_some()
                            {
                                return;
                            }
                            base = inner;
                        }
                        Expr::Unary {
                            op: UnaryOp::Deref, ..
                        } => return,
                        _ => break,
                    }
                }
                if !matches!(
                    self.body.exprs[base],
                    Expr::Path(Res::Local(_) | Res::Static(_) | Res::Err) | Expr::Missing
                ) {
                    self.error(
                        self.range(lhs),
                        "assigning to fields of temporaries is not supported yet",
                    );
                }
            }
            // A binding outside the closure being inferred is captured;
            // the borrow checker checks what the closure does with it.
            Expr::Path(Res::Local(binding))
                if self
                    .closure_locals
                    .last()
                    .is_some_and(|locals| !locals.contains(&binding)) => {}
            Expr::Path(Res::Local(binding)) => {
                let data = &self.body.bindings[binding];
                let first_assignment = plain && self.uninit_bindings.contains(&binding);
                if !data.mutable && !first_assignment {
                    let name = data.name;
                    let is_param = self.body.lists[self.body.params]
                        .iter()
                        .any(|&p| matches!(self.body.pats[p], Pat::Bind { binding: b, .. } if b == binding));
                    let message = if is_param {
                        format!("cannot assign to immutable argument `{name}`")
                    } else {
                        format!("cannot assign twice to immutable variable `{name}`")
                    };
                    self.error(self.range(assignment), message);
                }
            }
            // Checked with borrows: only a `static mut` may be assigned.
            Expr::Path(Res::Static(_) | Res::Err) | Expr::Missing => {}
            _ => self.error(self.range(lhs), "invalid left-hand side of assignment"),
        }
    }

    /// Whether `expr` is a `static mut` or a field of one.
    fn in_static_mut(&self, expr: ExprId) -> bool {
        match self.body.exprs[expr] {
            Expr::Path(Res::Static(c)) => self.items.consts[c].is_static_mut(),
            Expr::Field { expr, .. } => self.in_static_mut(expr),
            _ => false,
        }
    }

    /// Reports a reference to a `static mut` made by `expr`, as edition
    /// 2024's deny-by-default `static_mut_refs` lint does.
    fn static_mut_ref(&mut self, expr: ExprId, mutable: bool) {
        if self.expression_edition(expr) != flux_syntax::Edition::E2024 {
            return;
        }
        let what = if mutable { "mutable" } else { "shared" };
        self.error(
            self.range(expr),
            format!("creating a {what} reference to mutable static"),
        );
    }

    fn resolve_auto_trait_predicate(
        &mut self,
        pred: Predicate,
        reported: &mut FxHashSet<InferVar>,
    ) -> Predicate {
        Predicate {
            self_ty: self.resolve(pred.self_ty, reported),
            trait_ref: crate::TraitRef {
                args: crate::ty::map_list(pred.trait_ref.args, |ty| self.resolve(ty, reported)),
                ..pred.trait_ref
            },
        }
    }

    // Finishing.

    fn finish(mut self) -> InferenceResult {
        let mut reported = std::mem::take(&mut self.reported_vars);
        for (expr, residual, ret) in std::mem::take(&mut self.pending_try_returns) {
            self.check_try_return(expr, residual, ret);
        }
        // Comparisons of unannotated closure parameters may learn their
        // operand types only from later uses. Select their trait operations
        // before resolving maps or analyzing captures, not as builtin ops.
        let deferred = std::mem::take(&mut self.deferred);
        for check in deferred {
            if let Deferred::Binary {
                expr,
                op: BinaryOp::Cmp(cmp),
                ty,
                rhs,
            } = check
                && let Expr::Binary { rhs: right, .. } = self.body.exprs[expr]
                && matches!(
                    self.shallow(ty).kind(),
                    TyKind::Adt(..)
                        | TyKind::Param(_)
                        | TyKind::Alias(_)
                        | TyKind::Opaque(_)
                        | TyKind::Ref(..)
                        | TyKind::Array(..)
                        | TyKind::Slice(_)
                        | TyKind::Str
                        | TyKind::CStr
                        | TyKind::Tuple([_, ..])
                )
                && self
                    .overload(expr, BinaryOp::Cmp(cmp), ty, (right, rhs))
                    .is_some()
            {
                continue;
            }
            self.deferred.push(check);
        }
        // Associated output obligations can settle a `?` result or a nested
        // opaque return before never fallback. In particular, a returned
        // opaque value may already supply the hidden type through its bounds.
        let try_outputs = std::mem::take(&mut self.try_outputs);
        if !self.closures.is_empty()
            || !self.own_opaques.is_empty()
            || try_outputs
                .iter()
                .any(|&ty| matches!(self.shallow(ty).kind(), TyKind::Infer(_)))
        {
            self.select_obligations();
        }
        // Closure captures also need numeric literal defaults and the types
        // inferred by trait selection.
        if !self.closures.is_empty() {
            self.default_numeric_vars();
            self.analyze_closures();
        }
        // As in rustc, a hidden type nothing decides (the function only
        // calls itself) is `!`.
        for v in self.own_opaques.clone() {
            if let TyKind::Infer(var) = self.shallow(v).kind()
                && !self.unknown(var).0
            {
                self.set_var(var, VarValue::Known(Ty::NEVER));
            }
        }
        // Resolve unconstrained outputs fed only by divergence before trait
        // obligations ask whether their fallback type implements a bound.
        // `?` supplies a diverging break arm in every edition.
        for output in try_outputs {
            if let TyKind::Infer(var) = self.shallow(output).kind()
                && !self.unknown(var).0
                && !self.float_var(var)
            {
                self.set_var(var, VarValue::Known(Ty::NEVER));
            }
        }
        let match_outputs = std::mem::take(&mut self.diverging_match_outputs);
        if match_outputs
            .iter()
            .any(|&ty| matches!(self.shallow(ty).kind(), TyKind::Infer(_)))
        {
            // A later use or associated output may still constrain the
            // common type of a match. Keep its fallback until inference
            // has finished with those uses.
            self.select_obligations();
            for output in match_outputs {
                self.mark_diverging_result(output);
            }
        }
        for index in 0..self.vars.len() {
            if matches!(
                self.vars[index].0,
                VarValue::Unknown {
                    int: false,
                    float: false,
                    diverging: true,
                }
            ) {
                self.set_var(InferVar(index as u32), VarValue::Known(Ty::NEVER));
            }
        }
        // A contextual `as _` can learn its function-pointer target only
        // after the enclosing iterator or result type has been constrained.
        // Reify before resolving the item's generic arguments or reporting
        // ambiguous obligations, using the ordinary ABI and binder checks.
        self.select_obligations();
        let deferred = std::mem::take(&mut self.deferred);
        for check in deferred {
            if let Deferred::OpaqueBorrow {
                expr,
                actual,
                expected,
                source,
            } = check
            {
                // Numeric hidden types may still need their usual fallback.
                let source = self.shallow(source);
                let source = if matches!(source.kind(), TyKind::Infer(_)) {
                    self.resolve(source, &mut reported)
                } else {
                    source
                };
                if source != Ty::ERROR {
                    self.coerce(actual, expected, expr);
                }
                continue;
            }
            if let Deferred::Cast { expr, from, to } = check
                && let Expr::Cast { expr: operand, .. } = self.body.exprs[expr]
            {
                self.infer_reference_to_raw_cast(operand, from, to, true);
                match (self.shallow(from).kind(), self.shallow(to).kind()) {
                    (TyKind::RawPtr(_, source), TyKind::RawPtr(_, target))
                        if matches!(self.shallow(source).kind(), TyKind::Infer(_))
                            && !matches!(self.shallow(target).kind(), TyKind::Infer(_)) =>
                    {
                        self.unify(source, target);
                    }
                    (TyKind::FnDef(_) | TyKind::FnPtr(_), TyKind::FnPtr(_)) => {
                        self.coerce(from, to, operand);
                        continue;
                    }
                    (_, target)
                        if (matches!(target, TyKind::Ref(..))
                            || self.owned_pointer_cast(from, to))
                            && self.can_coerce(from, to, operand) =>
                    {
                        self.coerce(from, to, operand);
                        continue;
                    }
                    _ => {}
                }
            }
            self.deferred.push(check);
        }
        self.finish_obligations(&mut reported);
        // Expected types and trait selection get first choice of a cast's
        // target. An otherwise unconstrained raw pointee keeps the source
        // pointee, including through intermediate casts in a cast chain.
        for check in self.deferred.clone() {
            if let Deferred::Cast { from, to, .. } = check
                && let (TyKind::RawPtr(_, source), TyKind::RawPtr(_, target)) =
                    (self.shallow(from).kind(), self.shallow(to).kind())
                && matches!(self.shallow(target).kind(), TyKind::Infer(_))
            {
                self.unify(source, target);
            }
        }
        // Once the surrounding expression fixes an inferred cast target,
        // record any object coercion or shared reborrow in the operand's
        // adjustments so MIR checks the resulting borrow or unsizing.
        let deferred = std::mem::take(&mut self.deferred);
        let mut late_coercion = false;
        for check in deferred {
            if let Deferred::Cast { expr, from, to } = check {
                let from = self.resolve(from, &mut reported);
                let to = self.resolve(to, &mut reported);
                let object_pointer = |ty: Ty| matches!(ty.kind(), TyKind::Ref(_, object) | TyKind::RawPtr(_, object) if object.is_dyn());
                if let Expr::Cast { expr: operand, .. } = self.body.exprs[expr] {
                    let shared_reborrow = matches!(
                        (from.kind(), to.kind()),
                        (TyKind::Ref(Mutability::Mut, a), TyKind::Ref(Mutability::Not, b)) if a == b
                    );
                    if (shared_reborrow
                        || object_pointer(from) && object_pointer(to)
                        || self.owned_pointer_cast(from, to))
                        && self.can_coerce(from, to, operand)
                    {
                        self.coerce(from, to, operand);
                        late_coercion = true;
                        continue;
                    }
                    let from = self.function_address_operand(expr, operand, from, to);
                    self.deferred.push(Deferred::Cast { expr, from, to });
                    continue;
                }
            }
            self.deferred.push(check);
        }
        // The selected pointer target can introduce more object bounds.
        if late_coercion && (!self.obligations.is_empty() || !self.projections.is_empty()) {
            self.finish_obligations(&mut reported);
        }
        let opaques = self.hidden_types(&mut reported);
        self.report_unknown_lets(&mut reported);
        // HIR indices retain the maps' index order without an entry snapshot.
        for (expr, _) in self.body.exprs.iter() {
            if let Some(&ty) = self.expr_types.get(expr) {
                let ty = self.resolve(ty, &mut reported);
                self.expr_types.insert(expr, ty);
            }
            if let Some((ty, fields)) = self.offsets.get(expr).cloned() {
                let ty = self.resolve(ty, &mut reported);
                self.offsets.insert(expr, (ty, fields));
            }
        }
        for (binding, _) in self.body.bindings.iter() {
            if let Some(&ty) = self.binding_types.get(binding) {
                let ty = self.resolve(ty, &mut reported);
                self.binding_types.insert(binding, ty);
            }
        }
        let instances = std::mem::take(&mut self.calls);
        let mut calls = ArenaMap::new();
        for (expr, (function, args)) in instances.iter() {
            let function = *function;
            let args = crate::ty::map_list(args, |a| self.resolve(a, &mut reported));
            self.check_sized_args(expr, function, args);
            self.check_trait_default_regions(expr, self.items.functions[function].owner, args);
            if self.items.functions[function].ctor.is_some()
                && self
                    .sigs
                    .is_unsized(self.sigs.fns[function].ret.subst(args))
            {
                self.error(self.range(expr), "constructor arguments must be sized");
            }
            calls.insert(expr, Instance { function, args });
        }
        // Lifetimes are separate from erased `Ty`. Preserve the slots of each
        // explicitly written function type argument for call instantiation.
        let mut direct = FxHashSet::default();
        for (expr, data) in self.body.exprs.iter() {
            match data {
                Expr::Call { callee, .. } => {
                    direct.insert(*callee);
                }
                Expr::MethodCall { .. } => {
                    direct.insert(expr);
                }
                _ => {}
            }
        }
        let mut call_regions = ArenaMap::new();
        let mut item_value_regions = Vec::new();
        for (expr, instance) in calls.iter() {
            let written = self
                .body
                .generic_args
                .get(expr)
                .and_then(|g| g.item.as_ref());
            let count = self.items.functions[instance.function].generics.len();
            let offset = instance.args.len().saturating_sub(count);
            let mut written_types: Vec<_> = written
                .into_iter()
                .flat_map(|w| w.types.iter().enumerate())
                .map(|(i, &ty)| ((offset + i) as u32, ty, false))
                .collect();
            // `S::<'a>::f` for an inherent `f`: the written type is the
            // `impl` block's self type, instantiated with the call's
            // arguments.
            let mut impl_self = None;
            if let Expr::Path(Res::Assoc {
                ty: Some(written), ..
            }) = self.body.exprs[expr]
            {
                let owner = self.items.functions[instance.function].owner;
                if matches!(owner, Some(flux_hir::Owner::Trait(_))) {
                    written_types.push((0, written, true));
                } else if let Some(imp) = owner.and_then(flux_hir::Owner::as_impl)
                    && matches!(self.body.types[written], flux_hir::TypeRef::Path(_))
                {
                    impl_self = Some((imp, written));
                } else {
                    let mut lifetimes = Vec::new();
                    crate::regions::lifetimes_in(&self.body.types[written], &mut lifetimes);
                    if let Some(lifetime) = lifetimes.iter().find(|l| !l.is_anonymous()) {
                        self.error(
                            lifetime.range,
                            "named lifetimes in inherent reference paths are not supported yet",
                        );
                    }
                }
            }
            let mut tables = Vec::new();
            if let Some(written) = written.filter(|written| !written.lifetimes.is_empty())
                && direct.contains(&expr)
                && let Some(slots) =
                    crate::regions::named_call_lifetimes(self.items, self.sigs, instance.function)
            {
                let want = slots.len();
                if written.lifetimes.len() != want {
                    self.error(
                        written.segment,
                        format!(
                            "function takes {want} lifetime arguments but {} were supplied",
                            written.lifetimes.len()
                        ),
                    );
                } else {
                    let mut walker = self.body_walker();
                    let row = written
                        .lifetimes
                        .iter()
                        .map(|&lifetime| walker.named(lifetime))
                        .collect();
                    self.report_walker_errors(walker.errors);
                    tables.push((crate::regions::FUNCTION_LIFETIMES_ARG, row));
                }
            }
            for (index, written, receiver) in written_types {
                let Some(&ty) = instance.args.get(index as usize) else {
                    continue;
                };
                let regions = if receiver {
                    self.written_associated_receiver_regions(expr, written, ty, None)
                } else {
                    self.written_type_regions(written, ty)
                };
                let Some(regions) = regions else {
                    continue;
                };
                if regions.iter().any(|r| *r != crate::regions::Region::Erased) {
                    tables.push((index, regions));
                }
            }
            let segment_self = match self.body.exprs[expr] {
                Expr::Path(Res::Function(_)) => self
                    .body
                    .generic_args
                    .get(expr)
                    .and_then(|g| g.ty.as_ref())
                    .zip(self.items.impl_of(instance.function)),
                _ => None,
            };
            if let Expr::Path(Res::Assoc {
                trait_: Some(t), ..
            }) = self.body.exprs[expr]
                && let Some(written) = self.body.generic_args.get(expr).and_then(|g| g.ty.as_ref())
                && self.items.functions[instance.function].owner == Some(flux_hir::Owner::Trait(t))
                && let Some(regions) = self.written_trait_lifetimes(t, written)
                && regions.iter().any(|r| *r != crate::regions::Region::Erased)
            {
                tables.push((crate::regions::TRAIT_LIFETIMES_ARG, regions));
            }
            if impl_self.is_some() || segment_self.is_some() {
                let imp = impl_self.map_or_else(|| segment_self.unwrap().1, |(imp, _)| imp);
                let count = self.items.impls[imp].generics.len();
                let self_ty = self
                    .sigs
                    .impls
                    .get(imp)
                    .copied()
                    .unwrap_or(Ty::ERROR)
                    .subst(&instance.args[..count.min(instance.args.len())]);
                let regions = match (impl_self, segment_self) {
                    (Some((_, written)), _) => {
                        self.written_associated_receiver_regions(expr, written, self_ty, None)
                    }
                    (None, Some((written, _))) => self.written_adt_regions(written, self_ty),
                    (None, None) => unreachable!("checked above"),
                };
                if let Some(regions) = regions
                    && regions.iter().any(|r| *r != crate::regions::Region::Erased)
                {
                    tables.push((crate::regions::IMPL_SELF_ARG, regions));
                }
            }
            if !tables.is_empty() {
                // Immediate reification keeps these rows on its pointer temporary.
                // Immediate calls and reifications consume their written
                // arguments directly. Stored items keep them with the value.
                if direct.contains(&expr) || self.reified.get(expr).is_some() {
                    call_regions.insert(expr, tables);
                } else if let Some(&ty) = self.expr_types.get(expr)
                    && let TyKind::FnDef(def) = ty.kind()
                    && crate::regions::slots(self.items, ty) != 0
                {
                    use crate::regions::{IMPL_SELF_ARG, Region, TRAIT_LIFETIMES_ARG, slots};
                    let owner = def.owner_lifetimes as usize;
                    let mut row = vec![Region::Erased; slots(self.items, ty)];
                    for (index, written) in tables {
                        if index == IMPL_SELF_ARG {
                            if self
                                .function_item_self_regions(def, &written, &mut row)
                                .is_none()
                            {
                                self.error(
                                    self.range(expr),
                                    "unrepresented function item self type lifetimes",
                                );
                            }
                            continue;
                        }
                        let span = if index == TRAIT_LIFETIMES_ARG {
                            0..owner
                        } else if let Some(arg) = def.args.get(index as usize) {
                            let start = def.fixed_region_count()
                                + def.args[..index as usize]
                                    .iter()
                                    .map(|&t| slots(self.items, t))
                                    .sum::<usize>();
                            start..start + slots(self.items, *arg)
                        } else {
                            self.error(
                                self.range(expr),
                                "unrepresented function item lifetime arguments",
                            );
                            continue;
                        };
                        if span.len() != written.len() {
                            self.error(
                                self.range(expr),
                                "unrepresented function item lifetime arguments",
                            );
                            continue;
                        }
                        row[span].copy_from_slice(&written);
                    }
                    item_value_regions.push((expr, row.into_boxed_slice()));
                } else {
                    // A discarded transmute item asserts that the two layouts
                    // have equal size. It cannot escape or use erased lifetimes.
                    let assert_size = self.items.functions[instance.function].intrinsic
                        == Some(flux_hir::Intrinsic::Transmute)
                        && self.body.exprs.values().any(|body| {
                            let Expr::Block { stmts, .. } = body else {
                                return false;
                            };
                            self.body.lists[*stmts].iter().any(|stmt| {
                                matches!(stmt,
                                Stmt::Let { pat, ty: None, init: Some(init), else_branch: None }
                                if *init == expr && matches!(self.body.pats[*pat], Pat::Wild))
                            })
                        });
                    if !assert_size {
                        self.error(
                            self.range(expr),
                            "lifetimes in function item values are not supported yet",
                        );
                    }
                }
            }
        }
        let used = std::mem::take(&mut self.consts);
        let mut consts = ArenaMap::new();
        let mut const_arg_regions = ArenaMap::new();
        for (expr, (konst, args)) in used.iter() {
            let konst = *konst;
            let args = crate::ty::map_list(args, |a| self.resolve(a, &mut reported));
            self.check_trait_default_regions(expr, self.items.consts[konst].owner, args);
            let instance = ConstInstance { konst, args };
            if let Some(rows) = self.constant_arg_regions(expr, instance) {
                const_arg_regions.insert(expr, rows);
            }
            consts.insert(expr, instance);
        }
        self.consts = used;
        let mut expr_regions = self.constructor_regions(&calls, &consts, &const_arg_regions);
        for (expr, row) in item_value_regions {
            expr_regions.insert(expr, row);
        }
        let variants = self
            .associated_variants
            .iter()
            .map(|(expr, _)| expr)
            .collect::<Vec<_>>();
        for expr in variants {
            let Expr::Call { callee, .. } = self.body.exprs[expr] else {
                continue;
            };
            let Expr::Path(Res::Assoc {
                ty: Some(written), ..
            }) = self.body.exprs[callee]
            else {
                continue;
            };
            let Some(&ty) = self.expr_types.get(expr) else {
                continue;
            };
            if ty.has_error() || crate::regions::slots(self.items, ty) == 0 {
                continue;
            }
            match self.written_type_regions(written, ty) {
                Some(row) if row.len() == crate::regions::slots(self.items, ty) => {
                    expr_regions.insert(expr, row);
                }
                _ => self.error(
                    self.range(callee),
                    "associated variant lifetime arguments are not supported yet",
                ),
            }
        }

        for (expr, data) in self.body.exprs.iter() {
            if let Expr::Cast { ty: written, .. } = data
                && let Some(&ty) = self.expr_types.get(expr)
                && let Some(regions) = self.written_type_regions(*written, ty)
                && regions.iter().any(|r| *r != crate::regions::Region::Erased)
            {
                expr_regions.insert(expr, regions);
            }
        }
        self.calls = instances;
        let overloaded = std::mem::take(&mut self.overloads);
        let mut overloads = ArenaMap::new();
        for (expr, (function, args)) in overloaded.iter() {
            let function = *function;
            let args = crate::ty::map_list(args, |a| self.resolve(a, &mut reported));
            // Trait selection can settle an inferred operand to a scalar.
            // A comparison of two scalars of the same type is built in.
            if let Expr::Binary {
                op: BinaryOp::Cmp(_),
                lhs,
                rhs,
            } = self.body.exprs[expr]
                && let [left, right] = args
                && left == right
                && matches!(
                    left.kind(),
                    TyKind::Int(_) | TyKind::Float(_) | TyKind::Bool | TyKind::Char
                )
                && self.expr_types.get(lhs) == Some(left)
                && self.expr_types.get(rhs) == Some(right)
            {
                continue;
            }
            overloads.insert(expr, Instance { function, args });
        }
        self.overloads = overloaded;
        self.check_const_operators(&overloads);
        let converted = std::mem::take(&mut self.try_conversions);
        let mut try_conversions = ArenaMap::new();
        for (expr, (function, args)) in converted.iter() {
            let function = *function;
            let args = crate::ty::map_list(args, |a| self.resolve(a, &mut reported));
            if args[0] != args[1] {
                try_conversions.insert(expr, Instance { function, args });
            }
        }
        self.try_conversions = converted;
        let mut never_coercions = ArenaMap::new();
        for (expr, _) in self.body.exprs.iter() {
            if let Some(&ty) = self.never_coercions.get(expr) {
                never_coercions.insert(expr, self.resolve(ty, &mut reported));
            }
        }
        let mut unsizes = ArenaMap::new();
        for (expr, _) in self.body.exprs.iter() {
            if let Some(&ty) = self.unsizes.get(expr) {
                unsizes.insert(expr, self.resolve(ty, &mut reported));
            }
        }
        let mut resolve_steps = |cx: &mut Self, map: &ArenaMap<Expr, Vec<OverloadedDeref>>| {
            let mut out = ArenaMap::new();
            for (expr, steps) in map.iter() {
                let steps = steps
                    .iter()
                    .copied()
                    .map(|step| OverloadedDeref {
                        ty: cx.resolve(step.ty, &mut reported),
                        target: cx.resolve(step.target, &mut reported),
                        ..step
                    })
                    .collect();
                out.insert(expr, steps);
            }
            out
        };
        let overloaded = std::mem::take(&mut self.overloaded_derefs);
        let overloaded_derefs = resolve_steps(&mut self, &overloaded);
        let coerced = std::mem::take(&mut self.coercion_derefs);
        let coercion_derefs = resolve_steps(&mut self, &coerced);
        let mut pat_types = ArenaMap::new();
        for (pat, _) in self.body.pats.iter() {
            if let Some(&ty) = self.pat_types.get(pat) {
                pat_types.insert(pat, self.resolve(ty, &mut reported));
            }
        }
        // Walk after inference so placeholders and substituted aliases have the
        // same slot layout as the locals MIR will build.
        let annotations = std::mem::take(&mut self.let_annotations);
        let mut let_regions = ArenaMap::new();
        let closure_params: rustc_hash::FxHashSet<_> = self
            .closure_infos
            .iter()
            .filter(|(_, info)| !info.hinted)
            .flat_map(|(&expr, _)| match &self.body.exprs[expr] {
                Expr::Closure { params, .. } => &self.body.lists[*params],
                _ => &[],
            })
            .copied()
            .collect();
        let mut closure_context_regions = ArenaMap::new();
        for (pat, &(written, ty)) in annotations.iter() {
            let ty = self.resolve(ty, &mut reported);
            let module = self
                .type_modules
                .get(written)
                .copied()
                .unwrap_or(self.module);
            let inferred = self.inferred_body_alias(written);
            let mut walker = self.body_walker();
            if (ty.has_aliases() || inferred.is_some())
                && let Some(f) = self.owner_fn
            {
                // The annotation can be inside a block with its own imports.
                // Resolve owner bounds in the function's declaration scope.
                let function = &self.items.functions[f];
                walker.module = function.loc.module;
                for generics in self
                    .items
                    .owner_generics(function.owner)
                    .into_iter()
                    .chain([&function.generics])
                {
                    walker.add_projection_bounds(generics);
                }
            }
            walker.module = module;
            walker.inferred_root_alias = inferred;
            walker.infer_unknown_owners = false;
            if closure_params.contains(&pat) {
                // The borrow in `&mut _` has a written elision, while all
                // of the pointee's own regions are left to type inference.
                let mut probe = walker.clone();
                let first_elided = (probe.names.len() + probe.fresh.len()) as u32;
                probe.elided = crate::regions::Elided::Fresh;
                let row = probe.regions(&self.body.types[written], ty);
                let context = row
                    .iter()
                    .enumerate()
                    .filter_map(|(index, region)| {
                        (!matches!(region, crate::regions::Region::Param(n) if *n >= first_elided))
                            .then_some(index as u32)
                    })
                    .collect();
                closure_context_regions.insert(pat, context);
            }
            let regions = walker.regions(&self.body.types[written], ty);
            for (range, message) in walker.errors {
                // Normalization may reveal a selected projection only after
                // inference. Preserve its lifetime and membership errors too.
                if !self
                    .diagnostics
                    .iter()
                    .any(|d| d.range == range && d.message == message)
                {
                    self.error(range, message);
                }
            }
            if regions.iter().any(|r| {
                matches!(
                    r,
                    crate::regions::Region::Static | crate::regions::Region::Param(_)
                )
            }) {
                let_regions.insert(pat, (ty, regions));
            }
        }
        self.run_deferred(&mut reported);
        self.check_sized();
        for (call, expr) in self.body.exprs.iter() {
            if let Expr::MethodCall { receiver, .. } = *expr
                && let Some(method) = self.methods.get(call)
                && let Some(m) = method.autoref
                && method.derefs == 0
                && self.in_static_mut(receiver)
            {
                self.static_mut_ref(call, m == Mutability::Mut);
            }
        }
        let mut deferred_pats = false;
        if self.diagnostics.is_empty() && !self.tainted {
            // Patterns that name constants are checked once their values
            // are known, which needs MIR.
            if self.const_pats.is_empty() {
                let found = crate::pats::check_body(
                    self.items,
                    self.module,
                    self.sigs,
                    self.body,
                    self.source_map,
                    &pat_types,
                    &self.resolved_patterns,
                    &self.pat_derefs,
                    &self.expr_types,
                    &ArenaMap::new(),
                    &self.mode_errors,
                );
                self.diagnostics.extend(found);
            } else {
                deferred_pats = true;
                let modes = self.mode_errors.iter();
                let found = modes.map(|&(range, message)| Diagnostic::new(range, message));
                self.diagnostics.extend(found);
            }
        }
        let infos = std::mem::take(&mut self.closure_infos);
        let mut closures = ArenaMap::new();
        for (expr, info) in infos {
            let ty = self.resolve(info.ty, &mut reported);
            let captures = info
                .captures
                .iter()
                .map(|c| Capture {
                    ty: self.resolve(c.ty, &mut reported),
                    ..c.clone()
                })
                .collect();
            let return_regions = match (&self.body.exprs[expr], ty.kind()) {
                (
                    Expr::Closure {
                        ret: Some(written), ..
                    },
                    TyKind::Closure(_, args),
                ) => {
                    let ret = crate::ClosureArgs::split(args).ret();
                    self.written_type_regions(*written, ret)
                        .filter(|row| {
                            row.iter()
                                .any(|region| *region != crate::regions::Region::Erased)
                        })
                        .map(|row| {
                            let range = self
                                .source_map
                                .types
                                .get(*written)
                                .copied()
                                .unwrap_or_default();
                            (row, range)
                        })
                }
                _ => None,
            };
            closures.insert(
                expr,
                ClosureInfo {
                    ty,
                    kind: info.kind,
                    captures,
                    return_regions,
                    hinted: info.hinted,
                },
            );
        }
        let mut reified = ArenaMap::new();
        let reifications = std::mem::take(&mut self.reified);
        for (expr, &ty) in reifications.iter() {
            reified.insert(expr, self.resolve(ty, &mut reported));
        }
        let mut deferred_auto_traits = Vec::new();
        let pending = std::mem::take(&mut self.deferred_auto_traits);
        if !pending.is_empty() {
            let caller_bounds: Box<[_]> = self
                .param_env
                .clone()
                .into_iter()
                .map(|p| self.resolve_auto_trait_predicate(p, &mut reported))
                .collect();
            let caller_projections: Box<[_]> = self
                .caller_projections
                .clone()
                .into_iter()
                .map(|p| crate::Projection {
                    alias: p.alias.map_args(|ty| self.resolve(ty, &mut reported)),
                    ty: self.resolve(p.ty, &mut reported),
                })
                .collect();
            for goal in pending {
                deferred_auto_traits.push(DeferredAutoTrait {
                    predicate: self.resolve_auto_trait_predicate(goal.pred, &mut reported),
                    root: Some(self.resolve_auto_trait_predicate(goal.root, &mut reported)),
                    range: goal.range,
                    caller_bounds: caller_bounds.clone(),
                    caller_projections: caller_projections.clone(),
                    unsized_params: self.unsized_params.clone().into_boxed_slice(),
                });
            }
        }
        InferenceResult {
            deferred_auto_traits,
            never_coercions,
            closures,
            expr_types: self.expr_types,
            binding_types: self.binding_types,
            field_indices: self.field_indices,
            associated_variants: self.associated_variants,
            resolved_patterns: self.resolved_patterns,
            offsets: self.offsets,
            field_derefs: self.field_derefs,
            unsized_indices: self.unsized_indices,
            methods: self.methods,
            reborrows: self.reborrows,
            deref_coercions: self.deref_coercions,
            overloaded_derefs,
            coercion_derefs,
            reified,
            calls,
            call_regions,
            const_arg_regions,
            expr_regions,
            overloads,
            consts,
            compared_refs: self.compared_refs,
            try_conversions,
            pat_types,
            let_regions,
            closure_context_regions,
            pat_derefs: self.pat_derefs,
            pat_refs: self.pat_refs,
            deferred_pats,
            unsizes,
            builtin_methods: self.builtin_methods,
            missing_lens: self.lens.missing.into_inner(),
            opaques,
            new_arg_tys: self.lens.new_arg_tys.into_inner(),
            const_params: self.const_param_uses,
            diagnostics: self.diagnostics,
            warnings: self.warnings,
        }
    }

    /// In a constant or `const fn`, operators that call trait methods:
    /// rustc's `core` implements the operator traits for the integers,
    /// `bool`, references to them, `Option` and `Result` as `const`, but
    /// unstably (E0658, and that the trait is not stable as a const
    /// trait); other types' `impl` blocks are not `const` (E0015).
    fn check_const_operators(&mut self, overloads: &ArenaMap<Expr, Instance>) {
        let found: Vec<_> = self
            .const_operators
            .iter()
            .filter_map(|(expr, &context)| {
                let instance = overloads.get(expr)?;
                let function = &self.items.functions[instance.function];
                let trait_name = match function.owner {
                    Some(flux_hir::Owner::Trait(t)) => self.items.traits[t].name,
                    _ => function.name,
                };
                let core = instance.args.iter().all(|&ty| self.const_operand(ty));
                Some((expr, context, core.then_some(trait_name)))
            })
            .collect();
        for (expr, context, const_trait) in found {
            // rustc points at an index's `[index]`.
            let range = match self.body.exprs[expr] {
                Expr::Index { base, .. } => {
                    TextRange::new(self.range(base).end(), self.range(expr).end())
                }
                _ => self.range(expr),
            };
            match const_trait {
                Some(name) => {
                    self.error(
                        range,
                        format!("cannot call conditionally-const operator in {context}"),
                    );
                    self.error(
                        range,
                        format!("`{name}` is not yet stable as a const trait"),
                    );
                }
                None => self.error(
                    range,
                    format!("cannot call non-const operator in {context}"),
                ),
            }
        }
    }

    /// Whether `core`'s operator impls for `ty` are `const` in rustc's.
    fn const_operand(&self, ty: Ty) -> bool {
        match ty.kind() {
            TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Bool
            | TyKind::Tuple([])
            | TyKind::Error => true,
            TyKind::Ref(_, pointee) | TyKind::Slice(pointee) | TyKind::Array(pointee, _) => {
                self.const_operand(pointee)
            }
            TyKind::Adt(adt, args) => {
                let data = &self.items.structs[adt.strukt];
                self.items.is_core(data.loc.module) && args.iter().all(|&a| self.const_operand(a))
            }
            _ => false,
        }
    }

    /// Reports that `expr`'s type, variable `var`, must be known by now:
    /// at the `let` that bound it if it is a local declared without a
    /// type, as rustc does, else at `range`.
    fn annotations_needed(&mut self, expr: ExprId, var: InferVar, range: TextRange) {
        let root = self.root(var);
        if !self.reported_vars.insert(root) {
            return;
        }
        let body = self.body;
        let let_pat = match body.exprs[self.blame(expr)] {
            // A closure's parameter, where rustc asks for its type.
            Expr::Path(Res::Local(binding))
                if let Some(pat) = body.exprs.values().find_map(|e| match e {
                    Expr::Closure { params, .. } => self.body.lists[*params].iter().copied().find(
                        |&p| matches!(body.pats[p], Pat::Bind { binding: b, .. } if b == binding),
                    ),
                    _ => None,
                }) =>
            {
                Some(pat)
            }
            Expr::Path(Res::Local(binding)) => body.exprs.values().find_map(|e| {
                let Expr::Block { stmts, .. } = e else {
                    return None;
                };
                self.body.lists[*stmts].iter().find_map(|stmt| match *stmt {
                    Stmt::Let { pat, ty: None, .. } => {
                        let mut bound = Vec::new();
                        body.pat_bindings(pat, &mut bound);
                        bound.contains(&binding).then_some(pat)
                    }
                    _ => None,
                })
            }),
            _ => None,
        };
        let range = let_pat
            .and_then(|pat| self.source_map.pats.get(pat).copied())
            .unwrap_or(range);
        self.error(range, "type annotations needed");
    }

    /// Reports `let` bindings without a type whose type is not fully
    /// known, as rustc does, rather than where the unknown part came
    /// from: `let x = f();` for a generic `f`.
    fn report_unknown_lets(&mut self, reported: &mut FxHashSet<InferVar>) {
        // As rustc's writeback, a body with errors reports no unknown
        // types: they likely come from those errors.
        if self.tainted {
            return;
        }
        let body = self.body;
        for (_, expr) in body.exprs.iter() {
            let Expr::Block { stmts, .. } = expr else {
                continue;
            };
            for stmt in self.body.lists[*stmts].iter() {
                let Stmt::Let {
                    pat,
                    ty: None,
                    init: Some(init),
                    ..
                } = *stmt
                else {
                    continue;
                };
                let ty = self.expr_types.get(init).copied().unwrap_or(Ty::ERROR);
                let mut unknown = Vec::new();
                self.unknown_vars(ty, &mut unknown);
                if unknown.is_empty() || unknown.iter().any(|v| reported.contains(v)) {
                    continue;
                }
                let message = match self.shallow(ty).kind() {
                    TyKind::Infer(_) => "type annotations needed".to_owned(),
                    _ => format!("type annotations needed for `{}`", self.describe(ty)),
                };
                let range = self.source_map.pats.get(pat).copied().unwrap_or_default();
                self.error(range, message);
                reported.extend(unknown);
            }
        }
    }

    /// The variables in `ty` that nothing gave a type and that have no
    /// default.
    fn unknown_vars(&mut self, ty: Ty, out: &mut Vec<InferVar>) {
        let ty = self.shallow(ty);
        match ty.kind() {
            TyKind::Infer(var) => {
                if self.unknown(var) == (false, false) {
                    out.push(var);
                }
            }
            _ => {
                for child in ty.children() {
                    self.unknown_vars(child, out);
                }
            }
        }
    }

    /// Whether values of `ty` may have no size known at compile time
    /// here: a slice, `str`, or a parameter without an implicit `Sized`
    /// bound that no bound makes `Sized`.
    fn is_unsized(&mut self, ty: Ty) -> bool {
        let ty = self.shallow(ty);
        if self.param_env.iter().any(|bound| {
            bound.self_ty == ty
                && flux_solve::trait_requires_sized(self.items, bound.trait_ref.trait_)
        }) {
            return false;
        }
        let tail = self.sigs.structural_tail(ty);
        let tail = self.shallow(tail);
        // Only projection selection needs resolved inputs. Walking every
        // child here expands shared tuple DAGs even though only the tail
        // determines whether a value can be unsized.
        let ty = if matches!(tail.kind(), TyKind::Alias(_)) {
            self.known(tail)
        } else {
            tail
        };
        flux_solve::maybe_unsized(
            self.items,
            self.sigs,
            ty,
            &self.unsized_params,
            &self.param_env,
        )
    }

    /// A generic parameter is `Sized` unless it is a trait's `Self` or
    /// bounded `?Sized`: a call of `function` at `expr` with an unsized
    /// argument for one is E0277, reported at the argument whose type
    /// names it, as rustc does.
    fn check_sized_args(&mut self, expr: ExprId, function: FunctionId, args: &[Ty]) {
        let data = &self.items.functions[function];
        let callee_unsized = flux_solve::unsized_params(self.items, data.owner, &data.generics);
        let Some((index, arg)) = args
            .iter()
            .enumerate()
            .find(|&(i, &a)| callee_unsized.get(i) != Some(&true) && self.is_unsized(a))
            .map(|(i, &a)| (i, a))
        else {
            return;
        };
        let body = self.body;
        let values: Vec<ExprId> = match &body.exprs[expr] {
            Expr::MethodCall { receiver, args, .. } => std::iter::once(*receiver)
                .chain(self.body.lists[*args].iter().copied())
                .collect(),
            _ => body
                .exprs
                .values()
                .find_map(|e| match e {
                    Expr::Call { callee, args } if *callee == expr => {
                        Some(self.body.lists[*args].to_vec())
                    }
                    _ => None,
                })
                .unwrap_or_default(),
        };
        let params = &self.sigs[function].params;
        let at = params
            .iter()
            .position(|&p| crate::mentions_param(p, index as u32))
            .and_then(|i| values.get(i))
            .map_or(self.range(expr), |&v| self.range(v));
        self.error(at, crate::unsized_error(arg));
    }

    /// Values must have a size known at compile time (E0277): a slice is
    /// only a place, behind a pointer, that may be borrowed, indexed or
    /// asked its length; a binding of one is reported at its pattern, as
    /// rustc does.
    fn check_sized(&mut self) {
        // Constructor items exist for DST tuple structs. Their synthetic body
        // is a schema; every actual call still needs sized argument values.
        if self
            .owner_fn
            .is_some_and(|f| self.items.functions[f].ctor.is_some())
        {
            return;
        }
        let body = self.body;
        let mut places = FxHashSet::default();
        for (id, expr) in body.exprs.iter() {
            match *expr {
                Expr::Ref { expr, .. }
                | Expr::RawRef { expr, .. }
                | Expr::Field { expr, .. }
                | Expr::Unary {
                    op: UnaryOp::Deref,
                    operand: expr,
                }
                | Expr::Index { base: expr, .. } => {
                    places.insert(expr);
                }
                Expr::MethodCall { receiver, .. }
                    if self.builtin_methods.get(id).is_some()
                        || self.methods.get(id).is_some_and(|m| m.autoref.is_some()) =>
                {
                    places.insert(receiver);
                }
                // Fn and FnMut calls borrow their callee just as methods
                // borrow their receiver. FnOnce still consumes the value.
                Expr::Call { callee, .. }
                    if self
                        .methods
                        .get(id)
                        .is_some_and(|method| method.autoref.is_some()) =>
                {
                    places.insert(callee);
                }
                // An unsized `self` passed on is reported with the
                // parameter it came from, as rustc does.
                Expr::MethodCall { receiver, .. }
                    if self
                        .expr_types
                        .get(receiver)
                        .is_some_and(|t| matches!(t.kind(), TyKind::Param(_))) =>
                {
                    places.insert(receiver);
                }
                // A method a trait object cannot have is reported alone,
                // not also its receiver's size (`(*r).peekable()`).
                Expr::MethodCall { receiver, .. }
                    if self.expr_types.get(id) == Some(&Ty::ERROR)
                        && self
                            .expr_types
                            .get(receiver)
                            .is_some_and(|t| matches!(t.kind(), TyKind::Dynamic(_))) =>
                {
                    places.insert(receiver);
                }
                // Comparisons borrow their operands, even if trait selection
                // failed. Do not add a spurious unsized-move diagnostic then.
                Expr::Binary {
                    op: BinaryOp::Cmp(_),
                    lhs,
                    rhs,
                } => {
                    places.insert(lhs);
                    places.insert(rhs);
                }
                // Compound assignment borrows its left operand mutably.
                Expr::Binary {
                    op: BinaryOp::Assign(Some(_)),
                    lhs,
                    ..
                } => {
                    places.insert(lhs);
                }
                // A place matched, which a slice pattern sees into:
                // `match *s { [x, ..] => .. }`.
                Expr::Match {
                    scrutinee: expr, ..
                }
                | Expr::Let { expr, .. }
                    if self.is_place_expr(expr) =>
                {
                    places.insert(expr);
                }
                _ => {}
            }
        }
        for (pat, data) in body.pats.iter() {
            let Pat::Bind { binding, .. } = data else {
                continue;
            };
            // Parameters are reported with the signature.
            if self.body.lists[body.params].contains(&pat) {
                continue;
            }
            let ty = self.binding_types.get(*binding).copied();
            if let Some(ty) = ty.filter(|&t| self.is_unsized(t))
                && self.pat_refs.get(pat).is_none()
            {
                let range = self.source_map.pats.get(pat).copied().unwrap_or_default();
                self.error(range, crate::unsized_error(ty));
            }
        }
        // A `let`'s value is reported with its binding.
        for expr in body.exprs.values() {
            if let Expr::Block { stmts, .. } = expr {
                for stmt in self.body.lists[*stmts].iter() {
                    if let Stmt::Let {
                        pat,
                        init: Some(init),
                        ..
                    } = *stmt
                        // Destructuring a place observes its elements; it
                        // does not materialize an unsized slice value. An
                        // unsized by-value binding is still rejected above.
                        && (matches!(body.pats[pat], Pat::Bind { .. }) || self.is_place_expr(init))
                        // A call's value must be sized, wherever it goes.
                        && !matches!(body.exprs[init], Expr::Call { .. } | Expr::MethodCall { .. })
                    {
                        places.insert(init);
                    }
                }
            }
        }
        let values: Vec<(ExprId, Ty)> = self
            .expr_types
            .iter()
            .filter(|&(id, ty)| {
                (self.sigs.is_unsized(*ty) || matches!(ty.kind(), TyKind::Param(_)))
                    && (!places.contains(&id)
                        || matches!(body.exprs[id], Expr::Call { .. } | Expr::MethodCall { .. }))
            })
            .map(|(id, ty)| (id, *ty))
            .collect();
        let unsized_values: Vec<(ExprId, Ty)> = values
            .into_iter()
            .filter(|&(_, ty)| self.is_unsized(ty))
            .collect();
        for (expr, ty) in unsized_values {
            self.error(self.range(expr), crate::unsized_error(ty));
        }
    }

    /// `ty` with every variable replaced, at any depth: integer variables
    /// default to `i32`, diverging ones to `!`, and any other unknown
    /// variable is reported once and becomes an error.
    fn resolve(&mut self, ty: Ty, reported: &mut FxHashSet<InferVar>) -> Ty {
        let ty = self.shallow(ty);
        match ty.kind() {
            TyKind::Infer(var) => {
                let (value, origin) = self.vars[var.0 as usize];
                let ty = match value {
                    VarValue::Unknown { float: true, .. } => Ty::float(FloatTy::F64),
                    VarValue::Unknown { int: true, .. } => Ty::int(IntTy::I32),
                    VarValue::Unknown {
                        diverging: true, ..
                    } => Ty::NEVER,
                    _ => {
                        if reported.insert(var) && !self.tainted {
                            self.error(origin, "type annotations needed");
                        }
                        Ty::ERROR
                    }
                };
                self.set_var(var, VarValue::Known(ty));
                ty
            }
            TyKind::FnPtr(sig) if self.inferred_closure_pointers.contains(&ty) => {
                let sig = sig.map(|ty| self.resolve(ty, reported));
                self.closure_pointer_type(sig)
            }
            TyKind::FnPtr(sig)
                if let Some(defs) = self.inferred_item_pointers.get(&ty).cloned() =>
            {
                let sig = sig.map(|ty| self.resolve(ty, reported));
                let args: Vec<_> = defs
                    .iter()
                    .map(|def| {
                        def.args
                            .iter()
                            .map(|&ty| self.resolve(ty, reported))
                            .collect()
                    })
                    .collect();
                self.finish_inferred_item_pointer(sig, &defs, &args)
            }
            _ if ty.has_infer() => ty.map_children(|t| self.resolve(t, reported)),
            _ => ty,
        }
    }

    /// How rustc names `function`, of an inherent `impl` block of a
    /// generic struct or a module of `core`, with generic arguments
    /// `args` (`Option::<i32>::ok_or::<u8>`, `std::cmp::max::<i32>`), and
    /// with its block's parameters (`Option::<T>::ok_or`).
    fn unstable_paths(&self, function: FunctionId, args: &[Ty]) -> (String, String) {
        let items = self.items;
        let data = &items.functions[function];
        let imp = data.owner.and_then(flux_hir::Owner::as_impl);
        let (name, params) = match imp.map(|imp| (&items.impls[imp], imp)) {
            Some((block, _)) => {
                let name = match block.target {
                    Some(flux_hir::ImplTarget::Struct(s)) => items.structs[s].name.to_string(),
                    Some(flux_hir::ImplTarget::Primitive(p)) => p.to_string(),
                    Some(flux_hir::ImplTarget::Object(t)) => {
                        format!("dyn {}", items.traits[t].name)
                    }
                    None => String::new(),
                };
                let params: Vec<String> = block
                    .generics
                    .params
                    .iter()
                    .map(|p| p.name.to_string())
                    .collect();
                (name, params)
            }
            // A free function, by its module, which rustc names from
            // `std`, as the program links it: `std::cmp::max`.
            None => {
                let module = items.module_path(data.loc.module);
                let module = module.strip_prefix("core").unwrap_or(&module);
                (format!("std{module}"), Vec::new())
            }
        };
        let turbofish = |list: &[String]| {
            if list.is_empty() {
                String::new()
            } else {
                format!("::<{}>", list.join(", "))
            }
        };
        let shown: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let (owner_args, own_args) = shown.split_at(params.len().min(shown.len()));
        let path = format!(
            "{name}{}::{}{}",
            turbofish(owner_args),
            data.name,
            turbofish(own_args)
        );
        let generic_path = format!("{name}{}::{}", turbofish(&params), data.name);
        (path, generic_path)
    }

    /// A call of trait `t`'s `function` with generic arguments `args`
    /// (`Self` first) in a constant context: as rustc's `core` makes its
    /// traits' impls for its own types conditionally const, unstably,
    /// E0658 for those, and E0015 for other impls.
    fn const_trait_call(
        &mut self,
        t: flux_hir::TraitId,
        function: FunctionId,
        args: &[Ty],
        (call, whole): (TextRange, TextRange),
        context: &str,
    ) {
        let items = self.items;
        let data = &items.functions[function];
        let tr = &items.traits[t];
        // `<i32 as PartialEq>::eq`: without trailing arguments that are
        // `Self` by default.
        let params = &tr.generics.params;
        let self_ty = args.first().copied().unwrap_or(Ty::ERROR);
        let mut shown = &args[1.min(args.len())..(1 + params.len()).min(args.len())];
        while let [rest @ .., last] = shown
            && *last == self_ty
            && params[rest.len()].default.is_some()
        {
            shown = rest;
        }
        let trait_args = if shown.is_empty() {
            String::new()
        } else {
            let list: Vec<String> = shown.iter().map(|a| a.to_string()).collect();
            format!("<{}>", list.join(", "))
        };
        let path = format!("<{self_ty} as {}{trait_args}>::{}", tr.name, data.name);
        let what = if data.has_self {
            "method"
        } else {
            "associated function"
        };
        let core = items.is_core(tr.loc.module);
        if core && args.iter().all(|&a| self.const_operand(a)) {
            self.error(
                call,
                format!("cannot call conditionally-const {what} `{path}` in {context}"),
            );
            self.error(
                whole,
                format!("`{}` is not yet stable as a const trait", tr.name),
            );
        } else {
            self.error(
                call,
                format!("cannot call non-const {what} `{path}` in {context}"),
            );
        }
    }

    fn run_deferred(&mut self, reported: &mut FxHashSet<InferVar>) {
        // Operands of `-`, where a literal may reach one past the maximum,
        // with the negation, where rustc reports one out of range.
        let negated: FxHashMap<ExprId, ExprId> = self
            .body
            .exprs
            .iter()
            .filter_map(|(id, e)| match e {
                Expr::Unary {
                    op: UnaryOp::Neg,
                    operand,
                } => Some((*operand, id)),
                _ => None,
            })
            .collect();
        for deferred in std::mem::take(&mut self.deferred) {
            match deferred {
                Deferred::OpaqueBorrow { .. } => {
                    unreachable!("opaque borrows are handled during inference")
                }
                Deferred::RepeatCopy { value, elem, len } => {
                    let len = self.resolve(len, reported);
                    let elem = self.resolve(elem, reported);
                    if len != Ty::ERROR
                        && elem != Ty::ERROR
                        && len.as_usize().is_none_or(|n| n > 1)
                        && !self.is_copy_ty(elem)
                    {
                        let ty = self.describe(elem);
                        self.error(
                            self.range(value),
                            format!("the trait bound `{ty}: Copy` is not satisfied"),
                        );
                    }
                }
                Deferred::ConstUnstable {
                    function,
                    args,
                    call,
                    whole,
                    context,
                } => {
                    let args = crate::ty::map_list(args, |a| self.resolve(a, reported));
                    let data = &self.items.functions[function];
                    if let Some(flux_hir::Owner::Trait(t)) = data.owner {
                        self.const_trait_call(t, function, args, (call, whole), context);
                        continue;
                    }
                    let what = match data.owner {
                        Some(_) if data.has_self => "method",
                        Some(_) => "associated function",
                        None => "function",
                    };
                    let (path, generic_path) = self.unstable_paths(function, args);
                    self.error(
                        call,
                        format!("cannot call conditionally-const {what} `{path}` in {context}"),
                    );
                    self.error(
                        whole,
                        format!("`{generic_path}` is not yet stable as a const fn"),
                    );
                }
                Deferred::ConstPat { expr, in_range } => {
                    let range = self.range(expr);
                    let args = self.consts.get(expr).map(|(_, args)| args.clone());
                    let generic = args.into_iter().flatten().any(|a| {
                        let a = self.resolve(a, reported);
                        a.has_params()
                    });
                    if generic {
                        self.error(
                            range,
                            "constant pattern cannot depend on generic parameters",
                        );
                        continue;
                    }
                    let ty = self.expr_types.get(expr).copied().unwrap_or(Ty::ERROR);
                    let ty = self.resolve(ty, reported);
                    // A range reports its other types itself.
                    let string = ty == Ty::new(TyKind::Ref(Mutability::Not, Ty::STR));
                    if !in_range
                        && !string
                        && !crate::structural_pattern_type(self.items, self.sigs, ty)
                    {
                        self.error(
                            range,
                            format!("constants of type `{ty}` in patterns are not supported yet"),
                        );
                    }
                }
                Deferred::RangePat { pat, ty } => {
                    let ty = self.resolve(ty, reported);
                    if !matches!(
                        ty.kind(),
                        TyKind::Int(_) | TyKind::Float(_) | TyKind::Char | TyKind::Error
                    ) {
                        let range = self.source_map.pats.get(pat).copied().unwrap_or_default();
                        self.error(
                            range,
                            "only `char` and numeric types are allowed in range patterns",
                        );
                    }
                }
                Deferred::InlineAsm { expr } => {
                    let Expr::InlineAsm(asm) = &self.body.exprs[expr] else {
                        unreachable!()
                    };
                    for (&operand, &register) in self.body.lists[asm.operands]
                        .iter()
                        .zip(asm.registers.iter())
                    {
                        let ty = self.resolve(self.expr_types[operand], reported);
                        if let Some((_, Some(output))) = asm.outputs.iter().find(|(index, _)| {
                            self.body.lists[asm.operands][*index as usize] == operand
                        }) {
                            let output_ty = self.resolve(self.expr_types[*output], reported);
                            if ty != Ty::ERROR && output_ty != Ty::ERROR && ty != output_ty {
                                self.error(self.range(*output), "different types for split assembly operands are not supported yet");
                            }
                        }
                        if register == flux_hir::AsmRegister::Sym {
                            let symbol = match self.body.exprs[operand] {
                                Expr::Path(Res::Static(_)) => true,
                                Expr::Path(_) => matches!(ty.kind(), TyKind::FnDef(_)),
                                _ => false,
                            };
                            if ty != Ty::ERROR && !symbol {
                                self.error(
                                    self.range(operand),
                                    "expected a function or static symbol",
                                );
                            }
                        } else if ty != Ty::ERROR
                            && !crate::inline_asm::supports(self.items, self.sigs, ty, register)
                        {
                            self.error(
                                self.range(operand),
                                format!(
                                    "type `{ty}` cannot be used with this assembly register class"
                                ),
                            );
                        }
                    }
                    for piece in &asm.template {
                        if let flux_hir::AsmTemplatePiece::Operand {
                            index,
                            modifier: Some(modifier),
                        } = *piece
                        {
                            let valid = match asm.registers[index as usize].class() {
                                flux_hir::AsmRegister::Reg => {
                                    if cfg!(target_arch = "x86_64") {
                                        matches!(modifier, 'l' | 'x' | 'e' | 'r')
                                    } else {
                                        matches!(modifier, 'w' | 'x')
                                    }
                                }
                                flux_hir::AsmRegister::Vreg => {
                                    matches!(modifier, 'v' | 'b' | 'h' | 's' | 'd' | 'q')
                                }
                                flux_hir::AsmRegister::RegByte => false,
                                flux_hir::AsmRegister::XmmReg => modifier == 'x',
                                flux_hir::AsmRegister::Const | flux_hir::AsmRegister::Sym => false,
                                _ => unreachable!(),
                            };
                            if !valid {
                                self.error(
                                    self.range(expr),
                                    "invalid assembly template modifier for register class",
                                );
                            }
                        }
                    }
                }
                Deferred::FloatLiteral { expr, text } => {
                    if let Some(float) = self.expr_types.get(expr).and_then(|ty| ty.as_float()) {
                        let overflow = match float {
                            FloatTy::F32 => {
                                text.as_str().parse::<f32>().is_ok_and(|v| v.is_infinite())
                            }
                            FloatTy::F64 => {
                                text.as_str().parse::<f64>().is_ok_and(|v| v.is_infinite())
                            }
                        };
                        if overflow {
                            self.overflowing_literal(
                                expr,
                                self.range(expr),
                                format!("literal out of range for `{}`", float.name()),
                            );
                        }
                    }
                }
                Deferred::IntLiteral { expr, value } => {
                    let Some(int) = self.expr_types.get(expr).and_then(|ty| ty.as_int()) else {
                        continue;
                    };
                    let max = int.max();
                    let negation = negated.get(&expr).copied();
                    let limit = if negation.is_some() && int.is_signed() {
                        max + 1
                    } else {
                        max
                    };
                    if value > limit {
                        // rustc's lint points at the literal (or its
                        // negation) without parentheses around it.
                        let at = negation.unwrap_or(expr);
                        let range = self
                            .source_map
                            .unparenthesized
                            .get(at)
                            .copied()
                            .unwrap_or_else(|| self.range(at));
                        self.overflowing_literal(
                            expr,
                            range,
                            format!("literal out of range for `{int}`", int = int.name()),
                        );
                    }
                }
                Deferred::Unary { expr, op, ty } => {
                    let ty = self.resolve(ty, reported);
                    let ok = match (op, ty.kind()) {
                        (_, TyKind::Error | TyKind::Never) => true,
                        (UnaryOp::Neg, TyKind::Int(int)) => int.is_signed(),
                        (UnaryOp::Neg, TyKind::Float(_)) => true,
                        (UnaryOp::Not, TyKind::Int(_) | TyKind::Bool) => true,
                        _ => false,
                    };
                    if !ok && self.negated_pats.contains(&expr) {
                        self.error(
                            self.range(expr),
                            format!("the trait bound `{ty}: Neg` is not satisfied"),
                        );
                    } else if !ok {
                        let op = if op == UnaryOp::Neg { "-" } else { "!" };
                        self.error(
                            self.range(expr),
                            format!("cannot apply unary operator `{op}` to type `{ty}`"),
                        );
                    }
                }
                Deferred::Binary { expr, op, ty, rhs } => {
                    let ty = self.resolve(ty, reported);
                    let rhs = self.resolve(rhs, reported);
                    let ok = match (op, ty.kind()) {
                        (_, TyKind::Error | TyKind::Never) => true,
                        (
                            BinaryOp::Cmp(_),
                            TyKind::Int(_) | TyKind::Bool | TyKind::Char | TyKind::Tuple([]),
                        ) => true,
                        (BinaryOp::Cmp(_), TyKind::RawPtr(..)) => true,
                        (BinaryOp::Arith(op) | BinaryOp::Assign(Some(op)), TyKind::Bool) => {
                            matches!(op, ArithOp::BitAnd | ArithOp::BitOr | ArithOp::BitXor)
                        }
                        (BinaryOp::Cmp(_), TyKind::Float(_)) => true,
                        (
                            BinaryOp::Arith(
                                ArithOp::Add
                                | ArithOp::Sub
                                | ArithOp::Mul
                                | ArithOp::Div
                                | ArithOp::Rem,
                            )
                            | BinaryOp::Assign(Some(
                                ArithOp::Add
                                | ArithOp::Sub
                                | ArithOp::Mul
                                | ArithOp::Div
                                | ArithOp::Rem,
                            )),
                            TyKind::Float(_),
                        ) => true,
                        (_, TyKind::Int(_)) => true,
                        _ => false,
                    };
                    if !ok {
                        // rustc points at the operator, except for compound
                        // assignments.
                        let range = match op {
                            BinaryOp::Assign(_) => self.range(expr),
                            _ => self.source_map.ops.get(expr).copied().unwrap_or_default(),
                        };
                        // `&i32 + i32` and `&a == &b` are valid, through
                        // trait implementations.
                        self.error(range, binary_error(op, &ty, &rhs));
                    }
                }
                Deferred::ShiftAmount { expr, ty } => {
                    let ty = self.resolve(ty, reported);
                    if !matches!(ty.kind(), TyKind::Int(_) | TyKind::Error | TyKind::Never) {
                        self.error(
                            self.range(expr),
                            format!("cannot shift by a value of type `{ty}`"),
                        );
                    }
                }
                Deferred::Cast { expr, from, to } => {
                    let from = self.resolve(from, reported);
                    let to = self.resolve(to, reported);
                    let ok = match (from.kind(), to.kind()) {
                        (TyKind::Error | TyKind::Never, _) | (_, TyKind::Error) => true,
                        (TyKind::Int(_) | TyKind::Bool | TyKind::Char, TyKind::Int(_)) => true,
                        (TyKind::Float(_), TyKind::Float(_) | TyKind::Int(_))
                        | (TyKind::Int(_), TyKind::Float(_)) => true,
                        (TyKind::Int(IntTy::U8), TyKind::Char) => true,
                        // A reference as a pointer to what it points to,
                        // or to an array's first element.
                        (TyKind::Ref(m, pointee), TyKind::RawPtr(to_m, target)) => {
                            (m == to_m || m == Mutability::Mut)
                                && (pointee == target
                                    || pointee.sequence_elem() == Some(target)
                                        && matches!(pointee.kind(), TyKind::Array(..)))
                        }
                        // A pointer to a sized type takes no length; a
                        // pointer to a slice or `str` keeps its length.
                        (TyKind::RawPtr(_, a), TyKind::RawPtr(_, b)) => {
                            let source = if self.is_unsized(a) {
                                self.sigs.metadata(a)
                            } else {
                                crate::Metadata::Thin
                            };
                            let target = if self.is_unsized(b) {
                                self.sigs.metadata(b)
                            } else {
                                crate::Metadata::Thin
                            };
                            (target == crate::Metadata::Thin || source == target)
                                && match (a.kind(), b.kind()) {
                                    (TyKind::Dynamic(x), TyKind::Dynamic(y)) => {
                                        crate::objects::same_principal(a, b)
                                            && y.auto_traits
                                                .iter()
                                                .all(|marker| x.auto_traits.contains(marker))
                                    }
                                    (_, TyKind::Dynamic(_)) => false,
                                    _ => true,
                                }
                        }
                        (TyKind::RawPtr(_, pointee), TyKind::Int(_)) => !self.is_unsized(pointee),
                        (TyKind::FnPtr(_), TyKind::Int(_)) => true,
                        (TyKind::FnPtr(_), TyKind::RawPtr(_, pointee)) => !self.is_unsized(pointee),
                        (TyKind::Int(_), TyKind::RawPtr(_, pointee)) => !self.is_unsized(pointee),
                        // A fieldless enum, to its discriminant.
                        (TyKind::Adt(adt, _), TyKind::Int(_)) => {
                            flux_solve::variants(self.sigs, from).is_some_and(|variants| {
                                variants.iter().all(|fields| fields.is_empty())
                            }) && flux_solve::traits::drop_impl(self.items, self.sigs, adt.strukt)
                                .is_none()
                        }
                        _ => from == to,
                    };
                    if !ok {
                        let message = if from.fn_sig().is_some() || to.fn_sig().is_some() {
                            "casts of function items and pointers are not supported yet".to_owned()
                        } else if let (TyKind::RawPtr(..), TyKind::RawPtr(_, b)) =
                            (from.kind(), to.kind())
                            && self.is_unsized(b)
                        {
                            format!("cannot cast thin pointer `{from}` to wide pointer `{to}`")
                        } else if let TyKind::Ref(..) = to.kind() {
                            // Not a coercion, and not a cast either.
                            format!("non-primitive cast: `{from}` as `{to}`")
                        } else if to == Ty::BOOL && from.is_pointer() {
                            format!("cannot cast `{from}` as `bool`")
                        } else if from.is_pointer() || to.is_pointer() {
                            format!("casting `{from}` as `{to}` is invalid")
                        } else if to == Ty::BOOL && (from.as_int().is_some() || from == Ty::CHAR) {
                            format!("cannot cast `{from}` as `bool`")
                        } else if to == Ty::CHAR && (from.as_int().is_some() || from == Ty::BOOL) {
                            format!("only `u8` can be cast as `char`, not `{from}`")
                        } else {
                            format!("non-primitive cast: `{from}` as `{to}`")
                        };
                        self.error(self.range(expr), message);
                    }
                }
                Deferred::VariadicArg { expr, ty } => {
                    let ty = self.resolve(ty, reported);
                    // C promotes narrower arguments to `int`, and rustc makes
                    // the caller write that conversion.
                    let cast_to = match ty.kind() {
                        TyKind::Int(int) if int.bits() < 32 => {
                            Some(if int.is_signed() { "c_int" } else { "c_uint" })
                        }
                        TyKind::Bool => Some("c_int"),
                        TyKind::Float(FloatTy::F32) => Some("c_double"),
                        TyKind::Int(int) if int.bits() == 128 => {
                            self.error(
                                self.range(expr),
                                format!("passing `{ty}` to a variadic function is not supported"),
                            );
                            None
                        }
                        _ => None,
                    };
                    // A reference to a sized value is a pointer, as a raw
                    // pointer is.
                    let ok = match ty.kind() {
                        TyKind::Ref(_, pointee) => !matches!(
                            pointee.kind(),
                            TyKind::Slice(_) | TyKind::Str | TyKind::CStr
                        ),
                        TyKind::Int(_)
                        | TyKind::Float(_)
                        | TyKind::Char
                        | TyKind::RawPtr(..)
                        | TyKind::Error
                        | TyKind::Never => true,
                        _ => false,
                    };
                    if let Some(cast_to) = cast_to {
                        self.error(
                            self.range(expr),
                            format!(
                                "can't pass `{ty}` to variadic function; cast it to `{cast_to}`"
                            ),
                        );
                    } else if let TyKind::FnDef(_) = ty.kind() {
                        self.error(
                            self.range(expr),
                            "can't pass a function item to a variadic function",
                        );
                    } else if !ok {
                        // rustc passes anything else as it is.
                        self.error(
                            self.range(expr),
                            format!("passing `{ty}` to a variadic function is not supported yet"),
                        );
                    }
                }
            }
        }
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

/// rustc's message for an operator its operand types do not support.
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
