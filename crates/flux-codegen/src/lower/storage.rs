//! Stack slot coalescing, in-place aggregate placement and return-slot analysis.

use super::*;

/// Where locals of memory types are stored, from [`memory_storage`].
pub(super) struct MemoryStorage {
    pub(super) acyclic: bool,
    pub(super) borrowed: Vec<bool>,
    pub(super) definitions: Vec<usize>,
    pub(super) uses: Vec<usize>,
    pub(super) table_constants: FxHashMap<Local, Constant>,
    /// The local whose storage each local shares.
    pub(super) roots: Vec<usize>,
    /// Locals stored inside the aggregate they are an operand of: the
    /// local, the aggregate's local and the operand's index in it.
    pub(super) fields: Vec<(usize, usize, FieldOf)>,
}

/// Which field of an aggregate an operand becomes.
#[derive(Clone, Copy)]
pub(super) enum FieldOf {
    /// Field `field` of variant `variant` (0 for a struct, tuple or closure).
    Field { variant: u32, field: u32 },
    /// Element `index` of an array of `elem`s.
    Element { elem: Ty, index: u64 },
}

/// Coalesce an aggregate temporary with its sole consumer only when neither
/// storage address escapes and both locals have one definition. Cyclic bodies
/// keep separate slots because a later iteration can overlap their lifetimes.
/// The same holds for a temporary moved whole into an aggregate built in
/// memory: it is stored where that field is, so it is built there.
pub(super) fn memory_storage(body: &Body, sigs: &Signatures) -> MemoryStorage {
    let count = body.locals.len();
    let mut borrowed = vec![false; count];
    // Whether every borrow is a shared one of an array element.
    let mut shared_only = vec![true; count];
    let mut definitions = vec![0; count];
    let mut uses = vec![0; count];
    let mut copies = Vec::new();
    let mut operands = Vec::new();
    let mut table_constants = FxHashMap::default();
    for param in body.params() {
        definitions[param.index()] += 1;
    }
    let write = |place: &Place, definitions: &mut [usize], uses: &mut [usize]| {
        if place.projection.is_empty() {
            definitions[place.local.index()] += 1;
        } else {
            uses[place.local.index()] += 1;
        }
    };
    let operand = |operand: &Operand, uses: &mut [usize]| {
        if let Operand::Copy(place) | Operand::Move(place) = operand {
            uses[place.local.index()] += 1;
        }
    };
    let mut incoming = vec![0; body.blocks.len()];
    for block in body.blocks.values() {
        for next in block.terminator.successors() {
            incoming[next.index()] += 1;
        }
        for statement in &block.statements {
            if let StatementKind::Assign(dest, value) = &statement.kind {
                write(dest, &mut definitions, &mut uses);
                for op in value.operands() {
                    operand(op, &mut uses);
                }
                match value {
                    Rvalue::Use(Operand::Const(constant @ Constant::Item { ty, .. }))
                        if dest.projection.is_empty()
                            && dest.local != Body::RETURN
                            && matches!(ty.kind(), TyKind::Array(..)) =>
                    {
                        table_constants.insert(dest.local, *constant);
                    }
                    Rvalue::Ref {
                        place,
                        raw,
                        mutability,
                        ..
                    } => {
                        uses[place.local.index()] += 1;
                        if !place.has_deref() {
                            borrowed[place.local.index()] = true;
                            let element =
                                !raw && *mutability == Mutability::Not && is_element(place);
                            shared_only[place.local.index()] &= element;
                        }
                    }
                    Rvalue::Discriminant(place)
                    | Rvalue::DiscriminantForDrop(place)
                    | Rvalue::Len { place, .. } => uses[place.local.index()] += 1,
                    Rvalue::Use(Operand::Copy(src) | Operand::Move(src))
                        if dest.projection.is_empty()
                            && src.projection.is_empty()
                            && body.locals[dest.local].ty == body.locals[src.local].ty
                            && is_memory(sigs, body.locals[src.local].ty) =>
                    {
                        copies.push((src.local.index(), dest.local.index()))
                    }
                    Rvalue::Aggregate(kind, ops)
                        if dest.projection.is_empty()
                            && is_memory(sigs, body.locals[dest.local].ty) =>
                    {
                        // Materialize wide elements of long lists as they
                        // are produced. Delaying all their stores can keep
                        // many SSA leaves live across each enum's tag switch.
                        let long_array = matches!(kind, AggregateKind::Array(_)) && ops.len() >= 32;
                        for (i, op) in ops.iter().enumerate() {
                            let (Operand::Copy(src) | Operand::Move(src)) = op else {
                                continue;
                            };
                            let ty = body.locals[src.local].ty;
                            if !src.projection.is_empty()
                                || src.local == dest.local
                                || !(is_memory(sigs, ty) || long_array && leaf_count(sigs, ty) > 1)
                            {
                                continue;
                            }
                            let field = match *kind {
                                AggregateKind::Union(..) => continue,
                                AggregateKind::Array(elem) => FieldOf::Element {
                                    elem,
                                    index: i as u64,
                                },
                                AggregateKind::Variant(_, variant) => FieldOf::Field {
                                    variant,
                                    field: i as u32,
                                },
                                AggregateKind::Tuple
                                | AggregateKind::Struct(_)
                                | AggregateKind::Closure => FieldOf::Field {
                                    variant: 0,
                                    field: i as u32,
                                },
                            };
                            operands.push((src.local.index(), dest.local.index(), field));
                        }
                    }
                    _ => {}
                }
            }
        }
        for op in block.terminator.kind.operands() {
            operand(op, &mut uses);
        }
        match &block.terminator.kind {
            TerminatorKind::Call { dest, .. } | TerminatorKind::CallIndirect { dest, .. } => {
                write(dest, &mut definitions, &mut uses)
            }
            TerminatorKind::Drop { place, .. } => uses[place.local.index()] += 1,
            TerminatorKind::Return => uses[Body::RETURN.index()] += 1,
            _ => {}
        }
    }
    table_constants
        .retain(|local, _| definitions[local.index()] == 1 && shared_only[local.index()]);
    if !table_constants.is_empty() {
        // Array constants are values, so any write or whole-value use needs
        // its own storage. Reads of their elements can use read-only data
        // directly.
        for block in body.blocks.values() {
            for statement in &block.statements {
                if let StatementKind::Assign(dest, value) = &statement.kind {
                    if !dest.projection.is_empty() {
                        table_constants.remove(&dest.local);
                    }
                    for operand in value.operands() {
                        reject_table_address(operand, &mut table_constants);
                    }
                }
            }
            if let TerminatorKind::Call { dest, .. } | TerminatorKind::CallIndirect { dest, .. } =
                &block.terminator.kind
                && !dest.projection.is_empty()
            {
                table_constants.remove(&dest.local);
            }
            if let TerminatorKind::Drop { place, .. } = &block.terminator.kind {
                table_constants.remove(&place.local);
            }
            for operand in block.terminator.kind.operands() {
                reject_table_address(operand, &mut table_constants);
            }
        }
    }
    // A branch can construct a field in the return slot even when other
    // branches also define the return value. A call whose sole continuation
    // immediately constructs the return aggregate leaves no intervening
    // access to that slot.
    let mut return_call_results = FxHashSet::default();
    if definitions[Body::RETURN.index()] > 1
        && is_memory(sigs, body.locals[Body::RETURN].ty)
        && !body.has_unwind()
    {
        for block in body.blocks.values() {
            let TerminatorKind::Call {
                args,
                dest,
                target: Some(target),
                ..
            } = &block.terminator.kind
            else {
                continue;
            };
            if !dest.projection.is_empty()
                || incoming[target.index()] != 1
                || args.iter().any(|arg| {
                    matches!(arg, Operand::Move(place) | Operand::Copy(place)
                        if place.local == Body::RETURN)
                })
            {
                continue;
            }
            if let Some(statement) = body.blocks[*target].statements.first()
                && let StatementKind::Assign(result, Rvalue::Aggregate(_, fields)) = &statement.kind
                && result.local == Body::RETURN
                && result.projection.is_empty()
                && fields
                    .iter()
                    .any(|field| matches!(field, Operand::Move(place) if place == dest))
                && !fields.iter().any(|field| {
                    matches!(field, Operand::Move(place) | Operand::Copy(place)
                        if place.local == Body::RETURN)
                })
            {
                return_call_results.insert(dest.local.index());
            }
        }
    }
    // Kahn's algorithm also detects loops outside the entry component.
    let mut queue: Vec<_> = incoming
        .iter()
        .enumerate()
        .filter_map(|(i, &n)| (n == 0).then_some(i))
        .collect();
    let mut next = 0;
    while next < queue.len() {
        let block = flux_mir::BasicBlock::from_raw(queue[next] as u32);
        next += 1;
        for successor in body.blocks[block].terminator.successors() {
            incoming[successor.index()] -= 1;
            if incoming[successor.index()] == 0 {
                queue.push(successor.index());
            }
        }
    }
    let mut roots: Vec<_> = (0..count).collect();
    pub(super) fn root(mut local: usize, roots: &mut [usize]) -> usize {
        let mut representative = local;
        while roots[representative] != representative {
            representative = roots[representative];
        }
        while roots[local] != local {
            let next = roots[local];
            roots[local] = representative;
            local = next;
        }
        representative
    }
    let acyclic = queue.len() == body.blocks.len();
    if acyclic {
        for (src, dest) in copies {
            if uses[src] == 1
                && definitions[src] == 1
                && definitions[dest] == 1
                && !borrowed[src]
                && !borrowed[dest]
            {
                let source = root(src, &mut roots);
                let destination = root(dest, &mut roots);
                if source != destination {
                    roots[source] = destination;
                }
            }
        }
    }
    for local in 0..count {
        roots[local] = root(local, &mut roots);
    }
    // A temporary's only use builds the aggregate, after it is defined,
    // and the aggregate's local is defined there alone, so their bytes
    // are never live at once. Each is the last of its copy chain.
    let mut fields = Vec::new();
    if acyclic {
        for (src, dest, field) in operands {
            if uses[src] == 1
                && definitions[src] == 1
                && (definitions[dest] == 1
                    || dest == Body::RETURN.index() && return_call_results.contains(&src))
                && !borrowed[src]
                && !borrowed[dest]
                && src != Body::RETURN.index()
                && roots[src] == src
                && roots[dest] != src
            {
                fields.push((src, dest, field));
            }
        }
    }
    MemoryStorage {
        acyclic,
        borrowed,
        definitions,
        uses,
        table_constants,
        roots,
        fields,
    }
}

