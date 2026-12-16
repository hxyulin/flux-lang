//! Removes work from a body that its checks no longer need: copies of
//! values that never change, references only used to reach what they point
//! to, tests of constants, and jumps between blocks with one way in.
//!
//! A body is simplified after borrow checking, the lints and constant
//! evaluation's own checks have seen it, since they report on the body as
//! written. What the code does at run time stays the same: every removed
//! statement only wrote a temporary that nothing reads.

use flux_syntax::TextRange;
use flux_ty::{Signatures, Ty, TyKind};

use crate::visit::{self, Use};
use crate::{
    BasicBlock, BasicBlockData, BinOp, Body, Constant, Local, LocalKind, Operand, Place,
    Projection, ProjectionElem, Rvalue, Statement, StatementKind, Terminator, TerminatorKind, UnOp,
    UnwindAction,
};

/// What a local that is assigned once holds.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Known {
    Constant(Constant),
    /// The value of another local that is assigned once.
    Value {
        local: Local,
        /// It was moved here, so the other is not used again.
        moved: bool,
    },
    /// The address of a place that stays where it is.
    Address(Place),
}

/// How a body uses each local.
pub(crate) struct Locals {
    /// Whole assignments, counting a parameter's by the caller.
    pub(crate) definitions: Vec<u32>,
    /// Written in part, borrowed or dropped, so it may change otherwise.
    pub(crate) changes: Vec<bool>,
    /// Places that read it or go through it.
    uses: Vec<u32>,
}

impl Locals {
    pub(crate) fn of(body: &mut Body) -> Locals {
        let count = body.locals.len();
        let mut found = Locals {
            definitions: vec![0; count],
            changes: vec![false; count],
            uses: vec![0; count],
        };
        for param in body.params() {
            found.definitions[param.index()] = 1;
        }
        for data in body.blocks.values_mut() {
            found.add(data);
        }
        found
    }

    /// Counts what `data` uses.
    pub(crate) fn add(&mut self, data: &mut BasicBlockData) {
        for statement in &mut data.statements {
            self.add_statement(statement);
        }
        visit::terminator_places(&mut data.terminator, &mut |place, how| {
            self.record(place, how);
        });
    }

    pub(crate) fn add_statement(&mut self, statement: &mut Statement) {
        visit::statement_places(statement, &mut |place, how| self.record(place, how));
    }

    /// Counts what `terminator`, which leaves the body, used no longer. A
    /// local that it changed still counts as changed.
    pub(crate) fn remove(&mut self, terminator: &mut Terminator) {
        visit::terminator_places(terminator, &mut |place, how| {
            for local in place.index_locals() {
                self.uses[local.index()] -= 1;
            }
            if how == Use::Write && place.projection.is_empty() {
                self.definitions[place.local.index()] -= 1;
            } else {
                self.uses[place.local.index()] -= 1;
            }
        });
    }

    /// Makes room for the locals that were added to a body.
    pub(crate) fn grow(&mut self, locals: usize) {
        self.definitions.resize(locals, 0);
        self.changes.resize(locals, false);
        self.uses.resize(locals, 0);
    }

    fn record(&mut self, place: &Place, how: Use) {
        let index = place.local.index();
        for local in place.index_locals() {
            self.uses[local.index()] += 1;
        }
        if how == Use::Write && place.projection.is_empty() {
            self.definitions[index] += 1;
            return;
        }
        self.uses[index] += 1;
        // Through a pointer, the local itself is only read.
        let through = matches!(
            place.projection.first(),
            Some(ProjectionElem::Deref | ProjectionElem::BoxDeref)
        );
        self.changes[index] |= match how {
            Use::Write | Use::Borrow | Use::Drop => {
                !through || place.projection.first() == Some(&ProjectionElem::BoxDeref)
            }
            Use::Read | Use::Mention => false,
        };
    }

    /// Whether `local` is assigned once and read whole once.
    pub(crate) fn is_single_use(&self, local: Local) -> bool {
        self.is_assigned_once(local) && self.uses[local.index()] == 1
    }

