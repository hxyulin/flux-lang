//! Writes the result of a comparison as one expression.
//!
//! Once everything a comparison reads is in locals, the branches of
//! `a.0 < b.0 || a.0 == b.0 && a.1 < b.1` only choose between `bool`s that
//! are free to compute. A `then_with` or a derived `partial_cmp` hides the
//! same choice behind an `Ordering` in an `Option` that the caller matches.
//! This follows every path through such a body, with the values its
//! temporaries have there, and joins the results with `&`, `|` and `!`.

use rustc_hash::FxHashMap;

use flux_hir::ItemTree;
use flux_syntax::TextRange;
use flux_ty::{FloatTy, IntTy, Signatures, Ty, TyKind};

use crate::{
    AggregateKind, BasicBlock, BinOp, Body, Constant, Discriminants, Local, LocalDecl, LocalKind,
    Operand, Place, ProjectionElem, Rvalue, Statement, StatementKind, TerminatorKind, UnOp,
    simplify,
};

/// The most blocks to pass on all paths together.
const MAX_STEPS: usize = 160;
/// The most operations of the result. Beyond this, leaving early is better.
const MAX_OPERATIONS: usize = 24;

/// Replaces `body`, which has no loops, writes only its own locals and
/// returns a `bool`, by one block that computes it. Does nothing, and
/// returns false, if the body has no branch, or does something after one that
/// can't be done in advance.
pub(crate) fn decide(
    items: &ItemTree,
    sigs: &Signatures,
    discriminants: &Discriminants,
    body: &mut Body,
) -> bool {
    if body.blocks.len() < 2 || body.locals[Body::RETURN].ty != Ty::BOOL {
        return false;
    }
    let mut paths = Paths {
        items,
        sigs,
        discriminants,
        body,
        fixed: assigned_once(body),
        expressions: Vec::new(),
        ids: FxHashMap::default(),
        steps: 0,
    };
    let Some(Some(result)) = paths.follow(Body::entry(), State::default()) else {
        return false;
    };
    let expressions = paths.expressions;
    let mut needed = vec![false; expressions.len()];
    needed[result.0 as usize] = true;
    for (index, expression) in expressions.iter().enumerate().rev() {
        if needed[index] {
            for id in expression.parts() {
                needed[id.0 as usize] = true;
            }
        }
    }
    let operations = (expressions.iter().zip(&needed))
        .filter(|(expression, needed)| **needed && expression.parts().next().is_some())
        .count();
    if operations > MAX_OPERATIONS {
        return false;
    }
    let mut operands: Vec<Operand> = Vec::with_capacity(expressions.len());
    let mut statements = Vec::new();
    for (expression, needed) in expressions.into_iter().zip(needed) {
        let operand = |id: Id| operands[id.0 as usize].clone();
        let (rvalue, ty) = match expression {
            Expression::Local(local) => {
                operands.push(Operand::Copy(local.into()));
                continue;
            }
            Expression::Constant(constant) => {
                operands.push(Operand::Const(constant.into()));
                continue;
            }
            Expression::Binary(op, left, right, ty) => {
                (Rvalue::BinaryOp(op, operand(left), operand(right)), ty)
            }
            Expression::Not(id, ty) => (Rvalue::UnaryOp(UnOp::Not, operand(id)), ty),
            Expression::Cast(id, ty) => (Rvalue::Cast(operand(id), ty), ty),
        };
        if !needed {
            operands.push(Operand::Const(Constant::Unit));
            continue;
        }
        let local = body.locals.alloc(LocalDecl {
            ty,
            kind: LocalKind::Temp,
        });
        operands.push(Operand::Copy(local.into()));
        statements.push(assign(local, rvalue));
    }
    let result = operands.swap_remove(result.0 as usize);
    statements.push(assign(Body::RETURN, Rvalue::Use(result)));
    let entry = &mut body.blocks[Body::entry()];
    entry.statements.append(&mut statements);
    entry.terminator.kind = TerminatorKind::Return;
    crate::switches::compact_cfg(body);
    true
}

fn assign(local: Local, rvalue: Rvalue) -> Statement {
    Statement {
        kind: StatementKind::Assign(local.into(), rvalue),
        range: TextRange::default(),
    }
}

/// Which locals are assigned in one place only.
fn assigned_once(body: &Body) -> Vec<bool> {
    let mut counts = vec![0u8; body.locals.len()];
    for statement in body.blocks.values().flat_map(|data| &data.statements) {
        if let StatementKind::Assign(dest, _) = &statement.kind {
            let count = &mut counts[dest.local.index()];
            *count = count.saturating_add(1);
        }
    }
    counts.into_iter().map(|count| count == 1).collect()
}

