//! Keep the vectors in a stack slot in registers, from block to block.
//!
//! keel promotes the numbers in a slot, but no vector. One that a loop updates
//! stays in memory, or becomes two words that every step puts together and takes
//! apart. This pass gives 16 bytes of a slot that are only ever read and written
//! as a vector, or as lanes of one, a value in each block, and a parameter where
//! ways with different values meet.

use keel_ir::dominators::{ControlFlowGraph, DominatorTree};
use keel_ir::fxhash::{FxHashMap, FxHashSet};
use keel_ir::{
    BinaryOp, Block, ConvertOp, EntityRef, Function, Inst, InstData, StackSlot, Type, Value,
    VectorType,
};

use super::vector_slots::{
    BYTES, Written, assemble, constant, convert, insert, is_vector, lane_of, read, shape_of,
    slot_address, width,
};
use keel_ir::ValueDef;

/// Gives a block one vector parameter in place of two words that it puts
/// together into that vector, where some way in passes the halves of one.
///
/// keel promotes a vector in a slot that a loop updates as two words, when its
/// loads and stores are words. Every step then builds the vector from them and
/// takes the new one apart again.
pub(super) fn join_pairs(f: &mut Function) -> bool {
    let mut changed = false;
    let blocks: Vec<Block> = f.blocks().collect();
    for block in blocks {
        while let Some(pair) = find_pair(f, block) {
            join_pair(f, block, pair);
            changed = true;
        }
    }
    changed
}

/// Two parameters of a block, and the vector that the block builds of them.
struct Pair {
    low: usize,
    high: usize,
    built: Value,
}

fn find_pair(f: &Function, block: Block) -> Option<Pair> {
    let params = f.block_params(block);
    if params.len() < 2 || f.entry_block() == Some(block) {
        return None;
    }
    let position = |value: Value| params.iter().position(|&p| p == f.resolve(value));
    let mut found = None;
    for &inst in f.block_insts(block) {
        let InstData::VectorInsert {
            args: [vector, high],
            lane: 1,
        } = *f.inst_data(inst)
        else {
            continue;
        };
        let ValueDef::Result(splat, 0) = f.value_def(f.resolve(vector)) else {
            continue;
        };
        let InstData::VectorSplat { ty, arg: low } = *f.inst_data(splat) else {
            continue;
        };
        if ty != Type::Vector(VectorType::I64x2) {
            continue;
        }
        if let (Some(low), Some(high)) = (position(low), position(high))
            && low != high
            && f.value_type(params[low]) == Type::I64
            && f.value_type(params[high]) == Type::I64
        {
            found = Some(Pair {
                low,
                high,
                built: f.inst_results(inst)[0],
            });
            break;
        }
    }
    let pair = found?;
    // Some way in must pass the halves of one vector, or nothing is saved.
    let cfg = ControlFlowGraph::compute(f);
    let halves = cfg.preds(block).iter().any(|&pred| {
        let last = *f.block_insts(pred).last().expect("a terminator");
        (f.inst_data(last).branch_dests().iter())
            .filter(|dest| dest.block == block)
            .any(|dest| halves_of(f, dest.args[pair.low], dest.args[pair.high]).is_some())
    });
    let invokes = cfg.preds(block).iter().any(|&pred| {
        let last = *f.block_insts(pred).last().expect("a terminator");
        matches!(f.inst_data(last), InstData::Invoke { .. })
    });
    (halves && !invokes).then_some(pair)
}

/// The vector whose lanes 0 and 1 of 8 bytes `low` and `high` are.
fn halves_of(f: &Function, low: Value, high: Value) -> Option<Value> {
    let lane = |value: Value| {
        let ValueDef::Result(inst, 0) = f.value_def(f.resolve(value)) else {
            return None;
        };
        match *f.inst_data(inst) {
            InstData::VectorExtract { arg, lane } => {
                let arg = f.resolve(arg);
                let Type::Vector(shape) = f.value_type(arg) else {
                    return None;
                };
                (shape.lane_type().bytes() == Some(8) && shape.bytes() == 16).then_some((arg, lane))
            }
            _ => None,
        }
    };
    let ((a, 0), (b, 1)) = (lane(low)?, lane(high)?) else {
        return None;
    };
    (a == b).then_some(a)
}

