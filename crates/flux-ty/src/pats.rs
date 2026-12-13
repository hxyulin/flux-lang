//! Checks of a body's patterns once its types are known, as rustc's
//! `check_match` does: `match`es must be exhaustive (E0004), `let` and
//! parameter patterns irrefutable (E0005), range patterns non-empty
//! (E0030, E0579), and binding modifiers must not be written where a
//! pattern borrows implicitly (edition 2024).
//!
//! Exhaustiveness is the usefulness algorithm of Maranget's "Warnings
//! for pattern matching", as rustc implements it: a match is exhaustive
//! if a wildcard is not useful after its arms. Patterns are seen as
//! constructors applied to fields: an enum's variants, `true` and
//! `false`, one constructor for a struct, tuple or reference, and ranges
//! for the integers, split at the bounds the patterns of a column use.
//! What is not covered is reported as rustc does, by witnesses: patterns
//! for values no arm matches (`E::B(_)`, `6_u8..=u8::MAX`).

use flux_arena::ArenaMap;
use flux_hir::{
    Body, BodySourceMap, Diagnostic, Expr, ExprId, ItemTree, Literal, Pat, PatId, Stmt, StructKind,
    UnaryOp,
};
use flux_syntax::TextRange;
use rustc_hash::FxHashMap;

use crate::Signatures;
use crate::ty::{FloatTy, IntTy, Mutability, Ty, TyKind};

/// The pattern checks of a body that type-checked without errors.
/// `consts` are structural values of the paths to constants in its patterns,
/// and `mode_errors` the binding modifiers written
/// where a pattern borrows implicitly, found during inference.
#[allow(clippy::too_many_arguments)]
pub(crate) fn check_body(
    items: &ItemTree,
    module: flux_hir::ModuleId,
    sigs: &Signatures,
    body: &Body,
    source_map: &BodySourceMap,
    pat_types: &ArenaMap<Pat, Ty>,
    resolved_patterns: &ArenaMap<Pat, Pat>,
    pat_derefs: &ArenaMap<Pat, u32>,
    expr_types: &ArenaMap<Expr, Ty>,
    field_derefs: &ArenaMap<Expr, u32>,
    consts: &ArenaMap<Expr, crate::PatternConst>,
    mode_errors: &[(TextRange, &'static str)],
) -> Vec<Diagnostic> {
    let mut cx = Cx {
        items,
        module,
        sigs,
        body,
        pat_types,
        resolved_patterns,
        pat_derefs,
        expr_types,
        field_derefs,
        consts,
        uninhabited: Default::default(),
        diagnostics: mode_errors
            .iter()
            .map(|&(range, message)| Diagnostic::new(range, message))
            .collect(),
    };
    let pat_range = |pat: PatId| source_map.pats.get(pat).copied().unwrap_or_default();
    for (pat, data) in body.pats.iter() {
        let Pat::Range {
            start,
            end: Some(end),
            inclusive,
        } = *data
        else {
            continue;
        };
        let Some(&ty) = pat_types.get(pat) else {
            continue;
        };
        let Some(hi) = cx.range_endpoint(end, ty) else {
            continue;
        };
        if let Some(start) = start {
            if let Some(lo) = cx.range_endpoint(start, ty) {
                if inclusive && lo > hi {
                    cx.error(
                        pat_range(pat),
                        "lower bound for range pattern must be less than or equal to upper bound",
                    );
                } else if !inclusive && lo >= hi {
                    cx.error(
                        pat_range(pat),
                        "lower bound for range pattern must be less than upper bound",
                    );
                }
            }
        } else if !inclusive && hi == IntDomain::of(ty).map_or(0, |domain| domain.finite().0) {
            cx.error(
                pat_range(pat),
                "exclusive upper bound for a range bound cannot be the minimum",
            );
        }
    }
    // Function parameters, then `let`s and `match`es, in order.
    for &param in body.lists[body.params].iter() {
        if let Some(witnesses) = cx.refutable(param, true) {
            let message = format!(
                "refutable pattern in function argument: {}",
                not_covered(&witnesses)
            );
            cx.error(pat_range(param), message);
        }
    }
    // The `match`es `for` loops are, whose own pattern must cover
    // everything.
    let for_matches: FxHashMap<ExprId, PatId> = body
        .exprs
        .iter()
        .filter_map(|(id, _)| body.for_loop_match(id))
        .collect();
    for (id, data) in body.exprs.iter() {
        if let Some(&pat) = for_matches.get(&id) {
            if let Some(witnesses) = cx.refutable(pat, true) {
                let message = format!(
                    "refutable pattern in `for` loop binding: {}",
                    not_covered(&witnesses)
                );
                cx.error(pat_range(pat), message);
            }
            continue;
        }
        match data {
            Expr::Block { stmts, .. } => {
                for stmt in body.lists[*stmts].iter() {
                    if let Stmt::Let {
                        pat,
                        init,
                        else_branch: None,
                        ..
                    } = *stmt
                        && let Some(witnesses) =
                            cx.refutable(pat, init.is_none_or(|init| cx.known_valid(init)))
                    {
                        let message = format!(
                            "refutable pattern in local binding: {}",
                            not_covered(&witnesses)
                        );
                        cx.error(pat_range(pat), message);
                    }
                }
            }
            Expr::Closure { params, .. } => {
                for &param in body.lists[*params].iter() {
                    if let Some(witnesses) = cx.refutable(param, true) {
                        let message = format!(
                            "refutable pattern in closure argument: {}",
                            not_covered(&witnesses)
                        );
                        cx.error(pat_range(param), message);
                    }
                }
            }
            Expr::Match { scrutinee, arms } => {
                let range = source_map
                    .exprs
                    .get(*scrutinee)
                    .copied()
                    .unwrap_or_default();
                let ty = expr_types.get(*scrutinee).copied().unwrap_or(Ty::ERROR);
                if has_error(ty) {
                    continue;
                }
                let rows: Vec<Vec<DPat>> = body.lists[*arms]
                    .iter()
                    .filter(|arm| arm.guard.is_none())
                    .map(|arm| vec![cx.lower(arm.pat)])
                    .collect();
                // An empty `match` on a type other than an enum says so.
                let is_enum = matches!(ty.kind(), TyKind::Adt(adt, _) if sigs.is_enum(adt.strukt));
                if arms.is_empty() && !is_enum && !cx.uninhabited(ty) {
                    cx.error(
                        range,
                        format!("non-exhaustive patterns: type `{ty}` is non-empty"),
                    );
                    continue;
                }
                let valid = cx.known_valid(*scrutinee);
                let witnesses = cx.witnesses(rows, &[Place { ty, valid }], true);
                if !witnesses.is_empty() {
                    let shown: Vec<String> = witnesses.iter().map(|w| cx.show(&w[0])).collect();
                    let message = format!(
                        "non-exhaustive patterns: {} not covered",
                        join_witnesses(&shown)
                    );
                    cx.error(range, message);
                }
            }
            _ => {}
        }
    }
    cx.diagnostics
}

/// "pattern `x` not covered", or "patterns `x` and `y` not covered".
fn not_covered(witnesses: &[String]) -> String {
    let s = if witnesses.len() == 1 { "" } else { "s" };
    format!("pattern{s} {} not covered", join_witnesses(witnesses))
}

/// "`a`", "`a` and `b`", "`a`, `b` and `c`", or "`a`, `b`, `c` and 2
/// more", as rustc lists what is not covered.
fn join_witnesses(witnesses: &[String]) -> String {
    let quoted: Vec<String> = witnesses.iter().map(|w| format!("`{w}`")).collect();
    match quoted.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [head @ .., tail] if head.len() < 3 => format!("{} and {tail}", head.join(", ")),
        _ => format!("{} and {} more", quoted[..3].join(", "), quoted.len() - 3),
    }
}

fn has_error(ty: Ty) -> bool {
    match ty.kind() {
        TyKind::Error | TyKind::Infer(_) => true,
        TyKind::Tuple(elements) | TyKind::Adt(_, elements) => {
            elements.iter().any(|&e| has_error(e))
        }
        TyKind::Ref(_, pointee)
        | TyKind::RawPtr(_, pointee)
        | TyKind::Array(pointee, _)
        | TyKind::Slice(pointee) => has_error(pointee),
        TyKind::FnDef(_) | TyKind::FnPtr(_) => ty.children().any(has_error),
        _ => false,
    }
}

/// A constructor: what a pattern that is not a wildcard says about the
/// value it matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ctor {
    /// A struct's, a tuple's or a reference's only one.
    Single,
    Variant(u32),
    Bool(bool),
    /// Uncovered floats, including NaNs.
    FloatRemainder,
    /// An inclusive interval in a scalar matching domain.
    Range(u128, u128),
    /// A slice of a length, or of at least one (as rustc's); an array, whose
    /// elements between the prefix and the suffix no pattern looks at.
    Slice(SliceKind),
}