/// An index into [`Paths::expressions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Id(u32);

/// A number, `bool` or `char` known before the body runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Scalar {
    Int(u128, IntTy),
    Float(u64, FloatTy),
    Bool(bool),
    Char(char),
}

impl Scalar {
    fn of(constant: Constant) -> Option<Scalar> {
        match constant {
            Constant::Int { bits, ty } => Some(Scalar::Int(bits, ty)),
            Constant::Float { bits, ty } => Some(Scalar::Float(bits, ty)),
            Constant::Bool(value) => Some(Scalar::Bool(value)),
            Constant::Char(value) => Some(Scalar::Char(value)),
            _ => None,
        }
    }

    /// The value a `switchInt` on it looks for.
    fn bits(self) -> Option<u128> {
        match self {
            Scalar::Int(bits, _) => Some(bits),
            Scalar::Bool(value) => Some(value.into()),
            Scalar::Char(value) => Some(u32::from(value).into()),
            Scalar::Float(..) => None,
        }
    }
}

impl From<Scalar> for Constant {
    fn from(scalar: Scalar) -> Constant {
        match scalar {
            Scalar::Int(bits, ty) => Constant::Int { bits, ty },
            Scalar::Float(bits, ty) => Constant::Float { bits, ty },
            Scalar::Bool(value) => Constant::Bool(value),
            Scalar::Char(value) => Constant::Char(value),
        }
    }
}

/// An operation that can't trap, on others before it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Expression {
    /// A local that has its only value from the entry block on.
    Local(Local),
    Constant(Scalar),
    Binary(BinOp, Id, Id, Ty),
    Not(Id, Ty),
    Cast(Id, Ty),
}

impl Expression {
    fn parts(&self) -> impl Iterator<Item = Id> {
        let (first, second) = match *self {
            Expression::Local(_) | Expression::Constant(_) => (None, None),
            Expression::Binary(_, left, right, _) => (Some(left), Some(right)),
            Expression::Not(id, _) | Expression::Cast(id, _) => (Some(id), None),
        };
        first.into_iter().chain(second)
    }
}

/// What a local holds on one path.
#[derive(Debug, Clone)]
enum Value {
    Scalar(Id),
    /// A tuple, struct or closure, from its fields.
    Fields(Vec<Option<Value>>),
    /// An enum of a known variant.
    Variant(flux_hir::StructId, u32, Vec<Option<Value>>),
}

/// What is known at one point of a path.
#[derive(Debug, Default, Clone)]
struct State {
    values: FxHashMap<Local, Value>,
    /// The tests that led here, and how they went.
    tests: Vec<(Id, bool)>,
}

struct Paths<'a> {
    items: &'a ItemTree,
    sigs: &'a Signatures,
    discriminants: &'a Discriminants,
    body: &'a Body,
    fixed: Vec<bool>,
    /// Each after those it is made of.
    expressions: Vec<Expression>,
    ids: FxHashMap<Expression, Id>,
    steps: usize,
}

