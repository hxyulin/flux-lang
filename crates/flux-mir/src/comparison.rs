//! Reads the fields that a comparison may need before its first branch.
//!
//! A derived `cmp` of a struct compares the first fields, and reads the
//! second ones only if those were equal:
//!
//! ```text
//! bb0: _3 = (*_1).0; _4 = (*_2).0; _5 = Lt(_3, _4); switchInt(_5)
//! bb1: _0 = Less; goto bb4
//! bb2: _6 = Eq(_3, _4); switchInt(_6)
//! bb3: _7 = (*_1).1; _8 = (*_2).1; ..
//! ```
//!
//! keel turns a branch around arithmetic into a choice without a branch, but
//! it can't move a load up: nothing in its IR says that the address can be
//! read there. On random data such a branch can't be predicted, which made
//! sorting pairs take 3.3 times as long as with rustc. What a reference
//! parameter refers to can be read at any time during the call, as LLVM's
//! `dereferenceable` says, and only an `UnsafeCell` in it can change. So in a
//! body that only reads and compares, all reads can come first.
//!
//! The order of two enums also needs their variants, and the fields that only
//! some variants have. A number in a variant is in the memory of the enum
//! whichever variant it has, and any bits are a number, so that too can be
//! read first. The result uses it only if the variant is the right one.

use rustc_hash::FxHashMap;

use flux_hir::ItemTree;
use flux_syntax::TextRange;
use flux_ty::{Signatures, Ty, TyKind};

use crate::visit::{self, Use};
use crate::{
    AggregateKind, BasicBlock, BinOp, Body, Discriminants, Local, LocalDecl, LocalKind, Operand,
    Place, ProjectionElem, Rvalue, Statement, StatementKind, TerminatorKind, decide, simplify,
};

/// The most blocks of a body worth the analysis.
const MAX_BLOCKS: usize = 96;
/// The most values read first, which is eight fields of two structs.
const MAX_READS: usize = 16;

/// Whether a function from `body`'s parameters to its result may be a
/// comparison: it takes references and returns a `bool` or an `Ordering`,
/// perhaps in an `Option`.
pub(crate) fn may_compare(items: &ItemTree, body: &Body) -> bool {
    let is_ordering =
        |ty: Ty| matches!(ty.kind(), TyKind::Adt(adt, _) if is_enum(items, adt.strukt, "Ordering"));
    let returned = body.locals[Body::RETURN].ty;
    let compares = returned == Ty::BOOL
        || is_ordering(returned)
        || matches!(returned.kind(), TyKind::Adt(adt, [ty])
            if is_enum(items, adt.strukt, "Option") && is_ordering(*ty));
    let refers = |ty: Ty| {
        matches!(ty.kind(), TyKind::Ref(_, ty)
            if matches!(ty.kind(), TyKind::Adt(..) | TyKind::Tuple(_) | TyKind::Ref(..)))
    };
    compares
        && (body.params()).any(|param| {
            let ty = body.locals[param].ty;
            // A closure has its parameters in a tuple.
            refers(ty)
                || matches!(ty.kind(), TyKind::Tuple(tys) if tys.iter().any(|&ty| refers(ty)))
        })
}

fn is_enum(items: &ItemTree, strukt: flux_hir::StructId, name: &str) -> bool {
    items.lang_enums.get(&flux_intern::Symbol::intern(name)) == Some(&strukt)
}

/// Whether [`flatten`] could write `body` without branches once its calls are
/// inlined: it has no loop and nothing to drop or to check.
pub(crate) fn may_flatten(body: &Body) -> bool {
    // Code that only runs while unwinding goes away with the calls.
    let next = |block: BasicBlock| body.blocks[block].terminator.kind.successors();
    order_of(body, &|block| next(block).collect()).is_some_and(|order| {
        order.iter().all(|&block| {
            matches!(
                body.blocks[block].terminator.kind,
                TerminatorKind::Goto(_)
                    | TerminatorKind::SwitchInt { .. }
                    | TerminatorKind::Return
                    | TerminatorKind::Unreachable
                    | TerminatorKind::Call { .. }
            )
        })
    })
}