    fn is_assigned_once(&self, local: Local) -> bool {
        local != Body::RETURN
            && self.definitions[local.index()] == 1
            && !self.changes[local.index()]
    }

    /// The locals that hold one value wherever they are read: assigned
    /// once, before every use on every path. A local assigned once can
    /// still carry a value around a loop, since expanding the `uninit`
    /// intrinsic leaves no assignment behind.
    fn fixed(&self, body: &mut Body) -> Vec<bool> {
        let mut fixed: Vec<bool> = (0..body.locals.len())
            .map(|index| self.is_assigned_once(Local::from_raw(index as u32)))
            .collect();
        let mut assigned: Vec<Option<(BasicBlock, usize)>> = vec![None; body.locals.len()];
        for (block, data) in body.blocks.iter() {
            for (index, statement) in data.statements.iter().enumerate() {
                if let StatementKind::Assign(dest, _) = &statement.kind
                    && dest.projection.is_empty()
                {
                    assigned[dest.local.index()] = Some((block, index));
                }
            }
            if let TerminatorKind::Call { dest, .. } | TerminatorKind::CallIndirect { dest, .. } =
                &data.terminator.kind
                && dest.projection.is_empty()
            {
                assigned[dest.local.index()] = Some((block, usize::MAX));
            }
        }
        let dominators = Dominators::of(body);
        for block in (0..body.blocks.len() as u32).map(BasicBlock::from_raw) {
            let mut check = |place: &mut Place, how, at: usize| {
                let mut read = |local: Local| {
                    // The caller assigns parameters.
                    if let Some((definition, index)) = assigned[local.index()] {
                        fixed[local.index()] &= if definition == block {
                            index < at
                        } else {
                            dominators.dominates(definition, block)
                        };
                    }
                };
                if how != Use::Write || !place.projection.is_empty() {
                    read(place.local);
                }
                place.index_locals().for_each(read);
            };
            let data = &mut body.blocks[block];
            for (index, statement) in data.statements.iter_mut().enumerate() {
                visit::statement_places(statement, &mut |place, how| check(place, how, index));
            }
            visit::terminator_places(&mut data.terminator, &mut |place, how| {
                check(place, how, usize::MAX);
            });
        }
        fixed
    }
}

/// Which blocks every path from the entry to a block goes through.
struct Dominators {
    /// By block, when a walk of the dominator tree enters and leaves it.
    /// Unreachable blocks have none.
    spans: Vec<Option<(u32, u32)>>,
}

impl Dominators {
    /// By Cooper, Harvey and Kennedy's iteration over blocks in reverse
    /// postorder.
    fn of(body: &Body) -> Dominators {
        let count = body.blocks.len();
        let mut spans = vec![None; count];
        let mut postorder = Vec::with_capacity(count);
        let mut seen = vec![false; count];
        seen[0] = true;
        let mut stack = vec![(Body::entry(), successors(body, Body::entry()))];
        while let Some((block, next)) = stack.last_mut() {
            match next.pop() {
                Some(next) => {
                    if !std::mem::replace(&mut seen[next.index()], true) {
                        stack.push((next, successors(body, next)));
                    }
                }
                None => {
                    postorder.push(*block);
                    stack.pop();
                }
            }
        }
        let mut number = vec![usize::MAX; count];
        for (index, block) in postorder.iter().enumerate() {
            number[block.index()] = index;
        }
        let reached = postorder.len();
        let mut predecessors = vec![smallvec::SmallVec::<[usize; 2]>::new(); reached];
        for &block in &postorder {
            for next in body.blocks[block].terminator.successors() {
                predecessors[number[next.index()]].push(number[block.index()]);
            }
        }
        // By postorder number, each block's immediate dominator's.
        let mut parents = vec![usize::MAX; reached];
        parents[reached - 1] = reached - 1;
        loop {
            let mut changed = false;
            for block in (0..reached - 1).rev() {
                let mut parent = usize::MAX;
                for &from in &predecessors[block] {
                    if parents[from] == usize::MAX {
                        continue;
                    }
                    if parent == usize::MAX {
                        parent = from;
                        continue;
                    }
                    let mut other = from;
                    while parent != other {
                        while parent < other {
                            parent = parents[parent];
                        }
                        while other < parent {
                            other = parents[other];
                        }
                    }
                }
                changed |= std::mem::replace(&mut parents[block], parent) != parent;
            }
            if !changed {
                break;
            }
        }
        // A parent has a higher number, so counts add up in one pass, and
        // a second pass from the entry places each subtree.
        let mut sizes = vec![1u32; reached];
        for block in 0..reached - 1 {
            sizes[parents[block]] += sizes[block];
        }
        let mut starts = vec![0u32; reached];
        let mut free = vec![1u32; reached];
        for block in (0..reached).rev() {
            if block != reached - 1 {
                let parent = parents[block];
                starts[block] = starts[parent] + free[parent];
                free[parent] += sizes[block];
            }
            spans[postorder[block].index()] = Some((starts[block], starts[block] + sizes[block]));
        }
        Dominators { spans }
    }