/// Whether `place` is an array's element, or part of one.
pub(super) fn is_element(place: &Place) -> bool {
    matches!(
        place.projection.first(),
        Some(ProjectionElem::Index(_) | ProjectionElem::ConstantIndex { .. })
    )
}

pub(super) fn reject_table_address(operand: &Operand, candidates: &mut FxHashMap<Local, Constant>) {
    match operand {
        Operand::Copy(place) if is_element(place) => {}
        Operand::Copy(place) | Operand::Move(place) => {
            candidates.remove(&place.local);
        }
        Operand::Const(_) => {}
    }
}

/// A straight-line copy-out wrapper may read its incoming memory argument
/// directly when its temporary aliases all share one slot and the only
/// external effect is the final overlap-safe move.
pub(super) fn forwarded_write_parameter(
    body: &Body,
    sigs: &Signatures,
    roots: &[usize],
) -> Option<Local> {
    if body.param_count != 2 || body.locals[Body::RETURN].ty != Ty::UNIT || body.blocks.len() > 8 {
        return None;
    }
    let mut origins: SmallVec<[Option<Local>; 8]> = body
        .locals
        .iter()
        .map(|(local, _)| body.is_param(local).then_some(local))
        .collect();
    let mut result = None;
    let mut block = flux_mir::BasicBlock::from_raw(0);
    for _ in 0..body.blocks.len() {
        let data = &body.blocks[block];
        if data.terminator.unwind != flux_mir::UnwindAction::Unreachable {
            return None;
        }
        for statement in &data.statements {
            match &statement.kind {
                StatementKind::StorageDead(local) => origins[local.index()] = None,
                StatementKind::Assign(dest, Rvalue::Use(Operand::Const(Constant::Unit)))
                    if dest.local == Body::RETURN && dest.projection.is_empty() => {}
                StatementKind::Assign(
                    dest,
                    Rvalue::Use(Operand::Move(src) | Operand::Copy(src)),
                ) if result.is_none() && src.projection.is_empty() => {
                    let origin = origins[src.local.index()]?;
                    let ty = body.locals[origin].ty;
                    if dest.projection.is_empty() {
                        if body.is_param(dest.local) || dest.local == Body::RETURN {
                            return None;
                        }
                        if is_memory(sigs, ty) && roots[dest.local.index()] != roots[origin.index()]
                        {
                            return None;
                        }
                        origins[dest.local.index()] = Some(origin);
                    } else {
                        let pointer = origins[dest.local.index()]?;
                        if pointer == origin
                            || !matches!(body.locals[pointer].ty.kind(), TyKind::RawPtr(..))
                            || dest.projection.len() != 1
                            || dest.projection.first() != Some(&ProjectionElem::Deref)
                            || !is_memory(sigs, ty)
                        {
                            return None;
                        }
                        result = Some(origin);
                    }
                }
                _ => return None,
            }
        }
        match data.terminator.kind {
            TerminatorKind::Goto(next) => block = next,
            TerminatorKind::Return => return result,
            _ => return None,
        }
    }
    None
}