impl Paths<'_> {
    /// What the body returns from the start of `block` on, or `Some(None)`
    /// if no execution gets there. `None` if that can't be said in advance.
    fn follow(&mut self, mut block: BasicBlock, mut state: State) -> Option<Option<Id>> {
        let body = self.body;
        loop {
            self.steps += 1;
            if self.steps > MAX_STEPS {
                return None;
            }
            let data = &body.blocks[block];
            for statement in &data.statements {
                let StatementKind::Assign(dest, rvalue) = &statement.kind else {
                    continue;
                };
                let value = if !dest.projection.is_empty() {
                    // What the rest of it holds is no longer followed.
                    None
                } else {
                    self.value(&state, rvalue, block == Body::entry(), dest.local)
                };
                match value {
                    Some(value) => state.values.insert(dest.local, value),
                    None => state.values.remove(&dest.local),
                };
            }
            match &data.terminator.kind {
                &TerminatorKind::Goto(next) => block = next,
                TerminatorKind::Unreachable => return Some(None),
                TerminatorKind::Return => {
                    let Some(Value::Scalar(id)) = state.values.get(&Body::RETURN) else {
                        return None;
                    };
                    return Some(Some(self.under(&state, *id)));
                }
                TerminatorKind::SwitchInt {
                    discr,
                    targets,
                    otherwise,
                    variants,
                } => {
                    let Value::Scalar(id) = self.operand(&state, discr)? else {
                        return None;
                    };
                    let id = self.under(&state, id);
                    let mut arms = Vec::with_capacity(targets.len());
                    for &(value, target) in targets {
                        let bits = match variants {
                            Some(strukt) => crate::discriminant_bits(
                                self.items,
                                self.discriminants,
                                *strukt,
                                value as u32,
                            )?,
                            None => value,
                        };
                        arms.push((bits, target));
                    }
                    if let Expression::Constant(scalar) = self.expressions[id.0 as usize] {
                        let bits = scalar.bits()?;
                        block = (arms.iter())
                            .find(|&&(value, _)| value == bits)
                            .map_or(*otherwise, |&(_, target)| target);
                        continue;
                    }
                    return self.branch(&state, id, &arms, *otherwise);
                }
                _ => return None,
            }
        }
    }

    /// What the body returns after a switch on `id`, which is not known.
    fn branch(
        &mut self,
        state: &State,
        id: Id,
        arms: &[(u128, BasicBlock)],
        otherwise: BasicBlock,
    ) -> Option<Option<Id>> {
        let Some((&(value, target), arms)) = arms.split_first() else {
            return self.follow(otherwise, state.clone());
        };
        let ty = self.ty(id);
        let (test, holds) = if ty == Ty::BOOL {
            (id, value != 0)
        } else {
            let scalar = match ty.kind() {
                TyKind::Int(int) => Scalar::Int(value, int),
                TyKind::Char => Scalar::Char(char::from_u32(value as u32)?),
                _ => return None,
            };
            let value = self.add(Expression::Constant(scalar));
            (self.binary(BinOp::Eq, id, value, Ty::BOOL), true)
        };
        let after = |holds| {
            let mut state = state.clone();
            state.tests.push((test, holds));
            state
        };
        let hit = self.follow(target, after(holds))?;
        let missed = after(!holds);
        let miss = if ty == Ty::BOOL && !arms.is_empty() {
            let last = arms[0].1;
            self.follow(last, missed)?
        } else {
            self.branch(&missed, id, arms, otherwise)?
        };
        let (Some(hit), Some(miss)) = (hit, miss) else {
            return Some(hit.or(miss));
        };
        let (yes, no) = if holds { (hit, miss) } else { (miss, hit) };
        Some(Some(self.choose(test, yes, no)))
    }

    /// `id`, or the constant it is after the tests of `state`.
    fn under(&mut self, state: &State, id: Id) -> Id {
        match state.tests.iter().find(|&&(test, _)| test == id) {
            Some(&(_, value)) => self.constant(value),
            None => id,
        }
    }

    /// `if test { yes } else { no }`, of `bool`s.
    fn choose(&mut self, test: Id, yes: Id, no: Id) -> Id {
        if yes == no {
            return yes;
        }
        match (self.as_bool(yes), self.as_bool(no)) {
            (Some(true), Some(false)) => test,
            (Some(false), Some(true)) => self.not(test),
            (Some(true), None) => self.binary(BinOp::BitOr, test, no, Ty::BOOL),
            (None, Some(false)) => self.binary(BinOp::BitAnd, test, yes, Ty::BOOL),
            (Some(false), None) => {
                let test = self.not(test);
                self.binary(BinOp::BitAnd, test, no, Ty::BOOL)
            }
            (None, Some(true)) => {
                let test = self.not(test);
                self.binary(BinOp::BitOr, test, yes, Ty::BOOL)
            }
            _ => {
                let inverse = self.not(test);
                let yes = self.binary(BinOp::BitAnd, test, yes, Ty::BOOL);
                let no = self.binary(BinOp::BitAnd, inverse, no, Ty::BOOL);
                self.binary(BinOp::BitOr, yes, no, Ty::BOOL)
            }
        }
    }

    fn not(&mut self, id: Id) -> Id {
        match self.expressions[id.0 as usize] {
            Expression::Constant(Scalar::Bool(value)) => return self.constant(!value),
            Expression::Not(id, _) => return id,
            Expression::Binary(op, left, right, ty) => {
                // Both `a < b` and `a >= b` are false of a NaN.
                let ordered = !matches!(self.ty(left).kind(), TyKind::Float(_));
                let inverse = match op {
                    BinOp::Eq => Some(BinOp::Ne),
                    BinOp::Ne => Some(BinOp::Eq),
                    BinOp::Lt if ordered => Some(BinOp::Ge),
                    BinOp::Ge if ordered => Some(BinOp::Lt),
                    BinOp::Gt if ordered => Some(BinOp::Le),
                    BinOp::Le if ordered => Some(BinOp::Gt),
                    _ => None,
                };
                if let Some(op) = inverse {
                    return self.binary(op, left, right, ty);
                }
            }
            _ => {}
        }
        self.add(Expression::Not(id, Ty::BOOL))
    }

    fn constant(&mut self, value: bool) -> Id {
        self.add(Expression::Constant(Scalar::Bool(value)))
    }

    fn as_bool(&self, id: Id) -> Option<bool> {
        match self.expressions[id.0 as usize] {
            Expression::Constant(Scalar::Bool(value)) => Some(value),
            _ => None,
        }
    }

    fn binary(&mut self, op: BinOp, left: Id, right: Id, ty: Ty) -> Id {
        if left == right && matches!(op, BinOp::BitAnd | BinOp::BitOr) {
            return left;
        }
        if let (&Expression::Constant(l), &Expression::Constant(r)) = (
            &self.expressions[left.0 as usize],
            &self.expressions[right.0 as usize],
        ) && let Some(known) = simplify::fold_comparison(op, l.into(), r.into())
        {
            return self.constant(known);
        }
        self.add(Expression::Binary(op, left, right, ty))
    }

    fn add(&mut self, expression: Expression) -> Id {
        let next = Id(self.expressions.len() as u32);
        let expressions = &mut self.expressions;
        *(self.ids.entry(expression)).or_insert_with_key(|expression| {
            expressions.push(expression.clone());
            next
        })
    }

    fn ty(&self, id: Id) -> Ty {
        match &self.expressions[id.0 as usize] {
            Expression::Local(local) => self.body.locals[*local].ty,
            Expression::Constant(scalar) => Constant::from(*scalar).ty(),
            Expression::Binary(_, _, _, ty) | Expression::Not(_, ty) | Expression::Cast(_, ty) => {
                *ty
            }
        }
    }

    /// What `rvalue` is when it is assigned to `dest`.
    fn value(&mut self, state: &State, rvalue: &Rvalue, entry: bool, dest: Local) -> Option<Value> {
        let ty = self.body.locals[dest].ty;
        let value = match rvalue {
            Rvalue::Use(operand) => self.operand(state, operand),
            Rvalue::Aggregate(kind, operands) => {
                let fields = (operands.iter())
                    .map(|operand| self.operand(state, operand))
                    .collect();
                match *kind {
                    AggregateKind::Tuple | AggregateKind::Struct(_) | AggregateKind::Closure => {
                        Some(Value::Fields(fields))
                    }
                    AggregateKind::Variant(strukt, variant) => {
                        Some(Value::Variant(strukt, variant, fields))
                    }
                    _ => None,
                }
            }
            Rvalue::Discriminant(place) => match self.place(state, place) {
                Some(Value::Variant(strukt, variant, _)) => {
                    let bits =
                        crate::discriminant_bits(self.items, self.discriminants, strukt, variant)?;
                    let TyKind::Int(int) = ty.kind() else {
                        return None;
                    };
                    Some(self.scalar(Scalar::Int(bits, int)))
                }
                _ => None,
            },
            Rvalue::BinaryOp(op, left, right) => {
                let traps = matches!(op, BinOp::Div | BinOp::Rem);
                match (self.operand(state, left), self.operand(state, right)) {
                    (Some(Value::Scalar(left)), Some(Value::Scalar(right))) if !traps => {
                        let left = self.under(state, left);
                        let right = self.under(state, right);
                        Some(Value::Scalar(self.binary(*op, left, right, ty)))
                    }
                    _ => None,
                }
            }
            Rvalue::UnaryOp(UnOp::Not, operand) => match self.operand(state, operand) {
                Some(Value::Scalar(id)) => {
                    let id = self.under(state, id);
                    Some(Value::Scalar(if ty == Ty::BOOL {
                        self.not(id)
                    } else {
                        self.add(Expression::Not(id, ty))
                    }))
                }
                _ => None,
            },
            Rvalue::Cast(operand, _) if is_scalar(ty) => match self.operand(state, operand) {
                Some(Value::Scalar(id)) => {
                    let id = self.under(state, id);
                    Some(self.cast(id, ty))
                }
                _ => None,
            },
            _ => None,
        };
        // Whatever the entry block computes is there already.
        if value.is_none() && entry && self.fixed[dest.index()] && is_scalar(ty) {
            return Some(Value::Scalar(self.add(Expression::Local(dest))));
        }
        value
    }

    fn scalar(&mut self, scalar: Scalar) -> Value {
        Value::Scalar(self.add(Expression::Constant(scalar)))
    }

    fn cast(&mut self, id: Id, ty: Ty) -> Value {
        if let Expression::Constant(Scalar::Int(bits, from)) = self.expressions[id.0 as usize]
            && let TyKind::Int(to) = ty.kind()
        {
            let shift = 128 - from.bits();
            let value = if from.is_signed() {
                ((bits << shift) as i128) >> shift
            } else {
                bits as i128
            };
            if let Constant::Int { bits, ty } = Constant::int(value, to) {
                return self.scalar(Scalar::Int(bits, ty));
            }
        }
        Value::Scalar(self.add(Expression::Cast(id, ty)))
    }

    fn operand(&mut self, state: &State, operand: &Operand) -> Option<Value> {
        match operand {
            Operand::Copy(place) | Operand::Move(place) => self.place(state, place),
            Operand::Const(constant) => Scalar::of(*constant).map(|scalar| self.scalar(scalar)),
        }
    }

    fn place(&mut self, state: &State, place: &Place) -> Option<Value> {
        let Some(mut value) = state.values.get(&place.local) else {
            let param = self.body.is_param(place.local) && place.projection.is_empty();
            return (param && is_scalar(self.body.place_ty(place, self.sigs)))
                .then(|| Value::Scalar(self.add(Expression::Local(place.local))));
        };
        let mut elems = place.projection.iter();
        while let Some(elem) = elems.next() {
            let fields = match (value, elem) {
                (Value::Fields(fields), ProjectionElem::Field(field)) => {
                    fields.get(*field as usize)
                }
                (Value::Variant(_, holds, fields), ProjectionElem::Downcast(variant))
                    if holds == variant =>
                {
                    match elems.next() {
                        Some(ProjectionElem::Field(field)) => fields.get(*field as usize),
                        _ => None,
                    }
                }
                _ => None,
            };
            value = fields?.as_ref()?;
        }
        Some(value.clone())
    }
}

