//! Match guard write, borrow, and move conflict checking.

use super::*;

impl Builder<'_> {
    /// Reports what the code of a `match`'s guards writes of the places its
    /// patterns test or bind. As in rustc, a guard sees a place bound by value
    /// through a shared reference, and may not replace a place tested, which
    /// later tests and bindings rely on. What it does before leaving for
    /// elsewhere (`return`) is not restricted.
    pub(super) fn check_guards(&mut self, guards: &[GuardCode], tested: &[Place]) {
        // With a place behind a pointer, the pointer is not replaced either.
        let prefixes = |place: &Place| -> Vec<Place> {
            let derefs = place.projection.iter().enumerate();
            derefs
                .filter(|(_, e)| matches!(e, ProjectionElem::Deref | ProjectionElem::BoxDeref))
                .map(|(i, _)| Place {
                    local: place.local,
                    projection: place.projection.prefix(i),
                })
                .collect()
        };
        let mut kept: Vec<Place> = tested.to_vec();
        let values = guards.iter().flat_map(|g| g.values.iter().map(|(p, _)| p));
        for place in tested.iter().chain(values) {
            kept.extend(prefixes(place));
        }
        let mut found = Vec::new();
        for guard in guards {
            for (write, place, range) in self.guard_writes_of(guard) {
                let start = match write {
                    GuardWrite::Assign => "assign to",
                    GuardWrite::Borrow => "borrow",
                    GuardWrite::Move => "move out of",
                };
                let immutable = match write {
                    GuardWrite::Assign => ", as it is immutable for the pattern guard",
                    GuardWrite::Borrow => " as mutable, as it is immutable for the pattern guard",
                    GuardWrite::Move => " in pattern guard",
                };
                // Through the binding itself, whatever it is kept in.
                let binding = guard
                    .values
                    .iter()
                    .find_map(|(value, name)| {
                        let within = value.local == place.local
                            && place.projection.starts_with(&value.projection);
                        within.then_some(((*name)?, value.projection.len()))
                    })
                    .or_else(|| match self.locals[place.local].kind {
                        LocalKind::User { name, .. } if guard.fixed.contains(&place.local) => {
                            Some((name, 0))
                        }
                        _ => None,
                    });
                if let Some((name, len)) = binding {
                    let blocked = match write {
                        GuardWrite::Move => {
                            !place.projection[len..].contains(&ProjectionElem::Deref)
                        }
                        GuardWrite::Assign | GuardWrite::Borrow => {
                            !self.through_pointer(&place, len)
                        }
                    };
                    if blocked {
                        let star = match place.projection.get(len) {
                            Some(ProjectionElem::Deref | ProjectionElem::BoxDeref)
                                if write != GuardWrite::Move =>
                            {
                                "*"
                            }
                            _ => "",
                        };
                        let message = format!("cannot {start} `{star}{name}`{immutable}");
                        if !self.errors.iter().any(|e| e.range == range) {
                            self.errors.push(flux_hir::Diagnostic::new(range, message));
                        }
                    }
                    continue;
                }
                let words = if (guard.values.iter())
                    .any(|(value, _)| self.guard_conflict(write, &place, value, true))
                {
                    match write {
                        GuardWrite::Assign => ("assign to", "because it is borrowed"),
                        GuardWrite::Borrow => (
                            "borrow",
                            "as mutable because it is also borrowed as immutable",
                        ),
                        GuardWrite::Move => ("move out of", "because it is borrowed"),
                    }
                } else if write != GuardWrite::Move
                    && (kept.iter()).any(|kept| self.guard_conflict(write, &place, kept, false))
                {
                    match write {
                        GuardWrite::Assign => ("assign", "in match guard"),
                        GuardWrite::Borrow => ("mutably borrow", "in match guard"),
                        GuardWrite::Move => unreachable!(),
                    }
                } else {
                    continue;
                };
                found.push((range, words.0, place, words.1));
            }
        }
        // An or-pattern's alternatives each have a copy of the guard.
        for write in found {
            if !self.guard_writes.contains(&write) {
                self.guard_writes.push(write);
            }
        }
    }

    /// If `expr` reads a place rooted at a deferred by-value pattern guard
    /// binding without crossing a non-`Box` reference dereference, returns that
    /// binding so moving out of it is rejected with E0507.
    pub(super) fn guard_move_binding(&self, mut expr: ExprId, moved: &Place) -> Option<BindingId> {
        loop {
            match self.body.exprs[expr] {
                Expr::Path(Res::Local(binding)) => {
                    let guard_place = self.guard_places.get(binding)?;
                    if moved.local == guard_place.local
                        && moved.projection.starts_with(&guard_place.projection)
                        && !moved.projection[guard_place.projection.len()..]
                            .contains(&ProjectionElem::Deref)
                    {
                        return Some(binding);
                    }
                    return None;
                }
                Expr::Field { .. } | Expr::Unary { .. }
                    if self.types.overloaded_derefs.get(expr).is_some() =>
                {
                    return None;
                }
                Expr::Field { expr: base, .. } | Expr::Index { base, .. } => expr = base,
                Expr::Unary {
                    op: UnaryOp::Deref,
                    operand,
                } => expr = operand,
                _ => return None,
            }
        }
    }

    /// The writes in a guard's code after which it may still hold, plus any
    /// moves out of pattern bindings anywhere in the guard.
    pub(super) fn guard_writes_of(&self, guard: &GuardCode) -> Vec<(GuardWrite, Place, TextRange)> {
        let blocks: Vec<usize> = std::iter::once(guard.entry.index())
            .chain(guard.blocks.clone().filter(|&b| b != guard.entry.index()))
            .collect();
        let mut reaches = rustc_hash::FxHashSet::default();
        reaches.insert(guard.pass.index());
        loop {
            let before = reaches.len();
            for &block in blocks.iter().rev() {
                if let Some(terminator) = &self.blocks[block].1
                    && (terminator.kind.successors()).any(|next| reaches.contains(&next.index()))
                {
                    reaches.insert(block);
                }
            }
            if reaches.len() == before {
                break;
            }
        }
        let mut writes = Vec::new();
        for block in blocks {
            let can_pass = reaches.contains(&block);
            let (statements, terminator) = &self.blocks[block];
            let from = if block == guard.entry.index() {
                guard.from
            } else {
                0
            };
            for statement in &statements[from..] {
                let StatementKind::Assign(dest, value) = &statement.kind else {
                    continue;
                };
                for operand in value.operands() {
                    if let Operand::Move(moved) = operand {
                        writes.push((GuardWrite::Move, moved.clone(), statement.range));
                    }
                }
                if !can_pass {
                    continue;
                }
                if let Rvalue::Ref {
                    mutability: Mutability::Mut,
                    place,
                    ..
                } = value
                {
                    writes.push((GuardWrite::Borrow, place.clone(), statement.range));
                }
                writes.push((GuardWrite::Assign, dest.clone(), statement.range));
            }
            if let Some(terminator) = terminator {
                for operand in terminator.kind.operands() {
                    if let Operand::Move(moved) = operand {
                        writes.push((GuardWrite::Move, moved.clone(), terminator.range));
                    }
                }
                if can_pass
                    && let TerminatorKind::Call { dest, .. }
                    | TerminatorKind::CallIndirect { dest, .. } = &terminator.kind
                {
                    writes.push((GuardWrite::Assign, dest.clone(), terminator.range));
                }
            }
        }
        writes
    }

    /// Whether `place`, after its first `len` projections, goes through a
    /// pointer that does not own or exclusively borrow what it points to.
    pub(super) fn through_pointer(&self, place: &Place, len: usize) -> bool {
        (len..place.projection.len()).any(|i| {
            let base = Place {
                local: place.local,
                projection: place.projection.prefix(i),
            };
            place.projection[i] == ProjectionElem::Deref
                && !matches!(self.place_ty(&base).kind(), TyKind::Ref(Mutability::Mut, _))
        })
    }

    /// Whether writing `written` changes `kept`: for a place bound by value
    /// (`deep`) any part of it, else only the place as a whole.
    pub(super) fn guard_conflict(
        &self,
        write: GuardWrite,
        written: &Place,
        kept: &Place,
        deep: bool,
    ) -> bool {
        use ProjectionElem::{ConstantIndex, Field};
        if written.local != kept.local {
            return false;
        }
        let mut ty = PlaceTy::from(self.locals[written.local].ty);
        for (i, (&a, &b)) in written.projection.iter().zip(&kept.projection).enumerate() {
            match (a, b) {
                (Field(a), Field(b)) if a != b => {
                    let is_union = matches!(
                        self.normalize(ty.ty).kind(),
                        TyKind::Adt(adt, _) if self.items.structs[adt.strukt].is_union
                    );
                    if !is_union {
                        return false;
                    }
                    // Sibling fields of a union share storage and overlap unless
                    // either path crosses a pointer indirection after the union.
                    return match write {
                        GuardWrite::Assign => {
                            !written.projection[i..].contains(&ProjectionElem::Deref)
                                && !kept.projection[i..].contains(&ProjectionElem::Deref)
                        }
                        GuardWrite::Borrow | GuardWrite::Move => {
                            !self.through_pointer(written, i) && !self.through_pointer(kept, i)
                        }
                    };
                }
                (
                    ConstantIndex {
                        offset: a,
                        from_end: false,
                        ..
                    },
                    ConstantIndex {
                        offset: b,
                        from_end: false,
                        ..
                    },
                ) if a != b => {
                    return false;
                }
                _ if a != b => break,
                _ => {}
            }
            ty = ty.project(a, &self.typed.sigs);
        }
        let (written_len, kept_len) = (written.projection.len(), kept.projection.len());
        if written_len > kept_len {
            return deep && !self.through_pointer(written, kept_len);
        }
        match write {
            // Replacing a reference changes nothing it points to.
            GuardWrite::Assign => !kept.projection[written_len..].contains(&ProjectionElem::Deref),
            GuardWrite::Borrow | GuardWrite::Move => !self.through_pointer(kept, written_len),
        }
    }
}