fn join_pair(f: &mut Function, block: Block, pair: Pair) {
    let ty = Type::Vector(VectorType::I64x2);
    let joined = f.append_block_param(block, ty);
    let cfg = ControlFlowGraph::compute(f);
    let mut preds = cfg.preds(block).to_vec();
    let mut seen = FxHashSet::default();
    preds.retain(|&pred| seen.insert(pred));
    let count = f.block_params(block).len();
    let keep: Vec<bool> = (0..count)
        .map(|i| i != pair.low && i != pair.high)
        .collect();
    let mut edges = Vec::new();
    for pred in preds {
        let last = *f.block_insts(pred).last().expect("a terminator");
        for edge in 0..f.inst_data(last).branch_dests().len() {
            let dest = f.inst_data(last).branch_dests()[edge].clone();
            if dest.block != block {
                continue;
            }
            let (low, high) = (dest.args[pair.low], dest.args[pair.high]);
            let vector = match halves_of(f, low, high) {
                Some(vector) => convert(f, last, vector, ty),
                None => {
                    let splat = insert(f, last, InstData::VectorSplat { ty, arg: low });
                    let args = [splat, high];
                    insert(f, last, InstData::VectorInsert { args, lane: 1 })
                }
            };
            let mut dest = dest;
            dest.args.push(vector);
            f.replace_branch_dest(last, edge, dest);
            edges.push((last, edge));
        }
    }
    f.replace_all_uses(pair.built, joined);
    // Whatever else reads a word gets a lane of the vector.
    let first = *f.block_insts(block).first().expect("a terminator");
    let params = f.block_params(block).to_vec();
    for (index, lane) in [(pair.low, 0), (pair.high, 1)] {
        let word = params[index];
        let arg = joined;
        let value = insert(f, first, InstData::VectorExtract { arg, lane });
        f.replace_all_uses(word, value);
    }
    for (last, edge) in edges {
        f.retain_branch_args_preserving_contracts(last, edge, &keep);
    }
    f.retain_block_params(block, &keep);
}

/// 16 bytes of a slot, and what touches them.
struct Region {
    offset: i64,
    ty: Type,
    /// In each block, in order.
    uses: FxHashMap<Block, Vec<Inst>>,
}

/// What a block does with a region.
#[derive(Clone, Copy, Default)]
struct Summary {
    /// It reads bytes that it has not written.
    reads: bool,
    /// It leaves none of the bytes as they were.
    writes: bool,
    live_in: bool,
    live_out: bool,
}

pub(super) fn run(f: &mut Function, exposed: &FxHashSet<StackSlot>) -> bool {
    let regions = regions(f, exposed);
    if regions.is_empty() {
        return false;
    }
    let cfg = ControlFlowGraph::compute(f);
    let order = DominatorTree::compute(f, &cfg).rpo().to_vec();
    let mut changed = false;
    for region in regions {
        if let Some(summaries) = live_blocks(f, &cfg, &order, &region) {
            promote(f, &cfg, &order, &region, &summaries);
            changed = true;
        }
    }
    changed
}

/// The type and offset of an access to a slot, if it is an ordinary one.
fn access(f: &Function, inst: Inst) -> Option<(StackSlot, i64, Type)> {
    let (addr, ty) = match *f.inst_data(inst) {
        InstData::Load { ty, addr, flags } if !flags.volatile => (addr, ty),
        InstData::Store { value, addr, flags } if !flags.volatile => (addr, f.value_type(value)),
        _ => return None,
    };
    let (slot, offset) = slot_address(f, addr)?;
    Some((slot, offset, ty))
}