    /// Whether `above` dominates `below`; every block does an unreachable
    /// one.
    fn dominates(&self, above: BasicBlock, below: BasicBlock) -> bool {
        match (self.spans[above.index()], self.spans[below.index()]) {
            (_, None) => true,
            (None, Some(_)) => false,
            (Some((start, end)), Some((at, _))) => (start..end).contains(&at),
        }
    }
}

fn successors(body: &Body, block: BasicBlock) -> smallvec::SmallVec<[BasicBlock; 4]> {
    body.blocks[block].terminator.successors().collect()
}

/// What a reference or raw pointer points to.
fn pointee(ty: Ty) -> Option<Ty> {
    match ty.kind() {
        TyKind::Ref(_, ty) | TyKind::RawPtr(_, ty) => Some(ty),
        _ => None,
    }
}

/// Simplifies `body`, whose checks are done.
pub(crate) fn simplify(sigs: &Signatures, body: &mut Body) {
    // A reference removed can leave the local it borrowed fixed, whose
    // copies the next round removes. Two rounds reach nearly everything.
    for _ in 0..3 {
        if !propagate(sigs, body) {
            break;
        }
    }
    merge_blocks(body);
    crate::switches::compact_cfg(body);
}

/// Replaces uses of fixed locals by what they hold, folds what became
/// constant and removes the assignments nothing reads. Whether it changed
/// anything.
fn propagate(sigs: &Signatures, body: &mut Body) -> bool {
    let mut locals = Locals::of(body);
    let fixed = locals.fixed(body);
    let mut known: Vec<Option<Known>> = vec![None; body.locals.len()];
    let mut changed = false;
    let mut blocks = std::mem::take(&mut body.blocks);
    for data in blocks.values_mut() {
        for statement in &mut data.statements {
            rewrite_statement(&known, &mut statement.kind, &mut changed);
            let StatementKind::Assign(dest, rvalue) = &mut statement.kind else {
                continue;
            };
            if let Some(constant) = fold(sigs, body, rvalue) {
                *rvalue = Rvalue::Use(Operand::Const(constant));
                changed = true;
            }
            // Borrowing all of what a pointer points to copies the pointer.
            if let Rvalue::Ref { place, .. } = rvalue
                && *place.projection == [ProjectionElem::Deref]
                && dest.projection.is_empty()
                && body.locals[dest.local].ty == body.locals[place.local].ty
            {
                *rvalue = Rvalue::Use(Operand::Copy(place.local.into()));
                changed = true;
            }
            if dest.projection.is_empty() && fixed[dest.local.index()] {
                known[dest.local.index()] = value_of(sigs, body, &fixed, dest.local, rvalue);
            }
        }
        rewrite_terminator(&known, &mut data.terminator, &mut changed);
    }
    body.blocks = blocks;
    // A local read in place of a copy lives as long as the copy did.
    let mut extended = vec![false; known.len()];
    for value in known.iter().flatten() {
        if let Known::Value { local, .. } = value {
            extended[local.index()] = true;
        }
    }
    if extended.contains(&true) {
        for data in body.blocks.values_mut() {
            data.statements.retain(|statement| {
                !matches!(statement.kind, StatementKind::StorageDead(local)
                    if extended[local.index()])
            });
        }
    }
    locals = Locals::of(body);
    // Removing an assignment can leave what it read unread.
    loop {
        let mut removed = false;
        for data in body.blocks.values_mut() {
            let before = data.statements.len();
            data.statements.retain_mut(|statement| {
                let dead = match &statement.kind {
                    StatementKind::Assign(dest, rvalue) => {
                        let index = dest.local.index();
                        dest.projection.is_empty()
                            && dest.local != Body::RETURN
                            && locals.uses[index] == 0
                            && !matches!(rvalue, Rvalue::InlineAsm { .. })
                    }
                    // Only the checks read these.
                    StatementKind::PlaceMention(_) => true,
                    StatementKind::StorageDead(_) => false,
                };
                if dead {
                    visit::statement_places(statement, &mut |place, how| {
                        if how == Use::Write && place.projection.is_empty() {
                            return;
                        }
                        locals.uses[place.local.index()] -= 1;
                        for local in place.index_locals() {
                            locals.uses[local.index()] -= 1;
                        }
                    });
                }
                !dead
            });
            removed |= data.statements.len() != before;
        }
        if !removed {
            break;
        }
        changed = true;
    }
    changed
}

