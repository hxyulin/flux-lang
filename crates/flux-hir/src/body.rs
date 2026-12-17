//! Function bodies: expressions, patterns and bindings in arenas.

use flux_arena::{Arena, ArenaMap, Idx, SliceId, SlicePool};
use flux_intern::Symbol;
use flux_syntax::TextRange;
use flux_syntax::ast::{BinaryOp, UnaryOp};
use std::sync::Arc;

use crate::{ConstId, FunctionId, StructId, TraitId, TypeRef};

pub type ExprId = Idx<Expr>;
pub type PatId = Idx<Pat>;
pub type BindingId = Idx<Binding>;
pub type TypeRefId = Idx<TypeRef>;

/// Immutable function bodies shared with a retained checked snapshot.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FunctionBodies(ArenaMap<crate::Function, Arc<(Body, BodySourceMap)>>);

impl FunctionBodies {
    pub fn insert(
        &mut self,
        id: FunctionId,
        body: impl Into<Arc<(Body, BodySourceMap)>>,
    ) -> Option<Arc<(Body, BodySourceMap)>> {
        self.0.insert(id, body.into())
    }

    pub fn remove(&mut self, id: FunctionId) -> Option<Arc<(Body, BodySourceMap)>> {
        self.0.remove(id)
    }

    pub fn get(&self, id: FunctionId) -> Option<&(Body, BodySourceMap)> {
        self.0.get(id).map(Arc::as_ref)
    }

    /// Tests allocation identity without comparing the body's full contents.
    pub fn shares(&self, id: FunctionId, other: &Self) -> bool {
        self.0
            .get(id)
            .zip(other.0.get(id))
            .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
    }

    pub(crate) fn shared(&self, id: FunctionId) -> Option<Arc<(Body, BodySourceMap)>> {
        self.0.get(id).cloned()
    }

    pub fn iter(&self) -> impl Iterator<Item = (FunctionId, &(Body, BodySourceMap))> {
        self.0.iter().map(|(id, body)| (id, body.as_ref()))
    }
}

impl std::ops::Index<FunctionId> for FunctionBodies {
    type Output = (Body, BodySourceMap);

    fn index(&self, id: FunctionId) -> &Self::Output {
        &self.0[id]
    }
}

/// One function's code.
#[derive(Debug, PartialEq, Eq)]
pub struct Body {
    pub lists: BodyLists,
    pub exprs: Arena<Expr>,
    pub pats: Arena<Pat>,
    pub bindings: Arena<Binding>,
    pub types: Arena<TypeRef>,
    /// One pattern per parameter, in order.
    pub params: SliceId<PatId>,
    /// The generic arguments written in a `Path`, `Record` or
    /// `MethodCall` expression, for those that have any or go through
    /// `Self`.
    pub generic_args: ArenaMap<Expr, PathGenerics>,
    /// The same for struct and variant patterns, `E::<T>::A(x)`.
    pub pat_generic_args: ArenaMap<Pat, PathGenerics>,
    /// The bindings in later alternatives of or-patterns that bind by
    /// reference where the first binds by value, or the reverse
    /// (reported): how each binds, `ref` (`Some(false)`), `ref mut`
    /// (`Some(true)`) or by value, for the types rustc reports.
    pub alt_by_ref: ArenaMap<Pat, Option<bool>>,
    /// The function's block.
    pub root: ExprId,
    /// The module of each block with items, where the names in it are
    /// resolved.
    pub block_modules: ArenaMap<Expr, crate::ModuleId>,
    /// The blocks written `const { .. }`: inline constants, evaluated as
    /// constants are (rustc's), which see no locals around them.
    pub const_blocks: ArenaMap<Expr, ()>,
    /// Parameter bindings owned by the future that runs an async body.
    pub move_captures: ArenaMap<Binding, ()>,
    /// Coroutines constructed by async closures, with their written move mode.
    pub async_closure_bodies: ArenaMap<Expr, bool>,
    /// Its closures and async blocks, ascending, so inner ones first. Their
    /// position identifies them outside the body: unlike an expression's
    /// number, it does not change with the code around them.
    pub closures: Box<[ExprId]>,
}