fn regions(f: &Function, exposed: &FxHashSet<StackSlot>) -> Vec<Region> {
    let mut slots: FxHashMap<StackSlot, Vec<(Block, Inst, i64, Type)>> = FxHashMap::default();
    let mut starts: FxHashMap<StackSlot, Vec<(Block, Inst)>> = FxHashMap::default();
    let mut order = Vec::new();
    for (block, inst) in f.layout_insts() {
        if let Some((slot, offset, ty)) = access(f, inst) {
            if !exposed.contains(&slot) {
                let uses = slots.entry(slot).or_insert_with(|| {
                    order.push(slot);
                    Vec::new()
                });
                uses.push((block, inst, offset, ty));
            }
        } else if let Some(slot) = f.lifetime_marker_slot(inst)
            && is_start(f, inst)
        {
            starts.entry(slot).or_default().push((block, inst));
        }
    }
    let computed = computed_vectors(f);
    let accessed = |inst: Inst| match *f.inst_data(inst) {
        InstData::Store { value, .. } => f.resolve(value),
        _ => f.inst_results(inst)[0],
    };
    let mut regions = Vec::new();
    for slot in order {
        if f.debug_vars.iter().any(|variable| variable.slot == slot) {
            continue;
        }
        let uses = &slots[&slot];
        let mut offsets: Vec<(i64, Type)> = (uses.iter())
            .filter(|&&(_, inst, _, ty)| is_vector(ty) && computed.contains(&accessed(inst)))
            .map(|&(_, _, offset, ty)| (offset, ty))
            .collect();
        offsets.sort_by_key(|&(offset, _)| offset);
        offsets.dedup_by_key(|&mut (offset, _)| offset);
        let size = i64::from(BYTES);
        if offsets.windows(2).any(|pair| pair[1].0 - pair[0].0 < size) {
            continue;
        }
        for (start, ty) in offsets {
            let end = start + size;
            let mut region = Region {
                offset: start,
                ty,
                uses: FxHashMap::default(),
            };
            let mut fits = true;
            let mut add = |block, inst| region.uses.entry(block).or_default().push(inst);
            for &(block, inst, offset, ty) in uses {
                let Some(bytes) = ty.bytes().map(i64::from) else {
                    fits = false;
                    break;
                };
                if offset + bytes <= start || end <= offset {
                    continue;
                }
                let stores = matches!(f.inst_data(inst), InstData::Store { .. });
                fits &= start <= offset
                    && offset + bytes <= end
                    && (offset - start) % bytes == 0
                    && (is_vector(ty) || ty == Type::I128 || shape_of(ty).is_some())
                    // Many small lanes are put together cheaper in memory.
                    && (!stores || bytes >= 4);
                add(block, inst);
            }
            for &(block, inst) in starts.get(&slot).into_iter().flatten() {
                add(block, inst);
            }
            if fits {
                for uses in region.uses.values_mut() {
                    uses.sort_by_key(|&inst| f.inst_index(inst));
                }
                regions.push(region);
            }
        }
    }
    regions
}

/// The vectors that some operation computes with, as an operand or a result,
/// also under other vector types. A vector that is only loaded and stored
/// copies the bytes of a record, and keel keeps the record's fields in
/// registers of their own, if nothing makes them lanes of a vector. Vectors
/// that a call, a return or a parameter passes are in vector registers anyway.
fn computed_vectors(f: &Function) -> FxHashSet<Value> {
    let mut computed = FxHashSet::default();
    let mut casts = Vec::new();
    for (_, inst) in f.layout_insts() {
        let data = f.inst_data(inst);
        let results = f.inst_results(inst);
        if let InstData::Convert {
            op: ConvertOp::Bitcast,
            arg,
            ..
        } = *data
        {
            casts.push((f.resolve(arg), results[0]));
            continue;
        }
        let computes = matches!(
            data,
            InstData::VectorSplat { .. }
                | InstData::VectorUnary { .. }
                | InstData::VectorBinary { .. }
                | InstData::VectorReduce { .. }
                | InstData::VectorExtract { .. }
                | InstData::VectorInsert { .. }
                | InstData::VectorShuffle { .. }
                | InstData::VectorIcmp { .. }
                | InstData::VectorFcmp { .. }
                | InstData::VectorSelect { .. }
                | InstData::Neon { .. }
                | InstData::InlineAsm { .. }
                | InstData::Fma { .. }
        );
        let crosses = matches!(
            data,
            InstData::Call { .. }
                | InstData::CallIndirect { .. }
                | InstData::Invoke { .. }
                | InstData::Return { .. }
                | InstData::ReturnCall { .. }
                | InstData::ReturnCallIndirect { .. }
        );
        if computes {
            data.for_each_operand(|value| {
                computed.insert(f.resolve(value));
            });
            computed.extend(results.iter().copied());
        } else if crosses {
            data.for_each_operand(|value| {
                let value = f.resolve(value);
                if is_vector(f.value_type(value)) {
                    computed.insert(value);
                }
            });
            computed.extend(
                results
                    .iter()
                    .copied()
                    .filter(|&value| is_vector(f.value_type(value))),
            );
        }
    }
    if let Some(entry) = f.entry_block() {
        computed.extend(
            f.block_params(entry)
                .iter()
                .copied()
                .filter(|&value| is_vector(f.value_type(value))),
        );
    }
    loop {
        let mut grew = false;
        for &(arg, result) in &casts {
            if computed.contains(&arg) != computed.contains(&result) {
                computed.insert(arg);
                computed.insert(result);
                grew = true;
            }
        }
        if !grew {
            return computed;
        }
    }
}