/// The storage of a body's locals, while [`Lower::body`] assigns it.
pub(super) struct Storage {
    pub(super) types: Vec<Ty>,
    pub(super) roots: Vec<usize>,
    pub(super) placed: Vec<Option<(usize, FieldOf)>>,
    pub(super) addresses: Vec<Option<Value>>,
}

/// Checks whether any path to a call took the address of its result
/// local since the last end of that local's storage lifetime.
pub(super) fn result_slot_is_fresh(
    body: &Body,
    predecessors: &[Vec<flux_mir::BasicBlock>],
    call: flux_mir::BasicBlock,
    local: Local,
    visited: &mut [Option<flux_mir::BasicBlock>],
    budget: &mut usize,
) -> bool {
    let mut pending = vec![call];
    while let Some(block) = pending.pop() {
        // Each call block has its own mark, so searches can reuse this array.
        if visited[block.index()].replace(call) == Some(call) {
            // A single assignment in the source can replace an earlier
            // iteration's value. Keep it intact if the call unwinds.
            if block == call && matches!(body.locals[local].kind, flux_mir::LocalKind::User { .. })
            {
                return false;
            }
            continue;
        }
        let statements = &body.blocks[block].statements;
        let incoming = &predecessors[block.index()];
        let Some(remaining) = budget.checked_sub(1 + statements.len() + incoming.len()) else {
            *budget = 0;
            return false;
        };
        *budget = remaining;
        let mut lifetime_ended = false;
        for statement in statements.iter().rev() {
            match &statement.kind {
                StatementKind::StorageDead(dead) if *dead == local => {
                    lifetime_ended = true;
                    break;
                }
                StatementKind::Assign(_, Rvalue::Ref { place, .. })
                    if place.local == local && !place.has_deref() =>
                {
                    return false;
                }
                _ => {}
            }
        }
        if !lifetime_ended {
            pending.extend_from_slice(incoming);
        }
    }
    true
}