/// What `local`, fixed and assigned `rvalue`, holds, if a use can say so
/// directly.
fn value_of(
    sigs: &Signatures,
    body: &Body,
    fixed: &[bool],
    local: Local,
    rvalue: &Rvalue,
) -> Option<Known> {
    let ty = body.locals[local].ty;
    match rvalue {
        Rvalue::Use(Operand::Const(
            constant @ (Constant::Int { .. }
            | Constant::Bool(_)
            | Constant::Char(_)
            | Constant::Float { .. }
            | Constant::Unit
            | Constant::TyConst { .. }),
        )) => Some(Known::Constant(*constant)),
        Rvalue::Use(operand @ (Operand::Copy(place) | Operand::Move(place)))
            if place.projection.is_empty()
                && fixed[place.local.index()]
                && body.locals[place.local].ty == ty =>
        {
            Some(Known::Value {
                local: place.local,
                moved: matches!(operand, Operand::Move(_)),
            })
        }
        Rvalue::Ref { place, .. } => {
            let rest = match place.projection.split_first() {
                Some((ProjectionElem::Deref, rest)) if fixed[place.local.index()] => rest,
                _ => &place.projection[..],
            };
            let steady = rest
                .iter()
                .all(|elem| matches!(elem, ProjectionElem::Field(_) | ProjectionElem::Downcast(_)));
            (steady && pointee(ty) == Some(body.place_ty(place, sigs)))
                .then(|| Known::Address(place.clone()))
        }
        _ => None,
    }
}

/// `place` with a fixed local replaced by what it holds.
fn rewrite_place(known: &[Option<Known>], place: &mut Place, changed: &mut bool) {
    while let Some(found) = &known[place.local.index()] {
        match found {
            Known::Value { local, .. } => place.local = *local,
            Known::Address(target) if place.projection.first() == Some(&ProjectionElem::Deref) => {
                let rest = &place.projection[1..];
                *place = Place {
                    local: target.local,
                    projection: if rest.is_empty() {
                        target.projection.clone()
                    } else {
                        target.projection.iter().chain(rest).copied().collect()
                    },
                };
            }
            Known::Address(_) | Known::Constant(_) => break,
        }
        *changed = true;
    }
    let index = |local: Local| {
        let mut local = local;
        while let Some(Known::Value { local: from, .. }) = &known[local.index()] {
            local = *from;
        }
        local
    };
    if place.index_locals().any(|local| index(local) != local) {
        place.projection =
            Projection::from_exact_iter(place.projection.iter().map(|&elem| match elem {
                ProjectionElem::Index(local) => ProjectionElem::Index(index(local)),
                elem => elem,
            }));
        *changed = true;
    }
}