fn is_start(f: &Function, inst: Inst) -> bool {
    matches!(
        f.inst_data(inst),
        InstData::Intrinsic {
            id: keel_ir::Intrinsic::LifetimeStart,
            ..
        }
    )
}

/// Which blocks the bytes are live in, by block. `None` if a block would need a
/// parameter that its predecessors cannot pass, or nothing reaches a use.
fn live_blocks(
    f: &Function,
    cfg: &ControlFlowGraph,
    order: &[Block],
    region: &Region,
) -> Option<Vec<Summary>> {
    let mut summaries = vec![Summary::default(); f.num_blocks()];
    let mut reached = vec![false; f.num_blocks()];
    for block in order {
        reached[block.index()] = true;
    }
    let mut work = Vec::new();
    for (&block, uses) in &region.uses {
        if !reached[block.index()] {
            return None;
        }
        let summary = &mut summaries[block.index()];
        let mut written = 0u32;
        for &inst in uses {
            let Some((_, offset, ty)) = access(f, inst) else {
                written = 0xffff;
                continue;
            };
            let bytes = ty.bytes().expect("a checked access");
            let bits = ((1u32 << bytes) - 1) << (offset - region.offset);
            if matches!(f.inst_data(inst), InstData::Store { .. }) {
                written |= bits;
            } else if bits & !written != 0 {
                summary.reads |= written != 0xffff;
            }
        }
        summary.writes = written == 0xffff;
        if summary.reads {
            summary.live_in = true;
            work.push(block);
        }
    }
    while let Some(block) = work.pop() {
        for &from in cfg.preds(block) {
            let summary = &mut summaries[from.index()];
            summary.live_out = true;
            if !summary.writes && !summary.live_in {
                summary.live_in = true;
                work.push(from);
            }
        }
    }
    // An invoke passes no arguments of its own to its destinations.
    let passes = |&from: &Block| {
        let last = f.block_insts(from).last();
        last.is_some_and(|&last| !matches!(f.inst_data(last), InstData::Invoke { .. }))
    };
    let joins = order.iter().all(|&block| {
        let preds = cfg.preds(block);
        !summaries[block.index()].live_in || preds.len() < 2 || preds.iter().all(passes)
    });
    joins.then_some(summaries)
}

/// The bytes at some point of a block.
#[derive(Default)]
struct State {
    /// All of them, before what `lanes` says. Nothing has written them if this is
    /// missing, so they may be anything.
    whole: Option<Value>,
    /// Written since, without overlaps, at offsets in the region.
    lanes: Vec<Written>,
}

fn promote(
    f: &mut Function,
    cfg: &ControlFlowGraph,
    order: &[Block],
    region: &Region,
    summaries: &[Summary],
) {
    let mut ends: FxHashMap<Block, Value> = FxHashMap::default();
    let mut joins = Vec::new();
    for &block in order {
        let summary = summaries[block.index()];
        let uses = region.uses.get(&block);
        if uses.is_none() && !summary.live_out {
            continue;
        }
        let mut state = State::default();
        if summary.live_in {
            state.whole = match *cfg.preds(block) {
                [] => None,
                // It comes before this block in the order.
                [from] => ends.get(&from).copied(),
                _ => {
                    joins.push(block);
                    Some(f.append_block_param(block, region.ty))
                }
            };
        }
        for &inst in uses.into_iter().flatten() {
            step(f, region, &mut state, inst);
        }
        if summary.live_out {
            let last = *f.block_insts(block).last().expect("a terminator");
            let value = whole(f, region, &mut state, last);
            ends.insert(block, value);
        }
    }
    for block in joins {
        for &from in cfg.preds(block) {
            let last = *f.block_insts(from).last().expect("a terminator");
            let value = match ends.get(&from) {
                Some(&value) => value,
                None => zero(f, region, last),
            };
            for dest in f.inst_data_mut(last).branch_dests_mut() {
                if dest.block == block {
                    dest.args.push(value);
                }
            }
        }
    }
}