/// The lengths of slices a slice constructor stands for: exactly `n`
/// elements, whose fields they all are, or at least `prefix + suffix`,
/// whose fields are the first `prefix` elements and the last `suffix`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SliceKind {
    Fixed(u32),
    VarLen(u32, u32),
}

impl SliceKind {
    fn arity(self) -> u32 {
        match self {
            SliceKind::Fixed(n) => n,
            SliceKind::VarLen(p, s) => p + s,
        }
    }

    /// Whether every slice `self` stands for has a length `other` does.
    fn covered_by(self, other: SliceKind) -> bool {
        match (self, other) {
            (SliceKind::Fixed(n), SliceKind::Fixed(m)) => n == m,
            (SliceKind::Fixed(n), SliceKind::VarLen(p, s)) => p + s <= n,
            (SliceKind::VarLen(..), SliceKind::Fixed(_)) => false,
            (SliceKind::VarLen(p, s), SliceKind::VarLen(q, t)) => q + t <= p + s,
        }
    }
}

/// A pattern as constructors and fields.
#[derive(Debug, Clone)]
enum DPat {
    Wild,
    Ctor(Ctor, Vec<DPat>),
    Or(Vec<DPat>),
}

impl DPat {
    /// Collapse alternatives that cover their whole column before the
    /// usefulness algorithm splits it. Otherwise independent `true | false`
    /// fields repeat the same proof once for every combination of booleans.
    fn or(alternatives: impl Iterator<Item = DPat>) -> DPat {
        let mut out = Vec::new();
        let mut bools = 0;
        for alternative in alternatives {
            match alternative {
                DPat::Wild => return DPat::Wild,
                DPat::Ctor(Ctor::Bool(b), _) => {
                    let bit = if b { 2 } else { 1 };
                    if bools & bit != 0 {
                        continue;
                    }
                    bools |= bit;
                    if bools == 3 {
                        return DPat::Wild;
                    }
                    out.push(DPat::Ctor(Ctor::Bool(b), Vec::new()));
                }
                DPat::Or(nested) => out.extend(nested),
                other => out.push(other),
            }
        }
        if out.len() == 1 {
            out.pop().unwrap()
        } else {
            DPat::Or(out)
        }
    }
}

/// A witness: a pattern for values no arm matches.
#[derive(Debug, Clone)]
enum WPat {
    Wild,
    Ctor(Ty, Ctor, Vec<WPat>),
}

/// A part of the value matched, which a column of patterns is for.
#[derive(Debug, Clone, Copy)]
struct Place {
    ty: Ty,
    /// Whether it certainly holds a value of its type, so that a pattern
    /// need not cover what no value is. What a reference refers to may not.
    valid: bool,
}

struct Cx<'a> {
    items: &'a ItemTree,
    module: flux_hir::ModuleId,
    sigs: &'a Signatures,
    body: &'a Body,
    pat_types: &'a ArenaMap<Pat, Ty>,
    resolved_patterns: &'a ArenaMap<Pat, Pat>,
    pat_derefs: &'a ArenaMap<Pat, u32>,
    expr_types: &'a ArenaMap<Expr, Ty>,
    field_derefs: &'a ArenaMap<Expr, u32>,
    consts: &'a ArenaMap<Expr, crate::PatternConst>,
    /// The answers of [`Self::uninhabited`].
    uninhabited: std::cell::RefCell<FxHashMap<Ty, bool>>,
    diagnostics: Vec<Diagnostic>,
}

/// The integers of a type as `u128`s that sort as they do. `isize` and
/// `usize` are as wide as a pointer, which may be wider than flux's
/// targets, so as rustc does, matching them exhaustively takes ranges
/// open at the end (`0..`): their values have an infinity beyond the
/// maximum, and below the minimum for `isize`.
///
/// A `char` is its `u32` value, up to `char::MAX`; the surrogates
/// (`0xD800..=0xDFFF`) are no `char`'s, so no pattern need cover them.
#[derive(Clone, Copy)]
struct IntDomain {
    int: IntTy,
    char: bool,
}

/// The surrogates, which are not `char`s: `0xD800..=0xDFFF`.
const SURROGATES: (u128, u128) = (0xD800, 0xDFFF);