fn rewrite_operand(known: &[Option<Known>], operand: &mut Operand, changed: &mut bool) {
    let (Operand::Copy(place) | Operand::Move(place)) = operand else {
        return;
    };
    let mut kept = false;
    while place.projection.is_empty() {
        match &known[place.local.index()] {
            Some(Known::Constant(constant)) => {
                *operand = Operand::Const(*constant);
                *changed = true;
                return;
            }
            Some(Known::Value { local, moved }) => {
                // The original of a copy may be read again.
                kept |= !moved;
                place.local = *local;
                *changed = true;
            }
            _ => break,
        }
    }
    rewrite_place(known, place, changed);
    if kept && let Operand::Move(place) = operand {
        *operand = Operand::Copy(std::mem::replace(place, Body::RETURN.into()));
    }
}

fn rewrite_statement(known: &[Option<Known>], statement: &mut StatementKind, changed: &mut bool) {
    let StatementKind::Assign(dest, rvalue) = statement else {
        return;
    };
    match rvalue {
        Rvalue::Ref { place, .. }
        | Rvalue::Discriminant(place)
        | Rvalue::DiscriminantForDrop(place)
        | Rvalue::Len { place, .. } => rewrite_place(known, place, changed),
        _ => {}
    }
    for operand in rvalue.operands_mut() {
        rewrite_operand(known, operand, changed);
    }
    if !dest.projection.is_empty() {
        rewrite_place(known, dest, changed);
    }
}

fn rewrite_terminator(
    known: &[Option<Known>],
    terminator: &mut crate::Terminator,
    changed: &mut bool,
) {
    for operand in terminator.kind.operands_mut() {
        rewrite_operand(known, operand, changed);
    }
    let target = match &mut terminator.kind {
        TerminatorKind::Call { dest, .. } | TerminatorKind::CallIndirect { dest, .. } => {
            if !dest.projection.is_empty() {
                rewrite_place(known, dest, changed);
            }
            None
        }
        TerminatorKind::Drop { place, .. } => {
            if !place.projection.is_empty() {
                rewrite_place(known, place, changed);
            }
            None
        }
        TerminatorKind::SwitchInt {
            discr: Operand::Const(constant),
            targets,
            otherwise,
            variants: None,
        } => bits(*constant).map(|value| {
            targets
                .iter()
                .find(|(case, _)| *case == value)
                .map_or(*otherwise, |&(_, target)| target)
        }),
        TerminatorKind::Assert {
            cond: Operand::Const(Constant::Bool(value)),
            expected,
            target,
            ..
        } if value == expected => Some(*target),
        _ => None,
    };
    if let Some(target) = target {
        terminator.kind = TerminatorKind::Goto(target);
        terminator.unwind = UnwindAction::Unreachable;
        *changed = true;
    }
}

/// A constant's bits, as a switch compares them.
fn bits(constant: Constant) -> Option<u128> {
    match constant {
        Constant::Int { bits, ty } => {
            (!ty.is_signed() || bits >> (ty.bits() - 1) == 0).then_some(bits)
        }
        Constant::Bool(value) => Some(u128::from(value)),
        Constant::Char(value) => Some(u128::from(u32::from(value))),
        _ => None,
    }
}