/// Does what `inst` did, in registers, and removes it.
fn step(f: &mut Function, region: &Region, state: &mut State, inst: Inst) {
    let Some((_, offset, ty)) = access(f, inst) else {
        *state = State::default();
        return;
    };
    let offset = offset - region.offset;
    let bytes = i64::from(ty.bytes().expect("a checked access"));
    if let InstData::Store { value, .. } = *f.inst_data(inst) {
        let value = f.resolve(value);
        if is_vector(ty) {
            state.whole = Some(convert(f, inst, value, region.ty));
            state.lanes.clear();
        } else if ty == Type::I128 {
            state.lanes = halves(f, inst, value);
        } else {
            let overlaps = |w: &Written, f: &Function| {
                let end = w.offset + width(f, w.value).expect("a lane's width");
                w.offset < offset + bytes && offset < end
            };
            let within = |w: &Written, f: &Function| {
                let end = w.offset + width(f, w.value).expect("a lane's width");
                offset <= w.offset && end <= offset + bytes
            };
            if (state.lanes.iter()).any(|w| overlaps(w, f) && !within(w, f)) {
                whole(f, region, state, inst);
            }
            state.lanes.retain(|w| !within(w, f));
            state.lanes.push(Written { offset, value });
        }
        f.remove_inst(inst);
        return;
    }
    let result = if is_vector(ty) {
        let value = whole(f, region, state, inst);
        convert(f, inst, value, ty)
    } else if ty == Type::I128 {
        let value = whole(f, region, state, inst);
        let [low, high] = [0, 1].map(|lane| lane_of(f, inst, value, Type::I64, lane));
        number(f, inst, low, high)
    } else {
        let overlaps = |w: &&Written| {
            let end = w.offset + width(f, w.value).expect("a lane's width");
            w.offset < offset + bytes && offset < end
        };
        let found = state.lanes.iter().find(overlaps);
        let found = found.map(|w| Written { ..*w });
        let lane = match (&found, state.whole) {
            (Some(written), _) => read(f, inst, std::slice::from_ref(written), offset, ty),
            (None, Some(whole)) => {
                let whole = f.resolve(whole);
                Some(lane_of(f, inst, whole, ty, (offset / bytes) as u8))
            }
            (None, None) => None,
        };
        lane.unwrap_or_else(|| {
            let value = whole(f, region, state, inst);
            lane_of(f, inst, value, ty, (offset / bytes) as u8)
        })
    };
    let old = f.inst_results(inst)[0];
    f.replace_all_uses(old, result);
    f.remove_inst(inst);
}

/// All of the bytes as one vector, built before `at`.
fn whole(f: &mut Function, region: &Region, state: &mut State, at: Inst) -> Value {
    let mut lanes = std::mem::take(&mut state.lanes);
    lanes.sort_unstable_by_key(|w| w.offset);
    let value = match complete(f, at, &lanes) {
        Some(vector) => convert(f, at, vector, region.ty),
        None => {
            let mut vector = match state.whole {
                Some(value) => f.resolve(value),
                None => zero(f, region, at),
            };
            for written in lanes {
                let value = f.resolve(written.value);
                let ty = f.value_type(value);
                let shape = shape_of(ty).expect("a lane's type");
                let lane = written.offset / i64::from(ty.bytes().expect("a lane's width"));
                let args = [convert(f, at, vector, Type::Vector(shape)), value];
                let lane = lane as u8;
                vector = insert(f, at, InstData::VectorInsert { args, lane });
            }
            convert(f, at, vector, region.ty)
        }
    };
    state.whole = Some(value);
    value
}