impl Body {
    /// The position in [`Body::closures`] of the closure `expr`.
    pub fn closure_index(&self, expr: ExprId) -> u32 {
        let found = self.closures.binary_search(&expr);
        found.expect("the expression is a closure") as u32
    }
}

/// Where each node of a [`Body`] came from. Desugared nodes map to the
/// construct they came from: the `loop` of a `while` maps to the `while`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BodySourceMap {
    /// Syntax identities for scoped lint lookup, including macro expansions.
    pub lint_nodes: Vec<(ExprId, crate::FileId, flux_syntax::NodeId)>,
    /// Token editions survive expansion across crate boundaries.
    pub editions: ArenaMap<Expr, flux_syntax::Edition>,
    pub pat_editions: ArenaMap<Pat, flux_syntax::Edition>,
    pub exprs: ArenaMap<Expr, TextRange>,
    pub pats: ArenaMap<Pat, TextRange>,
    /// Destructuring assignment uses place syntax and never auto-dereferences
    /// the corresponding right-hand value as a match pattern would.
    pub assignment_patterns: ArenaMap<Pat, ()>,
    pub types: ArenaMap<TypeRef, TextRange>,
    /// The field names of a `Field` expression (one) or a `Record`
    /// expression (one per field, in order), and the method name of a
    /// `MethodCall`.
    pub expr_fields: SourceListMap<Expr, TextRange>,
    /// Each field of a `Record` pattern: its name, and the whole field
    /// (`a: b`).
    pub pat_fields: SourceListMap<Pat, (TextRange, TextRange)>,
    /// The operator of a `Binary` expression, the `?` of a `Try`, and
    /// an `Index` expression from its `[` on.
    pub ops: ArenaMap<Expr, TextRange>,
    /// The path of a `Record` expression.
    pub paths: ArenaMap<Expr, TextRange>,
    /// The last segment of a `Path` expression with more than one: the
    /// name of an associated item.
    pub segments: ArenaMap<Expr, TextRange>,
    /// A parenthesized expression's own range, without the parentheses,
    /// which `exprs` includes as rustc's spans do: for what rustc reports
    /// at the expression itself (an out-of-range literal).
    pub unparenthesized: ArenaMap<Expr, TextRange>,
}