/// A value that operations and tests take.
fn is_scalar(ty: Ty) -> bool {
    matches!(
        ty.kind(),
        TyKind::Int(_) | TyKind::Float(_) | TyKind::Bool | TyKind::Char
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BasicBlockData, Terminator, UnwindAction};

    /// A body with two `u32` parameters, `_1` and `_2`, and `bool`
    /// temporaries from `_3` on.
    fn body(blocks: Vec<(Vec<(u32, Rvalue)>, TerminatorKind)>) -> Body {
        let mut body = Body::empty(None);
        let int = Ty::int(IntTy::U32);
        let mut locals = vec![
            (Ty::BOOL, LocalKind::Return),
            (int, LocalKind::Param),
            (int, LocalKind::Param),
        ];
        locals.extend([(Ty::BOOL, LocalKind::Temp); 4]);
        for (ty, kind) in locals {
            body.locals.alloc(LocalDecl { ty, kind });
        }
        body.param_count = 2;
        for (assigned, kind) in blocks {
            body.blocks.alloc(BasicBlockData {
                statements: (assigned.into_iter())
                    .map(|(local, rvalue)| assign(Local::from_raw(local), rvalue))
                    .collect(),
                terminator: Terminator {
                    kind,
                    unwind: UnwindAction::Unreachable,
                    range: TextRange::default(),
                },
            });
        }
        body
    }

    fn local(index: u32) -> Operand {
        Operand::Copy(Local::from_raw(index).into())
    }

    fn compare(op: BinOp) -> Rvalue {
        Rvalue::BinaryOp(op, local(1), local(2))
    }

    fn known(value: bool) -> Rvalue {
        Rvalue::Use(Operand::Const(Constant::Bool(value)))
    }

    /// Goes to block `yes` if the `bool` in `test` holds, else to `no`.
    fn test(test: u32, yes: u32, no: u32) -> TerminatorKind {
        TerminatorKind::SwitchInt {
            discr: local(test),
            targets: vec![(0, BasicBlock::from_raw(no))],
            otherwise: BasicBlock::from_raw(yes),
            variants: None,
        }
    }

    fn goto(block: u32) -> TerminatorKind {
        TerminatorKind::Goto(BasicBlock::from_raw(block))
    }

    fn decided(body: &mut Body) -> bool {
        let (items, sigs) = (ItemTree::default(), Signatures::default());
        decide(&items, &sigs, &Discriminants::default(), body)
    }

    /// What `body`, of one block, returns, written out.
    fn result(body: &Body) -> String {
        assert_eq!(body.blocks.len(), 1);
        let statements = &body.blocks[Body::entry()].statements;
        fn text(statements: &[Statement], operand: &Operand) -> String {
            let place = match operand {
                Operand::Copy(place) | Operand::Move(place) => place,
                Operand::Const(Constant::Bool(value)) => return value.to_string(),
                Operand::Const(_) => unreachable!("only `bool`s are compared"),
            };
            let assigned = statements
                .iter()
                .rev()
                .find_map(|statement| match &statement.kind {
                    StatementKind::Assign(dest, rvalue) if dest == place => Some(rvalue),
                    _ => None,
                });
            match assigned {
                None => format!("_{}", place.local.index()),
                Some(Rvalue::Use(operand)) => text(statements, operand),
                Some(Rvalue::UnaryOp(_, operand)) => format!("!{}", text(statements, operand)),
                Some(Rvalue::BinaryOp(op, left, right)) => {
                    format!(
                        "({op:?} {} {})",
                        text(statements, left),
                        text(statements, right)
                    )
                }
                Some(other) => unreachable!("{other:?}"),
            }
        }
        text(statements, &Operand::Copy(Body::RETURN.into()))
    }

    #[test]
    fn branches_between_known_results_become_operations() {
        // `_1 < _2 || _1 == _2 && _1 > _2`, through a flag.
        let mut lexicographic = body(vec![
            (vec![(3, compare(BinOp::Lt))], test(3, 1, 2)),
            (vec![(4, known(true))], goto(5)),
            (vec![(5, compare(BinOp::Eq))], test(5, 3, 4)),
            (vec![(4, compare(BinOp::Gt))], goto(5)),
            (vec![(4, known(false))], goto(5)),
            (vec![(0, Rvalue::Use(local(4)))], TerminatorKind::Return),
        ]);
        assert!(decided(&mut lexicographic));
        assert_eq!(
            result(&lexicographic),
            "(BitOr (Lt _1 _2) (BitAnd (Eq _1 _2) (Gt _1 _2)))"
        );
    }

    #[test]
    fn a_test_is_known_behind_itself() {
        // The second test of `_1 == _2` has one way out on each path.
        let mut twice = body(vec![
            (vec![(3, compare(BinOp::Eq))], test(3, 1, 1)),
            (vec![(4, compare(BinOp::Eq))], test(4, 2, 3)),
            (vec![(0, known(false))], TerminatorKind::Return),
            (vec![(0, compare(BinOp::Ne))], TerminatorKind::Return),
        ]);
        assert!(decided(&mut twice));
        assert_eq!(result(&twice), "(Ne _1 _2)");
    }

    #[test]
    fn a_path_that_is_never_taken_decides_nothing() {
        let mut body = body(vec![
            (vec![(3, compare(BinOp::Lt))], test(3, 1, 2)),
            (vec![], TerminatorKind::Unreachable),
            (vec![(0, compare(BinOp::Ge))], TerminatorKind::Return),
        ]);
        assert!(decided(&mut body));
        assert_eq!(result(&body), "(Ge _1 _2)");
    }

    #[test]
    fn a_division_stays_behind_its_test() {
        let int = Ty::int(IntTy::U32);
        let mut body = body(vec![
            (vec![(3, compare(BinOp::Lt))], test(3, 1, 2)),
            (
                vec![(7, compare(BinOp::Div)), (0, known(true))],
                TerminatorKind::Return,
            ),
            (vec![(0, known(false))], TerminatorKind::Return),
        ]);
        let quotient = body.locals.alloc(LocalDecl {
            ty: int,
            kind: LocalKind::Temp,
        });
        assert_eq!(quotient, Local::from_raw(7));
        let used = body.clone();
        // What nothing reads can go.
        assert!(decided(&mut body));
        assert_eq!(result(&body), "(Lt _1 _2)");
        let mut body = used;
        let same = Rvalue::BinaryOp(BinOp::Eq, local(7), local(1));
        body.blocks[BasicBlock::from_raw(1)].statements[1] = assign(Body::RETURN, same);
        assert!(!decided(&mut body));
        assert_eq!(body.blocks.len(), 3);
    }
}