/// The vector of lanes of one type that fill it.
fn complete(f: &mut Function, at: Inst, lanes: &[Written]) -> Option<Value> {
    let mut values: Vec<Value> = lanes.iter().map(|w| f.resolve(w.value)).collect();
    let ty = f.value_type(*values.first()?);
    let size = width(f, values[0])?;
    let fill = values.len() as i64 * size == i64::from(BYTES)
        && values.iter().all(|&value| f.value_type(value) == ty);
    if !fill {
        return None;
    }
    if let Some(vector) = assemble(f, at, shape_of(ty)?, &values) {
        return Some(vector);
    }
    // Constants are cheaper as two words than lane by lane.
    let constants: Option<Vec<i64>> = values.iter().map(|&value| constant(f, value)).collect();
    if let Some(constants) = constants
        && ty == Type::I32
    {
        values = (constants.as_chunks::<2>().0.iter())
            .map(|&[low, high]| {
                let imm = low & 0xffff_ffff | high << 32;
                insert(f, at, InstData::Iconst { ty: Type::I64, imm })
            })
            .collect();
    }
    let shape = shape_of(f.value_type(values[0]))?;
    let ty = Type::Vector(shape);
    let mut vector = insert(f, at, InstData::VectorSplat { ty, arg: values[0] });
    for (lane, &value) in values.iter().enumerate().skip(1) {
        let args = [vector, value];
        let lane = lane as u8;
        vector = insert(f, at, InstData::VectorInsert { args, lane });
    }
    Some(vector)
}

fn zero(f: &mut Function, region: &Region, at: Inst) -> Value {
    let ty = Type::I64;
    let arg = insert(f, at, InstData::Iconst { ty, imm: 0 });
    let ty = Type::Vector(VectorType::I64x2);
    let vector = insert(f, at, InstData::VectorSplat { ty, arg });
    convert(f, at, vector, region.ty)
}

/// The words of a 128-bit number, as they are in memory.
fn halves(f: &mut Function, at: Inst, value: Value) -> Vec<Written> {
    let ty = Type::I64;
    let op = ConvertOp::Trunc;
    let low = insert(f, at, InstData::Convert { op, ty, arg: value });
    let by = insert(
        f,
        at,
        InstData::Iconst {
            ty: Type::I32,
            imm: 64,
        },
    );
    let args = [value, by];
    let op = BinaryOp::Ushr;
    let arg = insert(f, at, InstData::Binary { op, args });
    let op = ConvertOp::Trunc;
    let high = insert(f, at, InstData::Convert { op, ty, arg });
    [(0, low), (8, high)]
        .map(|(offset, value)| Written { offset, value })
        .into()
}

fn number(f: &mut Function, at: Inst, low: Value, high: Value) -> Value {
    let ty = Type::I128;
    let op = ConvertOp::Uext;
    let [low, high] = [low, high].map(|arg| insert(f, at, InstData::Convert { op, ty, arg }));
    let by = insert(
        f,
        at,
        InstData::Iconst {
            ty: Type::I32,
            imm: 64,
        },
    );
    let args = [high, by];
    let op = BinaryOp::Shl;
    let high = insert(f, at, InstData::Binary { op, args });
    let args = [low, high];
    let op = BinaryOp::Or;
    insert(f, at, InstData::Binary { op, args })
}

#[cfg(test)]
mod tests {
    use super::super::vector_slots;

    fn apply(text: &str) -> String {
        let mut module = keel_ir::parse(text).unwrap();
        vector_slots::run(&mut module.functions[0]);
        keel_ir::verify_module(&module).unwrap();
        keel_opt::run_passes(&mut module, &["phi-simplify", "instcombine", "gvn", "dce"]).unwrap();
        module.functions[0].to_string()
    }