/// The value of `rvalue`, if it is known without running the code before.
fn fold(sigs: &Signatures, body: &Body, rvalue: &Rvalue) -> Option<Constant> {
    match rvalue {
        Rvalue::Len { place, .. } => {
            let TyKind::Array(_, len) = body.place_ty(place, sigs).kind() else {
                return None;
            };
            let constant = Constant::of_ty_const(len, Ty::int(flux_ty::IntTy::Usize));
            constant.int_bits().map(|_| constant)
        }
        Rvalue::UnaryOp(UnOp::Not, Operand::Const(Constant::Bool(value))) => {
            Some(Constant::Bool(!value))
        }
        Rvalue::BinaryOp(op, Operand::Const(left), Operand::Const(right)) => {
            let order = match (*left, *right) {
                (Constant::Int { bits: l, ty }, Constant::Int { bits: r, ty: other })
                    if ty == other =>
                {
                    if ty.is_signed() {
                        // Compared with the sign bit in the top position.
                        let shift = 128 - ty.bits();
                        ((l << shift) as i128).cmp(&((r << shift) as i128))
                    } else {
                        l.cmp(&r)
                    }
                }
                (Constant::Bool(l), Constant::Bool(r)) => l.cmp(&r),
                _ => return None,
            };
            let value = match op {
                BinOp::Eq => order.is_eq(),
                BinOp::Ne => order.is_ne(),
                BinOp::Lt => order.is_lt(),
                BinOp::Le => order.is_le(),
                BinOp::Gt => order.is_gt(),
                BinOp::Ge => order.is_ge(),
                _ => return None,
            };
            Some(Constant::Bool(value))
        }
        _ => None,
    }
}

/// Appends each block that only one jump reaches to the block that jumps.
fn merge_blocks(body: &mut Body) {
    let count = body.blocks.len();
    let mut incoming = vec![0u32; count];
    incoming[Body::entry().index()] = 1;
    let mut reached = vec![false; count];
    let mut pending = vec![Body::entry()];
    while let Some(block) = pending.pop() {
        if std::mem::replace(&mut reached[block.index()], true) {
            continue;
        }
        for next in body.blocks[block].terminator.successors() {
            incoming[next.index()] += 1;
            pending.push(next);
        }
    }
    for index in 0..count {
        if !reached[index] {
            continue;
        }
        let block = BasicBlock::from_raw(index as u32);
        while let TerminatorKind::Goto(next) = body.blocks[block].terminator.kind {
            if next == block || incoming[next.index()] != 1 {
                break;
            }
            let data = &mut body.blocks[next];
            let mut statements = std::mem::take(&mut data.statements);
            let terminator = std::mem::replace(
                &mut data.terminator,
                crate::Terminator {
                    kind: TerminatorKind::Unreachable,
                    unwind: UnwindAction::Unreachable,
                    range: TextRange::default(),
                },
            );
            let data = &mut body.blocks[block];
            if data.statements.is_empty() {
                data.statements = statements;
            } else {
                data.statements.append(&mut statements);
            }
            data.terminator = terminator;
            if let Some(span) = body.fn_spans.remove(&next) {
                body.fn_spans.insert(block, span);
            }
            reached[next.index()] = false;
        }
    }
}

/// Removes the locals nothing names, whose types would be substituted and
/// laid out for every instance.
pub(crate) fn remove_unused_locals(body: &mut Body) {
    let mut used = vec![false; body.locals.len()];
    used[..=body.param_count].fill(true);
    let visit = &mut |place: &mut Place, _| {
        used[place.local.index()] = true;
        for local in place.index_locals() {
            used[local.index()] = true;
        }
    };
    for data in body.blocks.values_mut() {
        for statement in &mut data.statements {
            visit::statement_places(statement, visit);
        }
        visit::terminator_places(&mut data.terminator, visit);
    }
    if used.iter().all(|&used| used) {
        return;
    }
    let mut names = vec![Body::RETURN; used.len()];
    let locals = std::mem::take(&mut body.locals);
    for (index, local) in locals.into_values().enumerate() {
        if used[index] {
            names[index] = body.locals.alloc(local);
        }
    }
    for data in body.blocks.values_mut() {
        data.statements.retain(|statement| {
            !matches!(statement.kind, StatementKind::StorageDead(local) if !used[local.index()])
        });
        visit::rename_locals(data, &|local| names[local.index()]);
    }
}