/// Numeric order, contiguous between the infinities. Both zero encodings
/// map to the same position and NaNs have no position.
fn float_rank(float: FloatTy, bits: u64) -> Option<u128> {
    let sign = 1 << (float.bits() - 1);
    let magnitude = u128::from(bits & !sign);
    let infinity = float_infinity(float);
    (magnitude <= infinity).then(|| {
        if bits & sign == 0 {
            infinity + magnitude
        } else {
            infinity - magnitude
        }
    })
}

fn float_infinity(float: FloatTy) -> u128 {
    match float {
        FloatTy::F32 => u128::from(f32::INFINITY.to_bits()),
        FloatTy::F64 => u128::from(f64::INFINITY.to_bits()),
    }
}

impl IntDomain {
    /// The domain of an integer type or `char`.
    fn of(ty: Ty) -> Option<IntDomain> {
        Some(IntDomain {
            int: ty.scalar_int()?,
            char: ty == Ty::CHAR,
        })
    }

    fn min(self) -> u128 {
        0
    }

    fn max(self) -> u128 {
        if self.char {
            return char::MAX as u128;
        }
        match self.int {
            IntTy::Usize => 1 << 64,
            IntTy::Isize => (1 << 64) + 1,
            int if int.bits() == 128 => u128::MAX,
            int => (1u128 << int.bits()) - 1,
        }
    }

    fn encode(self, value: i128) -> u128 {
        match self.int {
            IntTy::Usize => value as u128,
            IntTy::Isize => (value + (1 << 63) + 1) as u128,
            IntTy::I128 => (value as u128) ^ (1 << 127),
            IntTy::U128 => value as u128,
            int if int.is_signed() => (value + (1i128 << (int.bits() - 1))) as u128,
            _ => value as u128,
        }
    }

    /// The value `encoded` stands for, `None` for an infinity.
    fn decode(self, encoded: u128) -> Option<i128> {
        match self.int {
            IntTy::Usize if encoded == 1 << 64 => None,
            IntTy::Usize => Some(encoded as i128),
            IntTy::Isize if encoded == 0 || encoded == (1 << 64) + 1 => None,
            IntTy::Isize => Some(encoded as i128 - (1 << 63) - 1),
            IntTy::I128 => Some((encoded ^ (1 << 127)) as i128),
            IntTy::U128 => Some(encoded as i128),
            int if int.is_signed() => Some(encoded as i128 - (1i128 << (int.bits() - 1))),
            _ => Some(encoded as i128),
        }
    }

    /// The lowest and highest values of the type, encoded: no infinity.
    fn finite(self) -> (u128, u128) {
        match self.int {
            IntTy::Usize => (0, (1 << 64) - 1),
            IntTy::Isize => (1, 1 << 64),
            _ => (self.min(), self.max()),
        }
    }
}