    /// A sum that starts as four lanes and ends as one.
    #[test]
    fn a_vector_that_a_loop_updates_is_a_parameter_of_the_loop() {
        let text = apply(
            "func @f(ptr, i64) -> f32 {
    ss0 = stack_slot 16, align 16
block0(v0: ptr, v1: i64):
    v2 = fconst.f32 0x00000000
    v3 = iconst.i64 4
    v4 = iconst.i64 8
    v5 = iconst.i64 12
    v6 = iconst.i64 16
    v7 = stack_addr ss0
    v8 = ptradd v7, v3
    v9 = ptradd v7, v4
    v10 = ptradd v7, v5
    store align 4 v2, v7
    store align 4 v2, v8
    store align 4 v2, v9
    store align 4 v2, v10
    jump block1(v0, v1)
block1(v11: ptr, v12: i64):
    v13 = load.f32x4 align 16 v7
    v14 = load.f32x4 v11
    v15 = vfadd v13, v14
    store align 16 v15, v7
    v16 = ptradd v11, v6
    v17 = isub v12, v3
    brif v17, block1(v16, v17), block2
block2:
    v18 = load.f32 align 4 v9
    return v18
}
",
        );
        assert!(!text.contains("stack_addr"), "{text}");
        assert!(text.contains("splat.f32x4"), "{text}");
        let header = text.lines().find(|l| l.starts_with("block1")).unwrap();
        assert!(header.contains("f32x4"), "{text}");
        assert!(text.contains(", 2\n"), "{text}");
    }

    /// A sum of four lanes that keel carries around the loop as two words.
    #[test]
    fn a_vector_carried_as_two_words_is_one_parameter() {
        let text = apply(
            "func @f(ptr, i64) -> i64 {
block0(v0: ptr, v1: i64):
    v2 = iconst.i64 0
    jump block1(v2, v2, v1)
block1(v3: i64, v4: i64, v5: i64):
    v6 = vsplat.i64x2 v3
    v7 = vinsert v6, v4, 1
    v8 = bitcast.f32x4 v7
    v9 = load.f32x4 v0
    v10 = vfadd v8, v9
    v11 = bitcast.i64x2 v10
    v12 = vextract v11, 0
    v13 = vextract v11, 1
    v14 = iconst.i64 1
    v15 = isub v5, v14
    brif v15, block1(v12, v13, v15), block2
block2:
    v16 = xor v12, v13
    return v16
}
",
        );
        let header = text.lines().find(|l| l.starts_with("block1")).unwrap();
        assert!(!header.contains("v3: i64"), "{text}");
        assert!(header.contains("i64x2"), "{text}");
        assert!(!text.contains("vinsert"), "{text}");
    }

    /// A record copied in one vector move whose fields are read and written
    /// one by one stays in memory: no operation computes with the vector.
    #[test]
    fn a_record_copied_as_a_vector_is_not_a_vector_register() {
        let after = apply(
            "func @f(ptr, i64) -> i64 {
    ss0 = stack_slot 16, align 16
block0(v0: ptr, v1: i64):
    v2 = load.i64x2 align 8 v0
    v3 = stack_addr ss0
    v4 = iconst.i64 8
    v5 = ptradd v3, v4
    store align 16 v2, v3
    brif v1, block1, block2
block1:
    store align 8 v1, v5
    jump block2
block2:
    v6 = load.i64 align 8 v3
    v7 = load.i64 align 8 v5
    v8 = iadd v6, v7
    return v8
}
",
        );
        assert!(!after.contains("vextract"), "{after}");
        assert!(after.contains("stack_addr"), "{after}");
    }

    /// Only one way writes the second half, and one of the ways to the read
    /// writes nothing.
    #[test]
    fn ways_with_different_vectors_meet_in_a_parameter() {
        let text = |last: &str| {
            format!(
                "func @f(i64x2, i64, i64) -> i64x2 {{
    ss0 = stack_slot 32, align 16
block0(v0: i64x2, v1: i64, v2: i64):
    v3 = stack_addr ss0
    v4 = iconst.i64 8
    v5 = ptradd v3, v4
    store align 16 v0, v3
    brif v1, block1, block2
block1:
    store align 8 v2, v5
    jump block3
block2:
    brif v2, block3, block4
block3:
    v6 = load.i64x2 align 16 v3
    return v6
block4:
{last}}}
"
            )
        };
        let after = apply(&text("    return v0\n"));
        assert!(!after.contains("stack_addr"), "{after}");
        assert!(after.contains("vinsert"), "{after}");
        // Something else reads part of it at an offset that is no lane's.
        let after = apply(&text(
            "    v7 = iconst.i64 4
    v8 = ptradd v3, v7
    v9 = load.i64 v8
    v10 = vsplat.i64x2 v9
    return v10
",
        ));
        assert!(after.contains("load.i64x2"), "{after}");
    }
}