/// Whether a local of kind `kind` is one a source pattern or the compiler
/// named for its checks only.
pub(crate) fn inlined_kind(kind: LocalKind) -> LocalKind {
    match kind {
        LocalKind::Static(id) => LocalKind::Static(id),
        LocalKind::Return
        | LocalKind::Param
        | LocalKind::User { .. }
        | LocalKind::Temp
        | LocalKind::Overloaded { .. } => LocalKind::Temp,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BasicBlockData, LocalDecl, Statement, Terminator};
    use flux_ty::{IntTy, Mutability};

    fn u32_constant(bits: u128) -> Operand {
        Operand::Const(Constant::Int {
            bits,
            ty: IntTy::U32,
        })
    }

    struct Builder(Body);

    impl Builder {
        /// A body returning a `u32` that takes `params`.
        fn new(params: &[Ty]) -> Builder {
            let mut body = Body::empty(None);
            let mut local = |ty, kind| body.locals.alloc(LocalDecl { ty, kind });
            local(Ty::int(IntTy::U32), LocalKind::Return);
            for &ty in params {
                local(ty, LocalKind::Param);
            }
            body.param_count = params.len();
            Builder(body)
        }

        fn temp(&mut self, ty: Ty) -> Local {
            self.0.locals.alloc(LocalDecl {
                ty,
                kind: LocalKind::Temp,
            })
        }

        fn block(&mut self, assigned: Vec<(Place, Rvalue)>, kind: TerminatorKind) {
            let range = TextRange::default();
            self.0.blocks.alloc(BasicBlockData {
                statements: (assigned.into_iter())
                    .map(|(dest, value)| Statement {
                        kind: StatementKind::Assign(dest, value),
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

        fn simplified(mut self) -> Body {
            simplify(&Signatures::default(), &mut self.0);
            self.0
        }
    }

    fn assigned(body: &Body, block: u32) -> Vec<(Place, Rvalue)> {
        (body.blocks[BasicBlock::from_raw(block)].statements.iter())
            .filter_map(|statement| match &statement.kind {
                StatementKind::Assign(dest, value) => Some((dest.clone(), value.clone())),
                _ => None,
            })
            .collect()
    }

    fn goto(block: u32) -> TerminatorKind {
        TerminatorKind::Goto(BasicBlock::from_raw(block))
    }

    #[test]
    fn a_reference_to_a_local_is_read_directly() {
        let int = Ty::int(IntTy::U32);
        let mut b = Builder::new(&[int]);
        let param = Local::from_raw(1);
        let reference = b.temp(Ty::new(TyKind::Ref(Mutability::Not, int)));
        let copy = b.temp(int);
        let borrow = Rvalue::Ref {
            raw: false,
            mutability: Mutability::Not,
            place: param.into(),
            two_phase: false,
        };
        b.block(vec![(reference.into(), borrow)], goto(1));
        let through = Operand::Copy(Place::from(reference).deref());
        b.block(
            vec![
                (copy.into(), Rvalue::Use(through)),
                (Body::RETURN.into(), Rvalue::Use(Operand::Move(copy.into()))),
            ],
            TerminatorKind::Return,
        );
        let body = b.simplified();
        assert_eq!(body.blocks.len(), 1);
        assert_eq!(
            assigned(&body, 0),
            [(
                Body::RETURN.into(),
                Rvalue::Use(Operand::Copy(param.into()))
            )]
        );
    }

    /// `slot` is assigned once, but a round of the loop that skips the
    /// assignment reads the value of an earlier round.
    #[test]
    fn a_value_carried_around_a_loop_is_kept() {
        let (int, boolean) = (Ty::int(IntTy::U32), Ty::BOOL);
        let mut b = Builder::new(&[int, boolean]);
        let (param, condition) = (Local::from_raw(1), Local::from_raw(2));
        let (value, slot) = (b.temp(int), b.temp(int));
        let read = |local: Local| Operand::Copy(local.into());
        let switch = |zero, otherwise| TerminatorKind::SwitchInt {
            discr: read(condition),
            targets: vec![(0, BasicBlock::from_raw(zero))],
            otherwise: BasicBlock::from_raw(otherwise),
            variants: None,
        };
        b.block(vec![], goto(1));
        let next = Rvalue::BinaryOp(BinOp::Add, read(param), read(Body::RETURN));
        b.block(vec![(value.into(), next)], switch(3, 2));
        b.block(vec![(slot.into(), Rvalue::Use(read(value)))], goto(3));
        b.block(
            vec![(Body::RETURN.into(), Rvalue::Use(read(slot)))],
            switch(1, 4),
        );
        b.block(vec![], TerminatorKind::Return);
        let body = b.simplified();
        assert_eq!(
            assigned(&body, 3),
            [(Body::RETURN.into(), Rvalue::Use(read(slot)))]
        );
    }

    #[test]
    fn tests_of_constants_take_their_branch() {
        let (int, boolean) = (Ty::int(IntTy::U32), Ty::BOOL);
        let mut b = Builder::new(&[]);
        let (size, zero) = (b.temp(int), b.temp(boolean));
        let test = Rvalue::BinaryOp(BinOp::Eq, Operand::Move(size.into()), u32_constant(0));
        b.block(
            vec![
                (size.into(), Rvalue::Use(u32_constant(8))),
                (zero.into(), test),
            ],
            TerminatorKind::SwitchInt {
                discr: Operand::Move(zero.into()),
                targets: vec![(0, BasicBlock::from_raw(2))],
                otherwise: BasicBlock::from_raw(1),
                variants: None,
            },
        );
        let result = |bits| vec![(Body::RETURN.into(), Rvalue::Use(u32_constant(bits)))];
        b.block(result(1), TerminatorKind::Return);
        b.block(result(2), TerminatorKind::Return);
        let body = b.simplified();
        assert_eq!(body.blocks.len(), 1);
        assert_eq!(assigned(&body, 0), result(2));
    }

    /// Dropping or borrowing the copy may change it, not the original.
    #[test]
    fn a_copy_that_changes_stays_apart() {
        let int = Ty::int(IntTy::U32);
        let mut b = Builder::new(&[int]);
        let param = Local::from_raw(1);
        let (copy, pointer) = (b.temp(int), b.temp(Ty::raw_ptr(Mutability::Mut, int)));
        let borrow = Rvalue::Ref {
            raw: true,
            mutability: Mutability::Mut,
            place: copy.into(),
            two_phase: false,
        };
        let sum = Rvalue::BinaryOp(
            BinOp::Add,
            Operand::Copy(copy.into()),
            Operand::Copy(param.into()),
        );
        b.block(
            vec![
                (copy.into(), Rvalue::Use(Operand::Copy(param.into()))),
                (pointer.into(), borrow),
                (Place::from(pointer).deref(), Rvalue::Use(u32_constant(7))),
                (Body::RETURN.into(), sum.clone()),
            ],
            TerminatorKind::Return,
        );
        let body = b.simplified();
        assert_eq!(
            assigned(&body, 0),
            [
                (copy.into(), Rvalue::Use(Operand::Copy(param.into()))),
                (copy.into(), Rvalue::Use(u32_constant(7))),
                (Body::RETURN.into(), sum),
            ]
        );
    }

    #[test]
    fn dominators_of_a_loop_with_a_branch() {
        let mut b = Builder::new(&[Ty::BOOL]);
        let switch = |zero, otherwise| TerminatorKind::SwitchInt {
            discr: Operand::Copy(Local::from_raw(1).into()),
            targets: vec![(0, BasicBlock::from_raw(zero))],
            otherwise: BasicBlock::from_raw(otherwise),
            variants: None,
        };
        b.block(vec![], goto(1));
        b.block(vec![], switch(3, 2));
        b.block(vec![], goto(3));
        b.block(vec![], switch(1, 4));
        b.block(vec![], TerminatorKind::Return);
        b.block(vec![], goto(4));
        let dominators = Dominators::of(&b.0);
        let dominates = |above, below| {
            dominators.dominates(BasicBlock::from_raw(above), BasicBlock::from_raw(below))
        };
        assert!(dominates(0, 4) && dominates(1, 3) && dominates(3, 4) && dominates(2, 2));
        assert!(!dominates(2, 3) && !dominates(3, 1) && !dominates(4, 3));
        // Nothing runs the last block.
        assert!(dominates(2, 5) && !dominates(5, 4));
    }
}