impl BodySourceMap {
    pub fn lint_node(&self, expr: ExprId) -> Option<(crate::FileId, flux_syntax::NodeId)> {
        self.lint_nodes
            .binary_search_by_key(&expr.index(), |(id, _, _)| id.index())
            .ok()
            .map(|index| {
                let (_, file, node) = self.lint_nodes[index];
                (file, node)
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    /// Malformed or unsupported; already reported.
    Missing,
    Literal(Literal),
    /// An opaque, always-returning target assembly operation.
    InlineAsm(InlineAsm),
    /// A moved value borrowed in compiler-owned pinned temporary storage.
    Pin(ExprId),
    /// A layout query that does not construct or borrow a value.
    OffsetOf {
        container: TypeRefId,
        fields: Box<[Symbol]>,
    },
    /// A name, resolved.
    Path(Res),
    /// `()` or `(a, b)`.
    Tuple(SliceId<ExprId>),
    Block {
        stmts: SliceId<Stmt>,
        tail: Option<ExprId>,
        is_unsafe: bool,
    },
    /// `if c { .. } else { .. }`. The condition may be or contain
    /// [`Expr::Let`]s, joined by `&&`, whose bindings the `then` branch
    /// sees.
    If {
        condition: ExprId,
        then_branch: ExprId,
        else_branch: Option<ExprId>,
    },
    /// `let pat = expr` in the condition of an `if` or `while`, alone or
    /// in a chain of `&&`: true if the value matches the pattern.
    Let {
        pat: PatId,
        expr: ExprId,
    },
    /// `match scrutinee { arms }`
    Match {
        scrutinee: ExprId,
        arms: SliceId<MatchArm>,
    },
    /// A loop or labeled block; `source` determines whether the body repeats.
    Loop {
        body: ExprId,
        source: LoopSource,
    },
    Break {
        value: Option<ExprId>,
        /// The loop or labeled block it leaves; `None` for invalid targets (reported).
        target: Option<ExprId>,
    },
    Continue {
        target: Option<ExprId>,
    },
    Return {
        value: Option<ExprId>,
    },
    Call {
        callee: ExprId,
        args: SliceId<ExprId>,
    },
    /// `receiver.method(args)`; resolved during type checking.
    MethodCall {
        receiver: ExprId,
        method: Symbol,
        args: SliceId<ExprId>,
    },
    Unary {
        op: UnaryOp,
        operand: ExprId,
    },
    /// Arithmetic, comparisons, `&&`/`||`, and assignments, including
    /// compound ones (`BinaryOp::Assign`).
    Binary {
        op: BinaryOp,
        lhs: ExprId,
        rhs: ExprId,
    },
    Cast {
        expr: ExprId,
        ty: TypeRefId,
    },
    /// `expr?`: the value of an `Option`'s `Some` or a `Result`'s `Ok`,
    /// or else a return of the `None`, or of the `Err` converted with
    /// `From`. rustc desugars it through the unstable `Try` trait, which
    /// only these implement on stable Rust (and `ControlFlow` and
    /// `Poll`, which flux lacks).
    Try {
        expr: ExprId,
    },
    /// `expr.name`, also `tuple.0`; resolved during type checking.
    Field {
        expr: ExprId,
        name: Symbol,
    },
    /// `&expr` or `&mut expr`.
    Ref {
        mutable: bool,
        expr: ExprId,
    },
    /// `&raw const place` or `&raw mut place`: a raw pointer to a place,
    /// made without a reference.
    RawRef {
        mutable: bool,
        expr: ExprId,
    },
    /// `[a, b, c]`.
    Array(SliceId<ExprId>),
    /// `[value; count]`. The count is absent for an inferred length (`_`).
    Repeat {
        value: ExprId,
        count: Option<crate::ArrayLen>,
    },
    /// `base[index]`, of an array or slice.
    Index {
        base: ExprId,
        index: ExprId,
    },
    /// `|a, b: i32| body`, `move |x| -> T { .. }`: a function of its
    /// own whose body is part of this one's, and which may use (capture)
    /// the bindings in scope where it is written. `return` in its body
    /// returns from it.
    Closure {
        params: SliceId<PatId>,
        /// Each parameter's type, if written.
        param_types: SliceId<Option<TypeRefId>>,
        ret: Option<TypeRefId>,
        body: ExprId,
        is_move: bool,
        is_async: bool,
    },
    /// `S { a: 1, b, ..base }` or `E::V { a: 1 }`, in source order.
    Record {
        target: RecordTarget,
        fields: SliceId<(Symbol, ExprId)>,
        spread: Option<ExprId>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordTarget {
    /// A struct or union (variant 0), or an enum variant.
    Nominal(StructId, u32),
    /// An unqualified associated type such as `Self::Mask`. Inference
    /// has the trait bounds and projection equalities needed to resolve it.
    Associated(TypeRefId),
}

/// Register class and direction of an inline assembly operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsmRegister {
    Reg,
    Vreg,
    InputReg,
    InputVreg,
    OutputReg,
    OutputVreg,
    Const,
    RegByte,
    InputRegByte,
    OutputRegByte,
    XmmReg,
    InputXmmReg,
    OutputXmmReg,
    Fixed(Symbol),
    InputFixed(Symbol),
    OutputFixed(Symbol),
    LateOutputFixed(Symbol),
    /// A reference to a function or static symbol in naked assembly.
    Sym,
}

impl AsmRegister {
    pub const fn input_only(self) -> bool {
        matches!(
            self,
            Self::InputReg
                | Self::InputVreg
                | Self::InputRegByte
                | Self::InputXmmReg
                | Self::InputFixed(_)
                | Self::Const
                | Self::Sym
        )
    }

    pub const fn output_only(self) -> bool {
        matches!(
            self,
            Self::OutputReg
                | Self::OutputVreg
                | Self::OutputRegByte
                | Self::OutputXmmReg
                | Self::OutputFixed(_)
                | Self::LateOutputFixed(_)
        )
    }

    pub const fn fixed(self) -> Option<Symbol> {
        match self {
            Self::Fixed(name)
            | Self::InputFixed(name)
            | Self::OutputFixed(name)
            | Self::LateOutputFixed(name) => Some(name),
            _ => None,
        }
    }

    pub fn class(self) -> Self {
        match self {
            Self::Reg | Self::InputReg | Self::OutputReg => Self::Reg,
            Self::Vreg | Self::InputVreg | Self::OutputVreg => Self::Vreg,
            Self::Const => Self::Const,
            Self::Sym => Self::Sym,
            Self::RegByte | Self::InputRegByte | Self::OutputRegByte => Self::RegByte,
            Self::XmmReg | Self::InputXmmReg | Self::OutputXmmReg => Self::XmmReg,
            Self::Fixed(name)
            | Self::InputFixed(name)
            | Self::OutputFixed(name)
            | Self::LateOutputFixed(name) => {
                if name.as_str().starts_with("xmm") {
                    Self::XmmReg
                } else if name.as_str().starts_with('v') {
                    Self::Vreg
                } else {
                    Self::Reg
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsmTemplatePiece {
    Text(Symbol),
    Operand { index: u32, modifier: Option<char> },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AsmOptions {
    pub nomem: bool,
    pub readonly: bool,
    pub preserves_flags: bool,
    pub nostack: bool,
    pub pure: bool,
    pub noreturn: bool,
    pub naked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineAsm {
    pub template: Box<[AsmTemplatePiece]>,
    pub registers: Box<[AsmRegister]>,
    /// Inputs and inout places, evaluated once in source order.
    pub operands: SliceId<ExprId>,
    /// Separate or discarded output places, indexed by operand. None discards
    /// the result while retaining its register and any input evaluation.
    pub outputs: Box<[(u32, Option<ExprId>)]>,
    pub options: AsmOptions,
}

/// `pat if guard => body`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchArm {
    pub pat: PatId,
    pub guard: Option<ExprId>,
    pub body: ExprId,
}

/// The generic arguments of an expression's path, by what they are for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathGenerics {
    /// For the type an associated item is of: `S::<A>::f`.
    pub ty: Option<SegmentArgs>,
    /// For the item named: `f::<A>`, `S::<A>(x)`, `S::<A> { .. }`, or
    /// the method of `x.f::<A>()`.
    pub item: Option<SegmentArgs>,
    /// The type is `Self`, whose generic arguments are the `impl`
    /// block's parameters: `Self::f`, `Self(x)`, `Self { .. }`.
    pub self_type: bool,
    /// An associated path with an explicit receiver type, `<S>::f` or `<S as Tr>::f`.
    pub qualified: bool,
    /// The struct or enum is named by a type alias, whose type, with
    /// the arguments written for the alias, gives its generic
    /// arguments: `A { .. }`, `A::V(x)` for `type A = E<u8>;`.
    pub alias: Option<TypeRefId>,
    /// The complete written type before a qualified variant, as in `<E<u8>>::V`.
    pub qualified_constructor: Option<TypeRefId>,
}

/// The generic arguments after one segment of a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentArgs {
    /// The segment's name.
    pub segment: TextRange,
    /// From `<` to `>`.
    pub range: TextRange,
    /// `'a` in `S::<'a, T>`, which type checking relates to the borrow
    /// checker's regions or reports.
    pub lifetimes: Box<[crate::item_tree::LifetimeRef]>,
    pub types: Box<[TypeRefId]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopSource {
    Loop,
    /// A labeled block: a break target whose body runs once and may fall through.
    Block,
    /// `while cond { body }`, lowered as
    /// `loop { if cond { body } else { break } }`.
    While,
    /// `for pat in head { body }`: the loop of
    /// `match IntoIterator::into_iter(head) { mut iter => loop { match
    /// Iterator::next(&mut iter) { None => break, Some(pat) => body } } }`
    /// ([`Body::for_loop_match`]).
    For,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Literal {
    /// Decimal spelling retained until its target floating-point precision is known.
    Float {
        text: Symbol,
        suffix: Option<Symbol>,
    },
    /// An integer, with its suffix (`u8` in `1u8`) if any.
    Int {
        value: u128,
        suffix: Option<Symbol>,
    },
    Bool(bool),
    /// `'a'`: a `char`.
    Char(char),
    /// `"..."` or `r"..."`: the text, escapes decoded.
    Str(Box<str>),
    /// `b"..."` or `br"..."`: the bytes, escapes decoded. (A byte
    /// literal, `b'a'`, is an [`Literal::Int`] with the suffix `u8`.)
    ByteStr(Box<[u8]>),
    /// `c"..."`: the bytes, escapes decoded, without the terminating NUL.
    CStr(Box<[u8]>),
}

/// What a name refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Res {
    Local(BindingId),
    Function(FunctionId),
    /// A tuple struct's constructor or a unit struct's value.
    Struct(StructId),
    /// An enum's variant: a tuple variant's constructor or a unit
    /// variant's value.
    Variant(StructId, u32),
    /// A constant, free or associated.
    Const(ConstId),
    /// A static, `static X` or `static mut X`: a place, not a value.
    Static(ConstId),
    /// A const generic parameter, `N` in `fn f<const N: usize>`, by name.
    ConstParam(Symbol),
    /// An associated item that type checking finds from a type's inherent
    /// and trait items: `T::f`, `S::f` for a trait's `f`, `Self::f` in a
    /// trait, `<T as Tr>::f` (with `trait_`), or `Tr::f` (without `ty`,
    /// whose `Self` is inferred). The trait's generic arguments, if
    /// written, are the path's `ty` arguments.
    Assoc {
        ty: Option<TypeRefId>,
        trait_: Option<TraitId>,
        name: Symbol,
    },
    /// Unresolved; already reported.
    Err,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stmt {
    Let {
        pat: PatId,
        ty: Option<TypeRefId>,
        init: Option<ExprId>,
        /// `let pat = init else { .. };`: the block, which must diverge,
        /// run if `init` does not match `pat`.
        else_branch: Option<ExprId>,
    },
    Expr {
        expr: ExprId,
        has_semicolon: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pat {
    /// Malformed or unsupported; already reported.
    Missing,
    /// `_`
    Wild,
    /// `x`, `mut x`, `ref x` or `ref mut x`, and with a pattern the value
    /// must match too, `x @ pat`.
    Bind {
        binding: BindingId,
        sub: Option<PatId>,
    },
    /// `(a, b)`; `rest` is the position of `..`, as in `(a, .., z)`.
    Tuple {
        pats: SliceId<PatId>,
        rest: Option<u32>,
    },
    /// `P(a, b)` or `E::V(a, b)`, with `..` like a tuple pattern.
    TupleStruct {
        strukt: StructId,
        /// The variant of an enum; 0 for a struct.
        variant: u32,
        pats: SliceId<PatId>,
        rest: Option<u32>,
    },
    /// `S { a, b: x, .. }` or `E::V { a, .. }`.
    Record {
        strukt: StructId,
        variant: u32,
        fields: SliceId<(Symbol, PatId)>,
        rest: bool,
    },
    /// A unit struct, `U`, or a unit variant, `E::A`.
    Unit(StructId, u32),
    /// A variant of an enum whose type alias needs projection normalization.
    ProjectedVariant {
        owner: TypeRefId,
        name: Symbol,
        fields: VariantPatternFields,
    },
    /// A value to compare with, as an expression: a literal (`1`, `-1`,
    /// `true`) or a path to a constant (`N`, `i32::MAX`, `Self::N`).
    Expr(ExprId),
    /// `a..=b`, `a..b`, `a..` or `..=b`, whose ends are literals or paths
    /// to constants.
    Range {
        start: Option<ExprId>,
        end: Option<ExprId>,
        inclusive: bool,
    },
    /// `a | b`, each alternative binding the same names.
    Or(SliceId<PatId>),
    /// `&pat` or `&mut pat`.
    Ref { pat: PatId, mutable: bool },
    /// `[a, b]`, `[first, .., last]` or `[x, rest @ ..]`: the patterns
    /// before `..`, what `..` is if there is one (a wildcard, or a binding
    /// of the elements it stands for, `rest @ ..`), and those after it.
    Slice {
        prefix: SliceId<PatId>,
        slice: Option<PatId>,
        suffix: SliceId<PatId>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariantPatternFields {
    Tuple {
        pats: SliceId<PatId>,
        rest: Option<u32>,
    },
    Record {
        fields: SliceId<(Symbol, PatId)>,
        rest: bool,
    },
}

impl Pat {
    /// The patterns directly inside this one, in source order, without allocation.
    pub fn children<'a>(&'a self, lists: &'a BodyLists) -> impl Iterator<Item = PatId> + 'a {
        let empty_pats: &[PatId] = &[];
        let empty_fields: &[(Symbol, PatId)] = &[];
        let (pats, middle, suffix, fields) = match self {
            Pat::Tuple { pats, .. }
            | Pat::TupleStruct { pats, .. }
            | Pat::ProjectedVariant {
                fields: VariantPatternFields::Tuple { pats, .. },
                ..
            }
            | Pat::Or(pats) => (&lists[*pats], None, empty_pats, empty_fields),
            Pat::Slice {
                prefix,
                slice,
                suffix,
            } => (&lists[*prefix], *slice, &lists[*suffix], empty_fields),
            Pat::Record { fields, .. }
            | Pat::ProjectedVariant {
                fields: VariantPatternFields::Record { fields, .. },
                ..
            } => (empty_pats, None, empty_pats, &lists[*fields]),
            Pat::Bind { sub, .. } => (empty_pats, *sub, empty_pats, empty_fields),
            Pat::Ref { pat, .. } => (empty_pats, Some(*pat), empty_pats, empty_fields),
            Pat::Missing | Pat::Wild | Pat::Unit(..) | Pat::Expr(_) | Pat::Range { .. } => {
                (empty_pats, None, empty_pats, empty_fields)
            }
        };
        pats.iter()
            .copied()
            .chain(middle)
            .chain(suffix.iter().copied())
            .chain(fields.iter().map(|&(_, p)| p))
    }
}

impl Body {
    /// An unannotated function path, possibly returned from empty blocks.
    pub fn inferred_function_path(&self, mut expr: ExprId) -> Option<FunctionId> {
        loop {
            match self.exprs[expr] {
                Expr::Block {
                    stmts,
                    tail: Some(tail),
                    ..
                } if self.lists[stmts].is_empty() && self.const_blocks.get(expr).is_none() => {
                    expr = tail;
                }
                Expr::Path(Res::Function(function)) if self.generic_args.get(expr).is_none() => {
                    return Some(function);
                }
                _ => return None,
            }
        }
    }

    /// A named or inline constant supplies a fresh value for each array element.
    pub fn repeat_const_operand(&self, value: ExprId) -> bool {
        matches!(
            self.exprs[value],
            Expr::Path(Res::Const(_) | Res::Assoc { .. })
        ) || self.const_blocks.get(value).is_some()
    }

    /// The `match` of `Iterator::next` in a `for` loop's `loop`, and the
    /// loop's own pattern, inside its `Some`.
    pub fn for_loop_match(&self, loop_expr: ExprId) -> Option<(ExprId, PatId)> {
        let Expr::Loop {
            body,
            source: LoopSource::For,
        } = self.exprs[loop_expr]
        else {
            return None;
        };
        let Expr::Block { stmts, .. } = &self.exprs[body] else {
            return None;
        };
        let [Stmt::Expr { expr, .. }] = &self.lists[*stmts] else {
            return None;
        };
        let Expr::Match { arms, .. } = &self.exprs[*expr] else {
            return None;
        };
        let Pat::TupleStruct { pats, .. } = &self.pats[self.lists[*arms].get(1)?.pat] else {
            return None;
        };
        Some((*expr, *self.lists[*pats].first()?))
    }

    /// Every binding in `pat`, in source order, once: an or-pattern's
    /// alternatives bind the same ones.
    pub fn pat_bindings(&self, pat: PatId, out: &mut Vec<BindingId>) {
        match &self.pats[pat] {
            Pat::Bind { binding, .. } if !out.contains(binding) => out.push(*binding),
            Pat::Or(alternatives) => {
                if let Some(&first) = self.lists[*alternatives].first() {
                    self.pat_bindings(first, out);
                }
                return;
            }
            _ => {}
        }
        for child in self.pats[pat].children(&self.lists) {
            self.pat_bindings(child, out);
        }
    }
}

/// A local variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub name: Symbol,
    pub mutable: bool,
    /// `ref x` (`Some(false)`) or `ref mut x` (`Some(true)`): binds a
    /// reference to the matched place rather than its value. Matching a
    /// reference with a pattern that is not one may make a plain binding
    /// one too; type checking says which (`flux_ty`'s binding modes).
    pub by_ref: Option<bool>,
}

/// Flat storage shared by all child lists in one body. Each handle is eight bytes;
/// growing a pool cannot invalidate handles already stored in expressions or patterns.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BodyLists {
    exprs: SlicePool<ExprId>,
    pats: SlicePool<PatId>,
    stmts: SlicePool<Stmt>,
    arms: SlicePool<MatchArm>,
    expr_fields: SlicePool<(Symbol, ExprId)>,
    pat_fields: SlicePool<(Symbol, PatId)>,
    param_types: SlicePool<Option<TypeRefId>>,
}

macro_rules! body_list {
    ($ty:ty, $field:ident) => {
        impl std::ops::Index<SliceId<$ty>> for BodyLists {
            type Output = [$ty];
            fn index(&self, id: SliceId<$ty>) -> &Self::Output {
                &self.$field[id]
            }
        }
        impl BodyList for $ty {
            fn pool(lists: &mut BodyLists) -> &mut SlicePool<Self> {
                &mut lists.$field
            }
        }
    };
}
body_list!(ExprId, exprs);
body_list!(PatId, pats);
body_list!(Stmt, stmts);
body_list!(MatchArm, arms);
body_list!((Symbol, ExprId), expr_fields);
body_list!((Symbol, PatId), pat_fields);
body_list!(Option<TypeRefId>, param_types);

/// A child-list element stored in a [`BodyLists`] pool.
pub trait BodyList: Sized {
    fn pool(lists: &mut BodyLists) -> &mut SlicePool<Self>;
}
impl BodyLists {
    pub fn alloc<T: BodyList>(&mut self, values: impl IntoIterator<Item = T>) -> SliceId<T> {
        T::pool(self).alloc(values)
    }
}

/// Sparse source-map entries backed by a single flat pool rather than one
/// allocation for every expression or pattern with fields.
#[derive(Debug, PartialEq, Eq)]
pub struct SourceListMap<K, T> {
    ranges: ArenaMap<K, SliceId<T>>,
    values: SlicePool<T>,
}
impl<K, T> Default for SourceListMap<K, T> {
    fn default() -> Self {
        Self {
            ranges: ArenaMap::new(),
            values: SlicePool::default(),
        }
    }
}
impl<K, T> SourceListMap<K, T> {
    pub fn insert(&mut self, key: Idx<K>, values: impl IntoIterator<Item = T>) {
        let range = self.values.alloc(values);
        self.ranges.insert(key, range);
    }
    pub fn get(&self, key: Idx<K>) -> Option<&[T]> {
        self.ranges.get(key).map(|&range| &self.values[range])
    }
}