impl Cx<'_> {
    fn error(&mut self, range: TextRange, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic::new(range, message));
    }

    /// Whether matching `expr` finds a value of its type there, as rustc's
    /// `is_known_valid_scrutinee`: it is a value, or a place not reached
    /// through a pointer or a union.
    fn known_valid(&self, expr: ExprId) -> bool {
        let ty = |expr| self.expr_types.get(expr).copied().unwrap_or(Ty::ERROR);
        let derefs = self.field_derefs.get(expr).copied().unwrap_or(0);
        match self.body.exprs[expr] {
            Expr::Unary {
                op: UnaryOp::Deref, ..
            } => false,
            Expr::Field { expr: base, .. } => {
                derefs == 0 && !self.is_union(ty(base)) && self.known_valid(base)
            }
            Expr::Index { base, .. } => {
                derefs == 0
                    && matches!(ty(base).kind(), TyKind::Array(..))
                    && self.known_valid(base)
            }
            _ => true,
        }
    }

    fn is_union(&self, ty: Ty) -> bool {
        matches!(ty.kind(), TyKind::Adt(adt, _) if self.items.structs[adt.strukt].is_union)
    }

    /// The witnesses that `pat`, whose type is known, is refutable for a
    /// value that is `valid` (see [`Place`]).
    fn refutable(&self, pat: PatId, valid: bool) -> Option<Vec<String>> {
        // Wildcards and bindings without subpatterns cover every value,
        // including when match ergonomics implicitly dereferences the type.
        if matches!(
            self.body.pats[pat],
            Pat::Missing | Pat::Wild | Pat::Bind { sub: None, .. }
        ) {
            return None;
        }
        let ty = self.pat_type(pat);
        if has_error(ty) {
            return None;
        }
        let row = vec![self.lower(pat)];
        let witnesses = self.witnesses(vec![row], &[Place { ty, valid }], true);
        (!witnesses.is_empty()).then(|| witnesses.iter().map(|w| self.show(&w[0])).collect())
    }

    /// The type of the value `pat` matches, before the references it
    /// sees through.
    fn pat_type(&self, pat: PatId) -> Ty {
        let mut ty = self.pat_types.get(pat).copied().unwrap_or(Ty::ERROR);
        // The references seen through are shared or not; either suits
        // the analysis, which does not look at mutability.
        for _ in 0..self.pat_derefs.get(pat).copied().unwrap_or(0) {
            ty = Ty::new(TyKind::Ref(Mutability::Not, ty));
        }
        ty
    }

    /// The value of `expr`, a literal or constant in a pattern, of an
    /// integer type.
    fn literal(&self, expr: ExprId) -> Option<i128> {
        if let Some(crate::PatternConst::Scalar(value)) = self.consts.get(expr) {
            return Some(*value);
        }
        match &self.body.exprs[expr] {
            // A `u128` above `i128::MAX` reads as negative, which keeps
            // its bits for `IntDomain::encode`; out of range literals
            // were reported.
            Expr::Literal(Literal::Int { value, .. }) => Some(*value as i128),
            Expr::Literal(Literal::Char(c)) => Some(u32::from(*c) as i128),
            Expr::Unary {
                op: UnaryOp::Neg,
                operand,
            } => match &self.body.exprs[*operand] {
                Expr::Literal(Literal::Int { value, .. }) => Some((*value as i128).wrapping_neg()),
                _ => None,
            },
            _ => None,
        }
    }

    fn float_literal(&self, expr: ExprId, float: FloatTy) -> Option<u64> {
        if let Some(crate::PatternConst::Float(bits)) = self.consts.get(expr) {
            return Some(*bits);
        }
        match &self.body.exprs[expr] {
            Expr::Literal(Literal::Float { text, .. }) => match float {
                FloatTy::F32 => Some(u64::from(text.as_str().parse::<f32>().ok()?.to_bits())),
                FloatTy::F64 => Some(text.as_str().parse::<f64>().ok()?.to_bits()),
            },
            Expr::Unary {
                op: UnaryOp::Neg,
                operand,
            } => Some(self.float_literal(*operand, float)? ^ (1u64 << (float.bits() - 1))),
            _ => None,
        }
    }

    fn range_endpoint(&self, expr: ExprId, ty: Ty) -> Option<u128> {
        if let Some(float) = ty.as_float() {
            return float_rank(float, self.float_literal(expr, float)?);
        }
        Some(IntDomain::of(ty)?.encode(self.literal(expr)?))
    }

    fn lower(&self, pat: PatId) -> DPat {
        let ty = self.pat_types.get(pat).copied().unwrap_or(Ty::ERROR);
        let pattern = self
            .resolved_patterns
            .get(pat)
            .unwrap_or(&self.body.pats[pat]);
        let inner = match pattern {
            Pat::ProjectedVariant { .. } => unreachable!("pattern checked before exhaustiveness"),
            Pat::Missing | Pat::Wild | Pat::Bind { sub: None, .. } => DPat::Wild,
            Pat::Bind { sub: Some(sub), .. } => self.lower(*sub),
            Pat::Tuple { pats, rest } => {
                let count = match ty.kind() {
                    TyKind::Tuple(elements) => elements.len(),
                    _ => pats.len(),
                };
                DPat::Ctor(
                    Ctor::Single,
                    self.lower_fields(&self.body.lists[*pats], *rest, count),
                )
            }
            Pat::TupleStruct {
                strukt,
                variant,
                pats,
                rest,
            } => {
                let count = self.items.structs[*strukt].variant(*variant).fields.len();
                let ctor = self.adt_ctor(*strukt, *variant);
                DPat::Ctor(
                    ctor,
                    self.lower_fields(&self.body.lists[*pats], *rest, count),
                )
            }
            Pat::Record {
                strukt,
                variant,
                fields,
                ..
            } => {
                let def = self.items.structs[*strukt].variant(*variant);
                let mut lowered = vec![DPat::Wild; def.fields.len()];
                for &(name, field) in self.body.lists[*fields].iter() {
                    if let Some((i, _)) = def.field(name) {
                        lowered[i] = self.lower(field);
                    }
                }
                DPat::Ctor(self.adt_ctor(*strukt, *variant), lowered)
            }
            Pat::Unit(strukt, variant) => DPat::Ctor(self.adt_ctor(*strukt, *variant), Vec::new()),
            Pat::Expr(expr) if self.consts.get(*expr).is_some() => {
                self.constant(self.consts.get(*expr).unwrap(), ty)
            }
            Pat::Expr(expr) => match (&self.body.exprs[*expr], ty.kind()) {
                (Expr::Literal(Literal::Bool(b)), _) => DPat::Ctor(Ctor::Bool(*b), Vec::new()),
                // A string: a reference to one `str` of infinitely many,
                // so it covers nothing for exhaustiveness.
                (Expr::Literal(Literal::Str(_)), _) => {
                    DPat::Ctor(Ctor::Single, vec![DPat::Or(Vec::new())])
                }
                (Expr::Literal(Literal::ByteStr(bytes)), TyKind::Ref(..)) => {
                    let fields = bytes
                        .iter()
                        .map(|&b| DPat::Ctor(Ctor::Range(u128::from(b), u128::from(b)), Vec::new()))
                        .collect();
                    let ctor = Ctor::Slice(SliceKind::Fixed(bytes.len() as u32));
                    DPat::Ctor(Ctor::Single, vec![DPat::Ctor(ctor, fields)])
                }
                (Expr::Missing, _) | (_, TyKind::Error) => DPat::Wild,
                (_, TyKind::Bool) => match self.literal(*expr) {
                    Some(value) => DPat::Ctor(Ctor::Bool(value != 0), Vec::new()),
                    None => DPat::Or(Vec::new()),
                },
                (_, TyKind::Float(_)) => match self.range_endpoint(*expr, ty) {
                    Some(rank) => DPat::Ctor(Ctor::Range(rank, rank), Vec::new()),
                    None => DPat::Or(Vec::new()),
                },
                (_, TyKind::Int(_) | TyKind::Char) => match self.literal(*expr) {
                    Some(value) => {
                        let at = IntDomain::of(ty).expect("a scalar").encode(value);
                        DPat::Ctor(Ctor::Range(at, at), Vec::new())
                    }
                    None => DPat::Or(Vec::new()),
                },
                _ => DPat::Or(Vec::new()),
            },
            Pat::Range {
                start,
                end,
                inclusive,
            } => {
                let max = if let Some(float) = ty.as_float() {
                    2 * float_infinity(float)
                } else if let Some(domain) = IntDomain::of(ty) {
                    domain.max()
                } else {
                    return DPat::Wild;
                };
                let lo = match start {
                    Some(expr) => self.range_endpoint(*expr, ty),
                    None => Some(0),
                };
                let hi = match end {
                    Some(expr) => self
                        .range_endpoint(*expr, ty)
                        .and_then(|rank| rank.checked_sub(u128::from(!inclusive))),
                    None => Some(max),
                };
                match (lo, hi) {
                    (Some(lo), Some(hi)) if lo <= hi => DPat::Ctor(Ctor::Range(lo, hi), Vec::new()),
                    _ => DPat::Or(Vec::new()),
                }
            }
            Pat::Or(alternatives) => DPat::or(
                self.body.lists[*alternatives]
                    .iter()
                    .map(|&a| self.lower(a)),
            ),
            Pat::Ref { pat: inner, .. } => DPat::Ctor(Ctor::Single, vec![self.lower(*inner)]),
            Pat::Slice {
                prefix,
                slice,
                suffix,
            } => {
                let mut fields: Vec<DPat> = self.body.lists[*prefix]
                    .iter()
                    .map(|&p| self.lower(p))
                    .collect();
                let (p, s) = (prefix.len(), suffix.len());
                fields.extend(self.body.lists[*suffix].iter().map(|&q| self.lower(q)));
                let len = match ty.kind() {
                    // A length that does not fit was reported.
                    TyKind::Array(_, len) => match len.as_usize() {
                        Some(n) if n as usize >= p + s => Some(n as usize),
                        _ => return DPat::Wild,
                    },
                    TyKind::Slice(_) => None,
                    _ => return DPat::Wild,
                };
                let kind = match slice {
                    Some(_) if len != Some(p + s) => SliceKind::VarLen(p as u32, s as u32),
                    _ => SliceKind::Fixed((p + s) as u32),
                };
                DPat::Ctor(Ctor::Slice(kind), fields)
            }
        };
        let derefs = self.pat_derefs.get(pat).copied().unwrap_or(0);
        (0..derefs).fold(inner, |p, _| DPat::Ctor(Ctor::Single, vec![p]))
    }

    fn constant(&self, value: &crate::PatternConst, ty: Ty) -> DPat {
        match value {
            crate::PatternConst::Str => DPat::Ctor(Ctor::Single, vec![DPat::Or(Vec::new())]),
            crate::PatternConst::Slice(values) => {
                let element = crate::slice_pattern_element(ty).expect("a shared slice");
                DPat::Ctor(
                    Ctor::Single,
                    vec![DPat::Ctor(
                        Ctor::Slice(SliceKind::Fixed(values.len() as u32)),
                        values
                            .iter()
                            .map(|value| self.constant(value, element))
                            .collect(),
                    )],
                )
            }
            crate::PatternConst::Float(bits) => {
                match ty.as_float().and_then(|float| float_rank(float, *bits)) {
                    Some(rank) => DPat::Ctor(Ctor::Range(rank, rank), Vec::new()),
                    None => DPat::Or(Vec::new()),
                }
            }
            crate::PatternConst::Scalar(value) => match ty.kind() {
                TyKind::Bool => DPat::Ctor(Ctor::Bool(*value != 0), Vec::new()),
                TyKind::Int(_) | TyKind::Char => {
                    let at = IntDomain::of(ty).expect("a scalar").encode(*value);
                    DPat::Ctor(Ctor::Range(at, at), Vec::new())
                }
                TyKind::RawPtr(_, pointee) if !self.sigs.is_unsized(pointee) => {
                    let at = IntDomain::of(Ty::int(IntTy::U64))
                        .expect("pointer address domain")
                        .encode(*value);
                    DPat::Ctor(Ctor::Range(at, at), Vec::new())
                }
                _ => DPat::Or(Vec::new()),
            },
            crate::PatternConst::Variant {
                index,
                fields: values,
            } => {
                let ctor = Ctor::Variant(*index);
                let fields = self.ctor_fields(ty, ctor);
                assert_eq!(values.len(), fields.len());
                DPat::Ctor(
                    ctor,
                    values
                        .iter()
                        .zip(fields)
                        .map(|(v, t)| self.constant(v, t))
                        .collect(),
                )
            }
            crate::PatternConst::Aggregate(values) => {
                let ctor = match ty.kind() {
                    TyKind::Array(..) => Ctor::Slice(SliceKind::Fixed(values.len() as u32)),
                    _ => Ctor::Single,
                };
                let fields = self.ctor_fields(ty, ctor);
                assert_eq!(values.len(), fields.len());
                DPat::Ctor(
                    ctor,
                    values
                        .iter()
                        .zip(fields)
                        .map(|(v, t)| self.constant(v, t))
                        .collect(),
                )
            }
        }
    }

    fn adt_ctor(&self, strukt: flux_hir::StructId, variant: u32) -> Ctor {
        if self.items.structs[strukt].is_enum() {
            Ctor::Variant(variant)
        } else {
            Ctor::Single
        }
    }

    /// The fields of a tuple or tuple struct pattern, `count` of them,
    /// with those `..` stands for wildcards.
    fn lower_fields(&self, pats: &[PatId], rest: Option<u32>, count: usize) -> Vec<DPat> {
        let mut out = vec![DPat::Wild; count];
        for (i, &pat) in pats.iter().enumerate() {
            let index = match rest {
                Some(rest) if i >= rest as usize => count - (pats.len() - i),
                _ => i,
            };
            if let Some(slot) = out.get_mut(index) {
                *slot = self.lower(pat);
            }
        }
        out
    }

    /// Whether no value has type `ty`: `!`, an enum without variants, or
    /// one whose every variant has an uninhabited field, a struct, tuple or
    /// array with one. What this module cannot see may have values.
    fn uninhabited(&self, ty: Ty) -> bool {
        let mut hit_limit = false;
        self.uninhabited_in(ty, 0, &mut hit_limit)
    }

    fn uninhabited_in(&self, ty: Ty, depth: u32, hit_limit: &mut bool) -> bool {
        if let Some(&known) = self.uninhabited.borrow().get(&ty) {
            return known;
        }
        if depth > 16 {
            *hit_limit = true;
            return false;
        }
        let mut child_limit = false;
        let uninhabited = match ty.kind() {
            TyKind::Never => true,
            TyKind::Tuple(elements) => elements
                .iter()
                .any(|&e| self.uninhabited_in(e, depth + 1, &mut child_limit)),
            TyKind::Array(elem, len) => {
                len.as_usize().is_some_and(|len| len > 0)
                    && self.uninhabited_in(elem, depth + 1, &mut child_limit)
            }
            TyKind::Adt(adt, _) => {
                let data = &self.items.structs[adt.strukt];
                if data.is_union
                    || self
                        .items
                        .externally_non_exhaustive(adt.strukt, self.module)
                {
                    false
                } else {
                    // An enum without variants has none that could be a value.
                    let variants = data.variants.as_ref().map_or(1, |v| v.len()) as u32;
                    (0..variants).all(|v| {
                        self.variant_uninhabited(ty, adt.strukt, v, depth, &mut child_limit)
                    })
                }
            }
            _ => false,
        };
        if child_limit {
            *hit_limit = true;
        } else {
            self.uninhabited.borrow_mut().insert(ty, uninhabited);
        }
        uninhabited
    }

    fn variant_uninhabited(
        &self,
        ty: Ty,
        strukt: flux_hir::StructId,
        variant: u32,
        depth: u32,
        hit_limit: &mut bool,
    ) -> bool {
        if self
            .items
            .externally_non_exhaustive_variant(strukt, variant, self.module)
        {
            return false;
        }
        let fields = flux_solve::variant_fields(self.sigs, ty, variant).unwrap_or(&[]);
        fields.iter().enumerate().any(|(i, &field)| {
            self.visible_field(strukt, variant, i)
                && self.uninhabited_in(field, depth + 1, hit_limit)
        })
    }

    fn visible_field(&self, strukt: flux_hir::StructId, variant: u32, index: usize) -> bool {
        let data = &self.items.structs[strukt];
        data.is_enum()
            || (data.variant(variant).fields.get(index))
                .is_none_or(|field| self.items.is_visible(field.vis, self.module))
    }

    /// The types of the fields of `ctor` for a value of `ty`.
    fn ctor_fields(&self, ty: Ty, ctor: Ctor) -> Vec<Ty> {
        match (ctor, ty.kind()) {
            (Ctor::Single, TyKind::Ref(_, pointee)) => vec![pointee],
            (Ctor::Slice(kind), TyKind::Slice(elem) | TyKind::Array(elem, _)) => {
                vec![elem; kind.arity() as usize]
            }
            (Ctor::Slice(_), _) => Vec::new(),
            (Ctor::Single, _) => {
                flux_solve::fields(self.sigs, ty).map_or(Vec::new(), |f| f.to_vec())
            }
            (Ctor::Variant(v), _) => {
                flux_solve::variant_fields(self.sigs, ty, v).map_or(Vec::new(), |f| f.to_vec())
            }
            (Ctor::Bool(_) | Ctor::FloatRemainder | Ctor::Range(..), _) => Vec::new(),
        }
    }

    /// The fields of `ctor` for a value in `place`.
    fn places(&self, place: Place, ctor: Ctor) -> Vec<Place> {
        let valid =
            place.valid && !matches!(place.ty.kind(), TyKind::Ref(..)) && !self.is_union(place.ty);
        let strukt = match place.ty.kind() {
            TyKind::Adt(adt, _) => Some(adt.strukt),
            _ => None,
        };
        self.ctor_fields(place.ty, ctor)
            .into_iter()
            .enumerate()
            .map(|(i, ty)| Place {
                ty,
                valid: valid && strukt.is_none_or(|s| self.visible_field(s, 0, i)),
            })
            .collect()
    }

    /// The constructors of `ty` the patterns of a column, `heads`, use,
    /// split so that each is wholly inside or outside each pattern's,
    /// and those missing. `None` for types whose values have no
    /// constructors to match (type parameters, pointers): only wildcards
    /// cover them.
    fn split(
        &self,
        Place { ty, valid }: Place,
        heads: &[&DPat],
        at_scrutinee: bool,
    ) -> (Vec<Ctor>, Vec<Ctor>) {
        let used = |ctor: Ctor| {
            heads
                .iter()
                .any(|h| matches!(h, DPat::Ctor(c, _) if *c == ctor))
        };
        match ty.kind() {
            TyKind::Bool => [false, true]
                .into_iter()
                .map(Ctor::Bool)
                .partition(|&c| used(c)),
            TyKind::Float(_) => {
                let present = heads
                    .iter()
                    .filter_map(|head| match head {
                        DPat::Ctor(ctor @ Ctor::Range(..), _) => Some(*ctor),
                        _ => None,
                    })
                    .collect();
                // Only a wildcard covers NaNs, even when ranges cover every
                // numerical value. All missing floats have the same witness.
                (present, vec![Ctor::FloatRemainder])
            }
            TyKind::Int(_) | TyKind::Char => {
                self.split_ints(IntDomain::of(ty).expect("a scalar"), heads)
            }
            TyKind::RawPtr(_, pointee) if !self.sigs.is_unsized(pointee) => self.split_ints(
                IntDomain::of(Ty::int(IntTy::U64)).expect("pointer address domain"),
                heads,
            ),
            TyKind::Slice(_) => self.split_slices(heads),
            TyKind::Array(..) | TyKind::Tuple(_) | TyKind::Ref(..) | TyKind::Adt(..)
                if heads.is_empty() && valid && self.uninhabited(ty) =>
            {
                (Vec::new(), Vec::new())
            }
            TyKind::Array(_, len) => {
                let ctor = Ctor::Slice(array_kind(heads, len.as_usize()));
                if heads.is_empty() {
                    (Vec::new(), vec![ctor])
                } else {
                    (vec![ctor], Vec::new())
                }
            }
            TyKind::Tuple(_) | TyKind::Ref(..) => {
                if heads.is_empty() {
                    (Vec::new(), vec![Ctor::Single])
                } else {
                    (vec![Ctor::Single], Vec::new())
                }
            }
            // Only the scrutinee itself may lack a value wherever it is.
            TyKind::Never if valid || at_scrutinee => (Vec::new(), Vec::new()),
            TyKind::Adt(adt, _)
                if self.sigs.is_enum(adt.strukt)
                    && self.items.structs[adt.strukt].variant_count() == 0
                    && !valid
                    && !at_scrutinee =>
            {
                (Vec::new(), vec![Ctor::Range(1, 0)])
            }
            TyKind::Adt(adt, _) if self.sigs.is_enum(adt.strukt) => {
                let count = self.items.structs[adt.strukt].variant_count() as u32;
                let mut present = Vec::new();
                let mut missing = Vec::new();
                for v in 0..count {
                    let ctor = Ctor::Variant(v);
                    if used(ctor) {
                        present.push(ctor);
                        continue;
                    }
                    // A variant no value can have need not be matched.
                    if valid && self.variant_uninhabited(ty, adt.strukt, v, 0, &mut false) {
                        continue;
                    }
                    missing.push(ctor);
                }
                if self
                    .items
                    .externally_non_exhaustive(adt.strukt, self.module)
                {
                    // A future variant cannot be named by any existing pattern.
                    missing.push(Ctor::Range(1, 0));
                }
                (present, missing)
            }
            TyKind::Adt(..) => {
                if heads.is_empty() {
                    (Vec::new(), vec![Ctor::Single])
                } else {
                    (vec![Ctor::Single], Vec::new())
                }
            }
            // Only a wildcard matches these: a missing constructor that no
            // pattern can name.
            _ => (Vec::new(), vec![Ctor::Range(1, 0)]),
        }
    }

    /// The lengths of slices, split as rustc splits them: each length
    /// shorter than the longest a pattern names exactly (or than the
    /// patterns with `..` need), and every longer one together.
    fn split_slices(&self, heads: &[&DPat]) -> (Vec<Ctor>, Vec<Ctor>) {
        let kinds: Vec<SliceKind> = heads
            .iter()
            .filter_map(|h| match h {
                DPat::Ctor(Ctor::Slice(kind), _) => Some(*kind),
                _ => None,
            })
            .collect();
        let mut max_fixed: Option<u32> = None;
        let (mut max_prefix, mut max_suffix) = (0, 0);
        for &kind in &kinds {
            match kind {
                SliceKind::Fixed(n) => max_fixed = Some(max_fixed.map_or(n, |m| m.max(n))),
                SliceKind::VarLen(p, s) => {
                    max_prefix = max_prefix.max(p);
                    max_suffix = max_suffix.max(s);
                }
            }
        }
        let longest = max_fixed.map_or(0, |n| n + 1).max(max_prefix + max_suffix);
        let ctors = (0..longest)
            .map(SliceKind::Fixed)
            .chain([SliceKind::VarLen(longest - max_suffix, max_suffix)]);
        let mut present = Vec::new();
        let mut missing = Vec::new();
        for ctor in ctors {
            if kinds.iter().any(|&k| ctor.covered_by(k)) {
                present.push(Ctor::Slice(ctor));
            } else {
                missing.push(Ctor::Slice(ctor));
            }
        }
        (present, missing)
    }

    /// The integers split at the bounds the patterns use.
    fn split_ints(&self, domain: IntDomain, heads: &[&DPat]) -> (Vec<Ctor>, Vec<Ctor>) {
        let ranges: Vec<(u128, u128)> = heads
            .iter()
            .filter_map(|h| match h {
                DPat::Ctor(Ctor::Range(lo, hi), _) => Some((*lo, *hi)),
                _ => None,
            })
            .collect();
        let (min, max) = (domain.min(), domain.max());
        let mut cuts = vec![min];
        if domain.char {
            cuts.extend([SURROGATES.0, SURROGATES.1 + 1]);
        }
        for &(lo, hi) in &ranges {
            cuts.push(lo);
            if hi < max {
                cuts.push(hi + 1);
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        let mut present = Vec::new();
        let mut missing = Vec::new();
        for (i, &lo) in cuts.iter().enumerate() {
            let hi = cuts.get(i + 1).map_or(max, |&next| next - 1);
            if domain.char && lo == SURROGATES.0 {
                continue;
            }
            let ctor = Ctor::Range(lo, hi);
            if ranges.iter().any(|&(a, b)| a <= lo && hi <= b) {
                present.push(ctor);
            } else {
                missing.push(ctor);
            }
        }
        (present, missing)
    }

    /// The witnesses that `rows`, each a list of patterns for values in
    /// `places`, do not cover every value: none if they do.
    fn witnesses(
        &self,
        rows: Vec<Vec<DPat>>,
        places: &[Place],
        at_scrutinee: bool,
    ) -> Vec<Vec<WPat>> {
        const MAX_WITNESSES: usize = 64;
        self.witnesses_capped(rows, places, at_scrutinee, MAX_WITNESSES)
    }

    fn witnesses_capped(
        &self,
        rows: Vec<Vec<DPat>>,
        places: &[Place],
        at_scrutinee: bool,
        limit: usize,
    ) -> Vec<Vec<WPat>> {
        if limit == 0 {
            return Vec::new();
        }
        let Some((&place, rest)) = places.split_first() else {
            return if rows.is_empty() {
                vec![Vec::new()]
            } else {
                Vec::new()
            };
        };
        // One all-wildcard row already covers every combination of columns.
        if rows
            .iter()
            .any(|row| row.iter().all(|p| matches!(p, DPat::Wild)))
        {
            return Vec::new();
        }
        // An or-pattern at the head is a row per alternative.
        let mut expanded = Vec::with_capacity(rows.len());
        let mut stack: Vec<Vec<DPat>> = rows.into_iter().rev().collect();
        while let Some(row) = stack.pop() {
            match &row[0] {
                DPat::Or(alternatives) => {
                    for alt in alternatives.iter().rev() {
                        let mut new = row.clone();
                        new[0] = alt.clone();
                        stack.push(new);
                    }
                }
                _ => expanded.push(row),
            }
        }
        let rows = expanded;
        let heads: Vec<&DPat> = rows
            .iter()
            .map(|r| &r[0])
            .filter(|p| !matches!(p, DPat::Wild))
            .collect();
        let ty = place.ty;
        let (present, missing) = self.split(place, &heads, at_scrutinee);
        let mut out = Vec::new();
        if missing.is_empty() {
            for ctor in present {
                let remaining = limit.saturating_sub(out.len());
                if remaining == 0 {
                    break;
                }
                let mut places = self.places(place, ctor);
                let arity = places.len();
                let specialized: Vec<Vec<DPat>> = rows
                    .iter()
                    .filter_map(|row| specialize(row, ctor, arity))
                    .collect();
                places.extend_from_slice(rest);
                for mut w in self.witnesses_capped(specialized, &places, false, remaining) {
                    let rest = w.split_off(arity);
                    let mut applied = vec![WPat::Ctor(ty, ctor, w)];
                    applied.extend(rest);
                    out.push(applied);
                    if out.len() >= limit {
                        break;
                    }
                }
            }
            return out;
        }
        // Only what no pattern's constructor covers can be a witness:
        // the rows that match it are those with a wildcard.
        let defaults: Vec<Vec<DPat>> = rows
            .iter()
            .filter(|row| matches!(row[0], DPat::Wild))
            .map(|row| row[1..].to_vec())
            .collect();
        let is_int = matches!(ty.kind(), TyKind::Int(_));
        let individually = (at_scrutinee && !is_int) || !present.is_empty();
        let sub_limit = if individually && !missing.is_empty() {
            limit.div_ceil(missing.len())
        } else {
            limit
        };
        for w in self.witnesses_capped(defaults, rest, false, sub_limit) {
            if individually {
                for &ctor in &missing {
                    let fields = self.ctor_fields(ty, ctor).len();
                    let mut applied = vec![WPat::Ctor(ty, ctor, vec![WPat::Wild; fields])];
                    applied.extend(w.iter().cloned());
                    out.push(applied);
                    if out.len() >= limit {
                        return out;
                    }
                }
            } else {
                let mut applied = vec![WPat::Wild];
                applied.extend(w);
                out.push(applied);
                if out.len() >= limit {
                    return out;
                }
            }
        }
        out
    }

    /// A witness as rustc writes it.
    fn show(&self, w: &WPat) -> String {
        let WPat::Ctor(ty, ctor, fields) = w else {
            return "_".to_owned();
        };
        let show_all =
            |fields: &[WPat]| -> Vec<String> { fields.iter().map(|f| self.show(f)).collect() };
        match (*ctor, ty.kind()) {
            (Ctor::Bool(b), _) => b.to_string(),
            (Ctor::Range(lo, hi), TyKind::Int(_)) if lo <= hi => {
                show_range(IntDomain::of(*ty).expect("an integer"), lo, hi)
            }
            (Ctor::Range(lo, hi), TyKind::Char) if lo <= hi => {
                let show = |c: u128| format!("{:?}", char::from_u32(c as u32).unwrap_or('\0'));
                if lo == hi {
                    show(lo)
                } else {
                    format!("{}..={}", show(lo), show(hi))
                }
            }
            (Ctor::Range(..), _) => "_".to_owned(),
            (Ctor::Single, TyKind::Ref(Mutability::Mut, _)) => {
                format!("&mut {}", self.show(&fields[0]))
            }
            (Ctor::Single, TyKind::Ref(..)) => format!("&{}", self.show(&fields[0])),
            (Ctor::Slice(SliceKind::Fixed(_)), _) => {
                format!("[{}]", show_all(fields).join(", "))
            }
            (Ctor::Slice(SliceKind::VarLen(p, _)), _) => {
                let (mut prefix, mut suffix) = fields.split_at(p as usize);
                // `..` stands for wildcards next to it too, if the length is known.
                if let TyKind::Array(..) = ty.kind() {
                    while let [rest @ .., WPat::Wild] = prefix {
                        prefix = rest;
                    }
                    while let [WPat::Wild, rest @ ..] = suffix {
                        suffix = rest;
                    }
                }
                let mut shown = show_all(prefix);
                shown.push("..".to_owned());
                shown.extend(show_all(suffix));
                format!("[{}]", shown.join(", "))
            }
            (Ctor::Single, TyKind::Tuple(_)) => {
                let shown = show_all(fields);
                if shown.len() == 1 {
                    format!("({},)", shown[0])
                } else {
                    format!("({})", shown.join(", "))
                }
            }
            (Ctor::Single | Ctor::Variant(_), TyKind::Adt(adt, _)) => {
                let variant = match *ctor {
                    Ctor::Variant(v) => v,
                    _ => 0,
                };
                let data = self.items.structs[adt.strukt].variant(variant);
                let name = self.variant_name(adt.strukt, variant);
                match data.kind {
                    StructKind::Unit => name,
                    StructKind::Tuple => format!("{name}({})", show_all(fields).join(", ")),
                    StructKind::Record => {
                        let shown: Vec<String> = data
                            .fields
                            .iter()
                            .zip(fields)
                            .filter(|(_, w)| !matches!(w, WPat::Wild))
                            .map(|(f, w)| format!("{}: {}", f.name, self.show(w)))
                            .collect();
                        if shown.is_empty() {
                            format!("{name} {{ .. }}")
                        } else if shown.len() == data.fields.len() {
                            format!("{name} {{ {} }}", shown.join(", "))
                        } else {
                            format!("{name} {{ {}, .. }}", shown.join(", "))
                        }
                    }
                }
            }
            _ => "_".to_owned(),
        }
    }

    /// A struct's name, or a variant's path as rustc writes it: alone if
    /// the prelude has it (`None`), else after its enum's (`E::A`).
    fn variant_name(&self, strukt: flux_hir::StructId, variant: u32) -> String {
        let data = self.items.structs[strukt].variant(variant);
        let Some(_) = data.enum_name else {
            return data.name.to_string();
        };
        let in_prelude = self.items.def_map.prelude.is_some_and(|prelude| {
            let scope = &self.items.def_map.scopes[prelude.index()];
            [&scope.types, &scope.values].iter().any(|ns| {
                ns.get(&data.name)
                    .is_some_and(|b| b.def == flux_hir::def_map::Def::Variant(strukt, variant))
            })
        });
        if in_prelude {
            data.name.to_string()
        } else {
            data.path()
        }
    }
}

/// The elements of an array of `len` that the patterns `heads` look at.
fn array_kind(heads: &[&DPat], len: Option<u64>) -> SliceKind {
    let mut kind = SliceKind::VarLen(0, 0);
    for head in heads {
        match (head, kind) {
            (DPat::Ctor(Ctor::Slice(SliceKind::Fixed(n)), _), _) => return SliceKind::Fixed(*n),
            (DPat::Ctor(Ctor::Slice(SliceKind::VarLen(p, s)), _), SliceKind::VarLen(q, t)) => {
                kind = SliceKind::VarLen(*p.max(&q), *s.max(&t));
            }
            _ => {}
        }
    }
    match len {
        Some(len) if u64::from(kind.arity()) >= len => SliceKind::Fixed(len as u32),
        _ => kind,
    }
}

/// `row` specialized by `ctor` of `arity` fields: its first pattern's
/// fields and the rest, if it matches `ctor`.
fn specialize(row: &[DPat], ctor: Ctor, arity: usize) -> Option<Vec<DPat>> {
    let mut out = match &row[0] {
        DPat::Wild => vec![DPat::Wild; arity],
        DPat::Ctor(Ctor::Slice(head), fields) => {
            let Ctor::Slice(ctor) = ctor else {
                return None;
            };
            if !ctor.covered_by(*head) {
                return None;
            }
            // The head's prefix and suffix, with wildcards between them for
            // the elements it does not name.
            let p = match *head {
                SliceKind::Fixed(n) => n,
                SliceKind::VarLen(p, _) => p,
            } as usize;
            let mut out = fields[..p].to_vec();
            out.extend((0..arity - fields.len()).map(|_| DPat::Wild));
            out.extend_from_slice(&fields[p..]);
            out
        }
        DPat::Ctor(head, fields) => {
            let matches = match (*head, ctor) {
                (Ctor::Range(a, b), Ctor::Range(lo, hi)) => a <= lo && hi <= b,
                (head, ctor) => head == ctor,
            };
            if !matches {
                return None;
            }
            fields.clone()
        }
        DPat::Or(_) => unreachable!("or-patterns are expanded first"),
    };
    out.extend_from_slice(&row[1..]);
    Some(out)
}

/// An inclusive range of encoded integers as rustc writes it:
/// `5_u8`, `i32::MIN..=-1_i32`, `1_i128..`, `usize::MAX..`.
fn show_range(domain: IntDomain, lo: u128, hi: u128) -> String {
    let int = domain.int;
    let name = int.name();
    let (min, max) = domain.finite();
    let pointer_sized = matches!(int, IntTy::Isize | IntTy::Usize);
    let below = |encoded: u128| int == IntTy::Isize && encoded == 0;
    let beyond = |encoded: u128| pointer_sized && encoded == domain.max();
    let value = |encoded: u128| -> String {
        if encoded == max {
            format!("{name}::MAX")
        } else if encoded == min && int.is_signed() {
            format!("{name}::MIN")
        } else {
            let v = domain.decode(encoded).unwrap_or(0);
            if int == IntTy::U128 {
                format!("{}_{name}", v as u128)
            } else {
                format!("{v}_{name}")
            }
        }
    };
    if lo == hi {
        return if beyond(lo) {
            format!("{name}::MAX..")
        } else if below(lo) {
            format!("..{name}::MIN")
        } else {
            value(lo)
        };
    }
    // The 128-bit types' maximum, and the infinity of pointer-sized
    // ones, end ranges that are open.
    let open = beyond(hi) || (int.bits() == 128 && hi == max);
    match (below(lo), open) {
        (true, true) => "_".to_owned(),
        (true, false) => format!("..={}", value(hi)),
        (false, true) => format!("{}..", value(lo)),
        (false, false) => format!("{}..={}", value(lo), value(hi)),
    }
}