/// Writes `body`, whose types are known, so that keel needs fewer branches.
/// Does nothing, and returns false, if it does more than read, compare and
/// branch, or if nothing can be gained.
pub(crate) fn flatten(
    items: &ItemTree,
    sigs: &Signatures,
    discriminants: &Discriminants,
    body: &mut Body,
) -> bool {
    if !(2..=MAX_BLOCKS).contains(&body.blocks.len()) || !only_compares(body) {
        return false;
    }
    let Some(order) = without_loops(body) else {
        return false;
    };
    // Reading the fields of every variant first only pays if no branch on the
    // variant is left.
    if body.locals[Body::RETURN].ty == Ty::BOOL && orders_enums(body) {
        let mut flat = body.clone();
        if read_first(items, sigs, &mut flat, &order, true) {
            simplify::simplify(sigs, &mut flat);
        }
        if decide::decide(items, sigs, discriminants, &mut flat) {
            simplify::simplify(sigs, &mut flat);
            simplify::remove_unused_locals(&mut flat);
            *body = flat;
            return true;
        }
    }
    let moved = read_first(items, sigs, body, &order, false);
    if moved {
        simplify::simplify(sigs, body);
    }
    let decided = decide::decide(items, sigs, discriminants, body);
    if decided {
        simplify::simplify(sigs, body);
    }
    if moved || decided {
        simplify::remove_unused_locals(body);
    }
    moved || decided
}

/// Whether `body` finds the order of two enums. If it only looks for equal
/// ones, the variants mostly tell them apart, and leaving early is better.
fn orders_enums(body: &Body) -> bool {
    let has = |wanted: fn(&Rvalue) -> bool| {
        (body.blocks.values().flat_map(|data| &data.statements)).any(
            |statement| matches!(&statement.kind, StatementKind::Assign(_, value) if wanted(value)),
        )
    };
    has(|value| matches!(value, Rvalue::Discriminant(place) if place.has_deref()))
        && has(|value| {
            matches!(
                value,
                Rvalue::BinaryOp(BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge, ..)
            )
        })
}

/// Moves the reads of numbers, `bool`s and `char`s behind the reference
/// parameters of `body` to its start, for blocks in `order`. Returns false if
/// they are there already.
///
/// With `payloads`, so are the variants of enums and the numbers in them,
/// also in those that a value may not be of.
fn read_first(
    items: &ItemTree,
    sigs: &Signatures,
    body: &mut Body,
    order: &[BasicBlock],
    payloads: bool,
) -> bool {
    let mut found = Reads {
        items,
        sigs,
        payloads,
        tags: Vec::new(),
        origins: origins(body),
        steady: FxHashMap::default(),
        places: Vec::new(),
        late: false,
    };
    let mut blocks = std::mem::take(&mut body.blocks);
    for &block in order {
        let data = &mut blocks[block];
        let visit = &mut |place: &mut Place, how| {
            if how == Use::Read {
                found.record(body, place, block == Body::entry());
            }
        };
        for statement in &mut data.statements {
            visit::statement_places(statement, visit);
        }
        visit::terminator_places(&mut data.terminator, visit);
        if payloads {
            for statement in &data.statements {
                if let StatementKind::Assign(dest, Rvalue::Discriminant(place)) = &statement.kind {
                    found.record_tag(
                        body,
                        place,
                        body.place_ty(dest, sigs),
                        block == Body::entry(),
                    );
                }
            }
        }
    }
    if found.late {
        let mut tags: Vec<(Place, Local)> = Vec::new();
        let mut names: Vec<(Place, Local)> = Vec::new();
        let mut first = Vec::new();
        for place in std::mem::take(&mut found.places) {
            let local = body.locals.alloc(LocalDecl {
                ty: body.place_ty(&place, sigs),
                kind: LocalKind::Temp,
            });
            first.push(Statement {
                kind: StatementKind::Assign(
                    local.into(),
                    Rvalue::Use(Operand::Copy(place.clone())),
                ),
                range: TextRange::default(),
            });
            names.push((place, local));
        }
        for (place, ty) in std::mem::take(&mut found.tags) {
            let local = body.locals.alloc(LocalDecl {
                ty,
                kind: LocalKind::Temp,
            });
            first.push(Statement {
                kind: StatementKind::Assign(local.into(), Rvalue::Discriminant(place.clone())),
                range: TextRange::default(),
            });
            tags.push((place, local));
        }
        if !tags.is_empty() {
            for statement in blocks.values_mut().flat_map(|data| &mut data.statements) {
                if let StatementKind::Assign(dest, rvalue) = &mut statement.kind
                    && let Rvalue::Discriminant(place) = rvalue
                    && let Some(origin) = found.origin(body, place)
                    && let Some((_, local)) = tags.iter().find(|(read, _)| *read == origin)
                    && body.locals[*local].ty == body.place_ty(dest, sigs)
                {
                    *rvalue = Rvalue::Use(Operand::Copy((*local).into()));
                }
            }
        }
        let visit = &mut |place: &mut Place, how| {
            if how == Use::Read
                && let Some(origin) = found.origin(body, place)
                && let Some((_, local)) = names.iter().find(|(read, _)| *read == origin)
            {
                *place = (*local).into();
            }
        };
        for data in blocks.values_mut() {
            for statement in &mut data.statements {
                visit::statement_places(statement, visit);
            }
            visit::terminator_places(&mut data.terminator, visit);
        }
        let entry = &mut blocks[Body::entry()];
        first.append(&mut entry.statements);
        entry.statements = first;
    }
    body.blocks = blocks;
    found.late
}