impl Lower<'_, '_, '_> {
    /// Permits a Rust call to write into a local that is borrowed
    /// only after the call. The ordinary lowering checks its arguments before
    /// passing the slot to the callee. Parameters already count as definitions.
    /// If the call unwinds, no cleanup reads its unfinished result.
    pub(super) fn allow_fresh_return_slots(&mut self, borrowed: &[bool], definitions: &[usize]) {
        if !borrowed.iter().any(|&borrowed| borrowed) {
            return;
        }
        let body = self.body;
        let mut flow = None;
        for (block, data) in body.blocks.iter() {
            let TerminatorKind::Call {
                func,
                dest,
                target: Some(_),
                ..
            } = &data.terminator.kind
            else {
                continue;
            };
            let index = dest.local.index();
            if !dest.projection.is_empty()
                || !borrowed[index]
                || definitions[index] != 1
                || !matches!(
                    body.locals[dest.local].kind,
                    flux_mir::LocalKind::Temp | flux_mir::LocalKind::User { .. }
                )
                || self.ctx.hir.items.functions[*func].abi.is_c()
                || !is_memory(self.sigs, body.locals[dest.local].ty)
            {
                continue;
            }
            let (predecessors, visited, budget) = flow.get_or_insert_with(|| {
                let mut predecessors = vec![Vec::new(); body.blocks.len()];
                let mut work = body.blocks.len();
                for (block, data) in body.blocks.iter() {
                    work += data.statements.len();
                    for successor in data.terminator.successors() {
                        predecessors[successor.index()].push(block);
                        work += 1;
                    }
                }
                // Bound the combined cost of all backward searches in a body.
                let visited = vec![None; body.blocks.len()];
                (predecessors, visited, work.saturating_mul(4))
            });
            if *budget == 0 {
                break;
            }
            self.direct_sret[index] =
                result_slot_is_fresh(body, predecessors, block, dest.local, visited, budget);
        }
    }

    /// The address of the storage that local `root` and the locals
    /// coalesced with it share: the caller's return memory, a field of
    /// an aggregate's or a new stack slot.
    pub(super) fn storage(&mut self, root: usize, storage: &mut Storage) -> Value {
        if let Some(address) = storage.addresses[root] {
            return address;
        }
        let ty = storage.types[root];
        let address = if let Some((dest, field)) = storage.placed[root] {
            let base = self.storage(storage.roots[dest], storage);
            let offset = match field {
                FieldOf::Field { variant, field } => self
                    .ctx
                    .layouts
                    .of(storage.types[dest])
                    .field_offset(variant, field),
                FieldOf::Element { elem, index } => self.ctx.layouts.of(elem).size * index,
            };
            self.offset(base, offset)
        } else if root == Body::RETURN.index() && is_memory(self.sigs, ty) {
            match &self.sret {
                Some((pointer, _)) => *pointer,
                None => self.new_slot(ty),
            }
        } else {
            self.new_slot(ty)
        };
        storage.addresses[root] = Some(address);
        address
    }
}