/// The reads of a body that can come first.
struct Reads<'a> {
    items: &'a ItemTree,
    sigs: &'a Signatures,
    /// What the locals that are assigned once hold, where that is a copy, an
    /// address or a value made of others.
    origins: FxHashMap<Local, Rvalue>,
    /// Whether what a reference of this type refers to keeps its value.
    steady: FxHashMap<Ty, bool>,
    /// Places in terms of the parameters.
    places: Vec<Place>,
    /// Whether to look into enums.
    payloads: bool,
    /// Enums whose variant is read, and the type of that.
    tags: Vec<(Place, Ty)>,
    /// One of them is after a branch.
    late: bool,
}

/// The most steps from a place to the parameter it is in.
const MAX_STEPS: usize = 32;

impl Reads<'_> {
    /// `place` in terms of a parameter. Nothing changes during a comparison,
    /// so both have the same value wherever `place` can be read.
    fn origin(&self, body: &Body, place: &Place) -> Option<Place> {
        let mut place = place.clone();
        for _ in 0..MAX_STEPS {
            if body.is_param(place.local) {
                return Some(place);
            }
            let first = place.projection.first();
            let (from, rest) = match self.origins.get(&place.local)? {
                Rvalue::Use(Operand::Copy(from) | Operand::Move(from)) => (from, 0),
                Rvalue::Ref { place: from, .. } if first == Some(&ProjectionElem::Deref) => {
                    (from, 1)
                }
                Rvalue::Aggregate(_, parts) => match (first, parts.as_slice()) {
                    (Some(&ProjectionElem::Field(field)), parts) => match &parts[field as usize] {
                        Operand::Copy(from) | Operand::Move(from) => (from, 1),
                        Operand::Const(_) => return None,
                    },
                    _ => return None,
                },
                _ => return None,
            };
            let mut projection = from.projection.to_vec();
            projection.extend_from_slice(&place.projection[rest..]);
            place = Place {
                local: from.local,
                projection: projection.into(),
            };
        }
        None
    }

    fn record(&mut self, body: &Body, place: &Place, entry: bool) {
        if !is_plain(body.place_ty(place, self.sigs)) {
            return;
        }
        let Some(place) = self.origin(body, place) else {
            return;
        };
        if self.places.contains(&place) || !self.can_come_first(body, &place, entry) {
            return;
        }
        // Fields are read in the order of the comparison.
        if self.places.len() + self.tags.len() < MAX_READS {
            self.places.push(place);
            self.late |= !entry;
        }
    }

    /// Like [`Reads::record`], for the variant of `place`, read as a `ty`.
    fn record_tag(&mut self, body: &Body, place: &Place, ty: Ty, entry: bool) {
        let Some(place) = self.origin(body, place) else {
            return;
        };
        if self.tags.iter().any(|(tag, _)| *tag == place)
            || !self.can_come_first(body, &place, entry)
        {
            return;
        }
        if self.places.len() + self.tags.len() < MAX_READS {
            self.tags.push((place, ty));
            self.late |= !entry;
        }
    }

    /// Whether `place`, behind a parameter, can be read before anything else.
    fn can_come_first(&mut self, body: &Body, place: &Place, entry: bool) -> bool {
        let mut references = 0;
        let mut payload = false;
        for (i, elem) in place.projection.iter().enumerate() {
            let outer = body.place_ty(
                &Place {
                    local: place.local,
                    projection: place.projection.prefix(i),
                },
                self.sigs,
            );
            match elem {
                // Only the program knows which field of a union is valid.
                ProjectionElem::Field(_) => {
                    if matches!(outer.kind(), TyKind::Adt(adt, _)
                        if self.items.structs[adt.strukt].is_union)
                    {
                        return false;
                    }
                }
                // The bytes of a variant are there whichever variant it is,
                // and a number can have any bits. A reference can't.
                ProjectionElem::Downcast(_) if self.payloads && !payload => payload = true,
                ProjectionElem::Deref => {
                    if payload || !self.is_steady(outer) {
                        return false;
                    }
                    // A reference behind a reference has to be good once the
                    // body uses it, which it does from the start.
                    references += 1;
                    let through = &place.projection[..=i];
                    if references > 1
                        && !entry
                        && !(self.places.iter())
                            .any(|p| p.local == place.local && p.projection.starts_with(through))
                    {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        references > 0
            && (!payload
                || matches!(
                    body.place_ty(place, self.sigs).kind(),
                    TyKind::Int(_) | TyKind::Float(_)
                ))
    }

    /// Whether `ty` is a reference to memory that keeps its value during the
    /// call.
    fn is_steady(&mut self, ty: Ty) -> bool {
        *self.steady.entry(ty).or_insert_with(|| {
            matches!(ty.kind(), TyKind::Ref(_, to)
                if !flux_solve::traits::has_interior_mutability(self.items, self.sigs, to))
        })
    }
}

/// What the locals of `body` hold that are assigned once, where
/// [`Reads::origin`] can see through it.
fn origins(body: &Body) -> FxHashMap<Local, Rvalue> {
    let mut found: FxHashMap<Local, Option<&Rvalue>> = FxHashMap::default();
    for statement in body.blocks.values().flat_map(|data| &data.statements) {
        if let StatementKind::Assign(dest, rvalue) = &statement.kind {
            let transparent = match rvalue {
                Rvalue::Use(Operand::Copy(_) | Operand::Move(_)) | Rvalue::Ref { .. } => true,
                Rvalue::Aggregate(kind, _) => matches!(
                    kind,
                    AggregateKind::Tuple | AggregateKind::Struct(_) | AggregateKind::Closure
                ),
                _ => false,
            };
            (found.entry(dest.local))
                .and_modify(|found| *found = None)
                .or_insert((transparent && dest.projection.is_empty()).then_some(rvalue));
        }
    }
    (found.into_iter())
        .filter_map(|(local, rvalue)| Some((local, rvalue?.clone())))
        .collect()
}

/// A value in one register that a comparison reads.
fn is_plain(ty: Ty) -> bool {
    match ty.kind() {
        TyKind::Int(int) => int.bits() <= 64,
        TyKind::Float(_) | TyKind::Bool | TyKind::Char => true,
        _ => false,
    }
}

/// Whether nothing in `body` has an effect but on its own locals, so that a
/// read of memory gives the same value wherever it is.
fn only_compares(body: &Body) -> bool {
    body.blocks.values().all(|data| {
        matches!(
            data.terminator.kind,
            TerminatorKind::Goto(_)
                | TerminatorKind::SwitchInt { .. }
                | TerminatorKind::Return
                | TerminatorKind::Unreachable
        ) && data.statements.iter().all(|statement| {
            let StatementKind::Assign(dest, rvalue) = &statement.kind else {
                return true;
            };
            !dest.has_deref()
                && !body.is_param(dest.local)
                && !matches!(rvalue, Rvalue::InlineAsm { .. })
        })
    })
}

/// The blocks of `body` in an order where each comes after those that jump to
/// it, or `None` if it has a loop.
fn without_loops(body: &Body) -> Option<Vec<BasicBlock>> {
    order_of(body, &|block| {
        body.blocks[block].terminator.successors().collect()
    })
}

/// [`without_loops`] for the blocks that `successors` leads to.
fn order_of(
    body: &Body,
    successors: &dyn Fn(BasicBlock) -> Vec<BasicBlock>,
) -> Option<Vec<BasicBlock>> {
    let mut entered = vec![false; body.blocks.len()];
    let mut left = vec![false; body.blocks.len()];
    let mut order = Vec::new();
    let mut stack = vec![(Body::entry(), successors(Body::entry()))];
    entered[Body::entry().index()] = true;
    while let Some((block, next)) = stack.last_mut() {
        match next.pop() {
            Some(next) if !entered[next.index()] => {
                entered[next.index()] = true;
                stack.push((next, successors(next)));
            }
            Some(next) if !left[next.index()] => return None,
            Some(_) => {}
            None => {
                left[block.index()] = true;
                order.push(*block);
                stack.pop();
            }
        }
    }
    order.reverse();
    Some(order)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BasicBlockData, Constant, Terminator, UnwindAction};
    use flux_ty::{IntTy, Mutability};

    /// `a.0 == b.0 && a.1 == b.1`, where `a` and `b` have type `param`.
    fn equal(param: Ty, depth: usize) -> Body {
        let mut body = Body::empty(None);
        let int = Ty::int(IntTy::U32);
        for (ty, kind) in [
            (Ty::BOOL, LocalKind::Return),
            (param, LocalKind::Param),
            (param, LocalKind::Param),
            (Ty::BOOL, LocalKind::Temp),
            (int, LocalKind::Temp),
        ] {
            body.locals.alloc(LocalDecl { ty, kind });
        }
        body.param_count = 2;
        let field = |local, index| {
            let mut place = Place::from(Local::from_raw(local));
            for _ in 0..depth {
                place = place.deref();
            }
            Operand::Copy(place.field(index))
        };
        let same = |index| Rvalue::BinaryOp(BinOp::Eq, field(1, index), field(2, index));
        let test = Local::from_raw(3);
        let falsity = Rvalue::Use(Operand::Const(Constant::Bool(false)));
        let blocks = [
            (
                vec![(test, same(0))],
                TerminatorKind::SwitchInt {
                    discr: Operand::Move(test.into()),
                    targets: vec![(0, BasicBlock::from_raw(2))],
                    otherwise: BasicBlock::from_raw(1),
                    variants: None,
                },
            ),
            (vec![(Body::RETURN, same(1))], TerminatorKind::Return),
            (vec![(Body::RETURN, falsity)], TerminatorKind::Return),
        ];
        for (assigned, kind) in blocks {
            let range = TextRange::default();
            body.blocks.alloc(BasicBlockData {
                statements: (assigned.into_iter())
                    .map(|(dest, value)| Statement {
                        kind: StatementKind::Assign(dest.into(), value),
                        range,
                    })
                    .collect(),
                terminator: Terminator {
                    kind,
                    unwind: UnwindAction::Unreachable,
                    range,
                },
            });
        }
        body
    }

    fn reference(ty: Ty) -> Ty {
        Ty::new(TyKind::Ref(Mutability::Not, ty))
    }

    fn pair() -> Ty {
        let int = Ty::int(IntTy::U32);
        Ty::new(TyKind::Tuple(Ty::list(&[int, int])))
    }

    /// The places read through a pointer in each block.
    fn reads(body: &mut Body) -> Vec<usize> {
        let mut counts = Vec::new();
        for data in body.blocks.values_mut() {
            let mut count = 0;
            let visit = &mut |place: &mut Place, how| {
                count += usize::from(how == Use::Read && place.has_deref());
            };
            for statement in &mut data.statements {
                visit::statement_places(statement, visit);
            }
            counts.push(count);
        }
        counts
    }

    fn moved(body: &mut Body) -> bool {
        let order = without_loops(body);
        only_compares(body)
            && order.is_some_and(|order| {
                read_first(
                    &ItemTree::default(),
                    &Signatures::default(),
                    body,
                    &order,
                    false,
                )
            })
    }

    #[test]
    fn fields_behind_references_are_read_first() {
        for depth in [1, 2] {
            let param = (0..depth).fold(pair(), |ty, _| reference(ty));
            let mut body = equal(param, depth);
            assert_eq!(reads(&mut body), [2, 2, 0]);
            assert!(moved(&mut body));
            assert_eq!(reads(&mut body), [4, 0, 0]);
            // All are there already.
            assert!(!moved(&mut body));
        }
    }

    #[test]
    fn a_raw_pointer_is_read_where_the_body_reads_it() {
        let mut body = equal(Ty::raw_ptr(Mutability::Not, pair()), 1);
        assert!(!moved(&mut body));
        assert_eq!(reads(&mut body), [2, 2, 0]);
    }

    #[test]
    fn a_write_through_a_parameter_keeps_the_order() {
        let param = Ty::new(TyKind::Ref(Mutability::Mut, pair()));
        let mut body = equal(param, 1);
        let target = Place::from(Local::from_raw(1)).deref().field(1);
        let zero = Operand::Const(Constant::Int {
            bits: 0,
            ty: IntTy::U32,
        });
        body.blocks[Body::entry()].statements.push(Statement {
            kind: StatementKind::Assign(target, Rvalue::Use(zero)),
            range: TextRange::default(),
        });
        assert!(!moved(&mut body));
        assert_eq!(reads(&mut body), [2, 2, 0]);
    }

    #[test]
    fn a_loop_keeps_the_order() {
        let mut body = equal(reference(pair()), 1);
        let last = &mut body.blocks[BasicBlock::from_raw(1)];
        last.terminator.kind = TerminatorKind::Goto(Body::entry());
        assert!(!moved(&mut body));
    }
}
