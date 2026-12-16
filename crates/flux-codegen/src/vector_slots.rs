//! Keep a vector in a register when its bytes pass through a stack slot.
//!
//! A vector type is an array of lanes in memory. Its values are copied as
//! words, built lane by lane and loaded whole for the operation, and keel
//! forwards a store only to a load of the same type. Within a block, this pass
//! gives each load from a slot whose address goes nowhere else the value that
//! the stores before it left there, whatever their types. Across blocks it does
//! so for bytes that a single store writes. Stores that nothing reads any more
//! are left to `dead-stores`.

use keel_ir::dominators::{ControlFlowGraph, DominatorTree};
use keel_ir::fxhash::{FxHashMap, FxHashSet};
use keel_ir::{
    BinaryOp, Block, ConvertOp, Function, InsertPoint, Inst, InstData, MemoryFlags, StackSlot,
    Type, Value, ValueDef, VectorType,
};
use keel_opt::{OptimizationContext, Pass};

pub(crate) struct VectorSlots;

impl Pass for VectorSlots {
    fn name(&self) -> &'static str {
        "vector-slots"
    }

    fn description(&self) -> &'static str {
        "read a vector from the stores that wrote its stack slot"
    }

    fn run(&self, f: &mut Function, _: &OptimizationContext) -> bool {
        run(f)
    }

    fn deterministic(&self) -> bool {
        true
    }

    fn parallel_function_pass(&self) -> bool {
        true
    }
}

const BYTES: u32 = 16;

/// Bytes of a slot that hold `value`.
struct Written {
    offset: i64,
    value: Value,
}

fn run(f: &mut Function) -> bool {
    let touches_vector = |inst| match *f.inst_data(inst) {
        InstData::Load { ty, .. } => is_vector(ty),
        InstData::Store { value, .. } => is_vector(f.value_type(value)),
        _ => false,
    };
    if f.sig.returns_twice || !f.layout_insts().any(|(_, inst)| touches_vector(inst)) {
        return false;
    }
    let exposed = exposed_slots(f);
    let blocks: Vec<_> = f.blocks().collect();
    let mut changed = false;
    for block in blocks {
        changed |= forward(f, block, &exposed);
    }
    changed | forward_across_blocks(f, &exposed)
}

/// Gives a load of a vector the value of the only store that writes its bytes,
/// if every way to the load passes that store. Where a loop computes the value
/// anew, it passes the store again before the load: a way around the store
/// would be one from the function's start as well.
fn forward_across_blocks(f: &mut Function, exposed: &FxHashSet<StackSlot>) -> bool {
    let mut stores: FxHashMap<StackSlot, Vec<(Block, Written)>> = FxHashMap::default();
    let mut loads = Vec::new();
    for (block, inst) in f.layout_insts() {
        let (addr, load) = match *f.inst_data(inst) {
            InstData::Load { ty, addr, flags } if is_vector(ty) && !flags.volatile => {
                (addr, Some(ty))
            }
            InstData::Store { addr, .. } => (addr, None),
            _ => continue,
        };
        let Some((slot, offset)) = slot_address(f, addr) else {
            continue;
        };
        if exposed.contains(&slot) {
            continue;
        }
        match (load, f.inst_data(inst)) {
            (Some(ty), _) => loads.push((block, inst, slot, offset, ty)),
            (None, &InstData::Store { value, .. }) => {
                let written = Written { offset, value };
                stores.entry(slot).or_default().push((block, written));
            }
            _ => {}
        }
    }
    loads.retain(|(_, _, slot, ..)| stores.contains_key(slot));
    if loads.is_empty() {
        return false;
    }
    let dominators = DominatorTree::compute(f, &ControlFlowGraph::compute(f));
    let mut changed = false;
    for (block, inst, slot, offset, ty) in loads {
        let end = offset + i64::from(BYTES);
        let mut writers = stores[&slot].iter().filter(|(_, written)| {
            let bytes = width(f, written.value).unwrap_or(i64::MAX / 2);
            written.offset < end && offset < written.offset + bytes
        });
        let (Some((from, written)), None) = (writers.next(), writers.next()) else {
            continue;
        };
        if *from == block
            || !is_vector(f.value_type(written.value))
            || !dominators.dominates(*from, block)
        {
            continue;
        }
        if let Some(value) = read(f, inst, std::slice::from_ref(written), offset, ty) {
            let old = f.inst_results(inst)[0];
            f.replace_all_uses(old, value);
            f.remove_inst(inst);
            changed = true;
        }
    }
    changed
}

fn is_vector(ty: Type) -> bool {
    ty.is_vector() && ty.bytes() == Some(BYTES)
}

/// Slots that something other than an ordinary load or store can reach.
fn exposed_slots(f: &Function) -> FxHashSet<StackSlot> {
    let mut exposed = FxHashSet::default();
    for (_, inst) in f.layout_insts() {
        let data = f.inst_data(inst);
        let mut reach = |value: Value, private: bool| {
            if !private && let Some((slot, _)) = slot_address(f, value) {
                exposed.insert(slot);
            }
        };
        match *data {
            InstData::Load { addr, flags, .. } => reach(addr, !flags.volatile),
            InstData::Store { value, addr, flags } => {
                reach(addr, !flags.volatile);
                reach(value, false);
            }
            InstData::Binary {
                op: BinaryOp::Ptradd,
                args: [base, delta],
            } => reach(base, constant(f, delta).is_some()),
            _ if data.is_lifetime_marker() => {}
            _ => data.for_each_operand(|value| reach(value, false)),
        }
    }
    exposed
}

fn forward(f: &mut Function, block: Block, exposed: &FxHashSet<StackSlot>) -> bool {
    let mut slots: FxHashMap<StackSlot, Vec<Written>> = FxHashMap::default();
    // The store just before, if nothing has used memory since.
    let mut previous: Option<Inst> = None;
    let mut changed = false;
    for mut inst in f.block_insts(block).to_vec() {
        match *f.inst_data(inst) {
            InstData::Load { ty, addr, flags } if !flags.volatile => {
                previous = None;
                let Some((slot, offset)) = slot_address(f, addr) else {
                    continue;
                };
                let Some(written) = slots.get(&slot) else {
                    continue;
                };
                if let Some(value) = read(f, inst, written, offset, ty) {
                    let old = f.inst_results(inst)[0];
                    f.replace_all_uses(old, value);
                    f.remove_inst(inst);
                    changed = true;
                }
            }
            InstData::Store { flags, .. } if !flags.volatile => {
                if let Some(before) = previous
                    && let Some(whole) = join_stores(f, before, inst)
                {
                    inst = whole;
                    changed = true;
                }
                previous = Some(inst);
                let InstData::Store { value, addr, .. } = *f.inst_data(inst) else {
                    unreachable!("a joined store is a store");
                };
                if let Some((slot, offset)) = slot_address(f, addr)
                    && !exposed.contains(&slot)
                {
                    let written = slots.entry(slot).or_default();
                    let end = offset + width(f, value).unwrap_or(i64::MAX / 2);
                    written.retain(|w| {
                        let bytes = width(f, w.value).expect("a recorded width");
                        w.offset + bytes <= offset || end <= w.offset
                    });
                    if width(f, value).is_some() {
                        written.push(Written { offset, value });
                    }
                }
            }
            ref data => {
                if data.is_lifetime_marker() {
                    match f.lifetime_marker_slot(inst) {
                        Some(slot) => drop(slots.remove(&slot)),
                        None => slots.clear(),
                    }
                }
                if !is_pure(data) {
                    previous = None;
                }
            }
        }
    }
    changed
}

/// Whether an instruction neither reads nor writes memory.
fn is_pure(data: &InstData) -> bool {
    matches!(
        data,
        InstData::Iconst { .. }
            | InstData::StackAddr { .. }
            | InstData::VectorExtract { .. }
            | InstData::Convert { .. }
            | InstData::Binary {
                op: BinaryOp::Ptradd,
                ..
            }
    )
}

/// The value a load of `ty` at `offset` gives, built before the load `at`.
fn read(f: &mut Function, at: Inst, written: &[Written], offset: i64, ty: Type) -> Option<Value> {
    let bytes = i64::from(ty.bytes()?);
    let end = offset + bytes;
    let whole = |f: &Function, w: &Written| {
        w.offset <= offset && end <= w.offset + width(f, w.value).expect("a recorded width")
    };
    if let Some(from) = written.iter().find(|w| whole(f, w)) {
        let (start, value) = (from.offset, f.resolve(from.value));
        let of = f.value_type(value);
        if of == ty {
            return Some(value);
        }
        if !is_vector(of) {
            return None;
        }
        if is_vector(ty) {
            return Some(convert(f, at, value, ty));
        }
        // One lane, or keel's own passes know better.
        let shape = shape_of(ty)?;
        let at_byte = offset - start;
        if at_byte % bytes != 0 {
            return None;
        }
        let lanes = convert(f, at, value, Type::Vector(shape));
        let lane = u8::try_from(at_byte / bytes).ok()?;
        return Some(insert(f, at, InstData::VectorExtract { arg: lanes, lane }));
    }
    if !is_vector(ty) {
        return None;
    }
    // Lanes of one type that fill the vector.
    let mut lanes: Vec<&Written> = written
        .iter()
        .filter(|w| offset <= w.offset && w.offset < end)
        .collect();
    lanes.sort_unstable_by_key(|w| w.offset);
    let lane_ty = f.value_type(lanes.first()?.value);
    let shape = shape_of(lane_ty)?;
    let size = i64::from(lane_ty.bytes()?);
    let fills = lanes.len() as i64 * size == bytes
        && lanes
            .iter()
            .enumerate()
            .all(|(i, w)| w.offset == offset + i as i64 * size && f.value_type(w.value) == lane_ty);
    if !fills {
        return None;
    }
    let values: Vec<_> = lanes.iter().map(|w| f.resolve(w.value)).collect();
    let vector = assemble(f, at, shape, &values)?;
    Some(convert(f, at, vector, ty))
}

/// The vector of these lanes.
fn assemble(f: &mut Function, at: Inst, shape: VectorType, lanes: &[Value]) -> Option<Value> {
    let ty = Type::Vector(shape);
    let same = |f: &Function, a: Value, b: Value| {
        a == b || constant(f, a).is_some_and(|a| constant(f, b) == Some(a))
    };
    if lanes.iter().all(|&lane| same(f, lane, lanes[0])) {
        return Some(insert(f, at, InstData::VectorSplat { ty, arg: lanes[0] }));
    }
    if let &[low, high] = lanes {
        if let (Some((a, 0)), Some((b, 1))) = (extracted(f, low), extracted(f, high))
            && a == b
            && f.value_type(a) == ty
        {
            return Some(a);
        }
        if let Some(vector) = loaded_pair(f, low, high, ty) {
            return Some(vector);
        }
    }
    // An instruction per lane is worth it only for few lanes, and constants
    // come cheaper from memory.
    if lanes.len() > 4 || lanes.iter().any(|&lane| constant(f, lane).is_some()) {
        return None;
    }
    let mut vector = insert(f, at, InstData::VectorSplat { ty, arg: lanes[0] });
    for (lane, &value) in lanes.iter().enumerate().skip(1) {
        if value != lanes[0] {
            let args = [vector, value];
            let lane = lane as u8;
            vector = insert(f, at, InstData::VectorInsert { args, lane });
        }
    }
    Some(vector)
}

fn extracted(f: &Function, value: Value) -> Option<(Value, u8)> {
    match *definition(f, value)?.1 {
        InstData::VectorExtract { arg, lane } => Some((f.resolve(arg), lane)),
        _ => None,
    }
}

/// One load in place of two words that were loaded side by side, with nothing
/// between them that writes memory. Whatever else used a word gets a lane.
fn loaded_pair(f: &mut Function, low: Value, high: Value, ty: Type) -> Option<Value> {
    const REACH: usize = 8;
    let load = |value| match definition(f, value)? {
        (inst, &InstData::Load { addr, flags, .. }) if !flags.volatile => Some((inst, addr, flags)),
        _ => None,
    };
    let ((first, addr, flags), (second, next, other)) = (load(low)?, load(high)?);
    let ((base, start), (other_base, other_start)) = (base_of(f, addr), base_of(f, next));
    if base != other_base
        || other_start != start + i64::from(BYTES / 2)
        || f.inst_block(first) != f.inst_block(second)
    {
        return None;
    }
    let (a, b) = (f.inst_index(first), f.inst_index(second));
    if b < a || b - a > REACH {
        return None;
    }
    let between = &f.block_insts(f.inst_block(first))[a + 1..b];
    let quiet = between.iter().all(|&inst| {
        let data = f.inst_data(inst);
        is_pure(data) || matches!(data, InstData::Load { flags, .. } if !flags.volatile)
    });
    let flags = MemoryFlags {
        volatile: false,
        align: flags.align,
        notrap: flags.notrap && other.notrap,
        trap_ub: flags.trap_ub && other.trap_ub,
    };
    if !quiet {
        return None;
    }
    let vector = insert(f, first, InstData::Load { flags, ty, addr });
    for (inst, lane) in [(first, 0), (second, 1)] {
        let word = f.inst_results(inst)[0];
        let part = insert(f, inst, InstData::VectorExtract { arg: vector, lane });
        f.replace_all_uses(word, part);
        f.remove_inst(inst);
    }
    Some(vector)
}

/// Replaces two stores of a vector's halves, side by side, with one of the
/// vector, where the second was.
fn join_stores(f: &mut Function, first: Inst, second: Inst) -> Option<Inst> {
    let store = |inst| match *f.inst_data(inst) {
        InstData::Store { value, addr, flags } => Some((extracted(f, value)?, addr, flags)),
        _ => None,
    };
    let (((vector, 0), addr, flags), ((other, 1), next, second_flags)) =
        (store(first)?, store(second)?)
    else {
        return None;
    };
    let ((base, start), (other_base, other_start)) = (base_of(f, addr), base_of(f, next));
    if unnamed(f, vector) != unnamed(f, other)
        || f.value_type(vector) != Type::Vector(VectorType::I64x2)
        || base != other_base
        || other_start != start + i64::from(BYTES / 2)
    {
        return None;
    }
    let data = InstData::Store {
        value: vector,
        addr,
        flags: MemoryFlags {
            volatile: false,
            align: flags.align,
            notrap: flags.notrap && second_flags.notrap,
            trap_ub: flags.trap_ub && second_flags.trap_ub,
        },
    };
    let whole = f.insert_inst(InsertPoint::Before(second), data);
    f.remove_inst(first);
    f.remove_inst(second);
    Some(whole)
}

fn convert(f: &mut Function, at: Inst, value: Value, ty: Type) -> Value {
    if f.value_type(value) == ty {
        return value;
    }
    let arg = unnamed(f, value);
    if f.value_type(arg) == ty {
        return arg;
    }
    let op = ConvertOp::Bitcast;
    insert(f, at, InstData::Convert { op, ty, arg })
}

/// The vector that `value` is, under another type.
fn unnamed(f: &Function, value: Value) -> Value {
    let mut value = f.resolve(value);
    while let Some((
        _,
        &InstData::Convert {
            op: ConvertOp::Bitcast,
            arg,
            ..
        },
    )) = definition(f, value)
        && is_vector(f.value_type(arg))
    {
        value = f.resolve(arg);
    }
    value
}

fn insert(f: &mut Function, at: Inst, data: InstData) -> Value {
    let inst = f.insert_inst(InsertPoint::Before(at), data);
    f.inst_results(inst)[0]
}

/// The 16-byte vector with lanes of `ty`.
fn shape_of(ty: Type) -> Option<VectorType> {
    Some(match ty {
        Type::I8 => VectorType::I8x16,
        Type::I16 => VectorType::I16x8,
        Type::I32 => VectorType::I32x4,
        Type::I64 => VectorType::I64x2,
        Type::F32 => VectorType::F32x4,
        Type::F64 => VectorType::F64x2,
        _ => return None,
    })
}

fn width(f: &Function, value: Value) -> Option<i64> {
    match f.value_type(value) {
        Type::Ptr => Some(8),
        ty => ty.bytes().map(i64::from),
    }
}

fn definition(f: &Function, value: Value) -> Option<(Inst, &InstData)> {
    match f.value_def(f.resolve(value)) {
        ValueDef::Result(inst, 0) => Some((inst, f.inst_data(inst))),
        _ => None,
    }
}

pub(crate) fn constant(f: &Function, value: Value) -> Option<i64> {
    match *definition(f, value)?.1 {
        InstData::Iconst { imm, .. } => Some(imm),
        _ => None,
    }
}

/// `value` as another pointer and a constant distance from it.
fn base_of(f: &Function, value: Value) -> (Value, i64) {
    let (mut base, mut offset) = (f.resolve(value), 0i64);
    while let Some((
        _,
        &InstData::Binary {
            op: BinaryOp::Ptradd,
            args: [from, delta],
        },
    )) = definition(f, base)
        && let Some(delta) = constant(f, delta)
        && let Some(sum) = offset.checked_add(delta)
    {
        (base, offset) = (f.resolve(from), sum);
    }
    (base, offset)
}

pub(crate) fn slot_address(f: &Function, value: Value) -> Option<(StackSlot, i64)> {
    let (base, offset) = base_of(f, value);
    match *definition(f, base)?.1 {
        InstData::StackAddr { slot } => Some((slot, offset)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(text: &str) -> (bool, String) {
        let mut module = keel_ir::parse(text).unwrap();
        let changed = run(&mut module.functions[0]);
        keel_ir::verify_module(&module).unwrap();
        keel_opt::run_passes(
            &mut module,
            &["stack-forward", "instcombine", "gvn", "dce", "gcm", "dce"],
        )
        .unwrap();
        (changed, module.functions[0].to_string())
    }

    #[test]
    fn a_vector_copied_as_words_is_loaded_and_stored_whole() {
        let (changed, text) = apply(
            "func @f(ptr, ptr) {
    ss0 = stack_slot 16, align 16
    ss1 = stack_slot 16, align 16
block0(v0: ptr, v1: ptr):
    v2 = iconst.i64 8
    v3 = load.i64 align 8 v0
    v4 = ptradd v0, v2
    v5 = load.i64 align 8 v4
    v6 = stack_addr ss0
    v7 = ptradd v6, v2
    store align 8 v3, v6
    store align 8 v5, v7
    v8 = load.i32x4 align 16 v6
    v9 = viadd v8, v8
    v10 = stack_addr ss1
    v11 = ptradd v10, v2
    store align 16 v9, v10
    v12 = load.i64 align 8 v10
    v13 = load.i64 align 8 v11
    v14 = ptradd v1, v2
    store align 8 v12, v1
    store align 8 v13, v14
    return
}
",
        );
        assert!(changed);
        assert!(!text.contains("stack_addr"), "{text}");
        assert_eq!(text.matches("load.i64x2 align 8 v0").count(), 1, "{text}");
        assert_eq!(text.matches("load.").count(), 1, "{text}");
        assert_eq!(text.matches("store ").count(), 1, "{text}");
    }

    #[test]
    fn equal_lanes_are_one_splat_and_a_lane_is_read_from_the_vector() {
        let (changed, text) = apply(
            "func @f(i32, ptr) -> i32 {
    ss0 = stack_slot 16, align 16
block0(v0: i32, v1: ptr):
    v2 = iconst.i64 4
    v3 = iconst.i64 8
    v4 = iconst.i64 12
    v5 = stack_addr ss0
    v6 = ptradd v5, v2
    v7 = ptradd v5, v3
    v8 = ptradd v5, v4
    store align 4 v0, v5
    store align 4 v0, v6
    store align 4 v0, v7
    store align 4 v0, v8
    v9 = load.i32x4 align 16 v5
    v10 = load.i32x4 v1
    v11 = viadd v9, v10
    store align 16 v11, v5
    v12 = load.i32 align 4 v7
    return v12
}
",
        );
        assert!(changed);
        assert!(text.contains("splat.i32x4 v0"), "{text}");
        assert!(text.contains(", 2"), "{text}");
        assert!(!text.contains("stack_addr"), "{text}");
    }

    /// `memchr` compares four vectors, tests them together and looks for the
    /// match in each only once there is one.
    #[test]
    fn a_vector_stored_once_is_read_in_the_blocks_behind_the_store() {
        let text = |second: &str| {
            format!(
                "func @f(ptr, i8x16) -> i64 {{
    ss0 = stack_slot 16, align 16
block0(v0: ptr, v1: i8x16):
    v2 = iconst.i64 16
    v3 = stack_addr ss0
    jump block1(v0)
block1(v4: ptr):
    v5 = load.i8x16 v4
    v6 = vicmp.eq v5, v1
    store align 16 v6, v3
    v7 = ptradd v4, v2
    v8 = load.i64 v7
    brif v8, block1(v7), block2
block2:
{second}    v9 = load.i64x2 align 16 v3
    v10 = vextract v9, 0
    return v10
}}
"
            )
        };
        let (changed, after) = apply(&text(""));
        assert!(changed);
        assert!(!after.contains("load.i64x2"), "{after}");
        // Another store writes part of it on the way.
        let (_, after) = apply(&text("    store align 8 v2, v3\n"));
        assert!(after.contains("load.i64x2"), "{after}");
    }

    /// One word written after the vector, a call that may write the slot, and
    /// a pair of loads with a store between them.
    #[test]
    fn bytes_that_may_have_changed_are_read_again() {
        let half = "func @f(i8x16, i64) -> i8x16 {
    ss0 = stack_slot 16, align 16
block0(v0: i8x16, v1: i64):
    v2 = stack_addr ss0
    store align 16 v0, v2
    store align 8 v1, v2
    v3 = load.i8x16 align 16 v2
    return v3
}
";
        let shared = "decl @touch(ptr)
func @f(i8x16) -> i8x16 {
    ss0 = stack_slot 16, align 16
block0(v0: i8x16):
    v1 = stack_addr ss0
    store align 16 v0, v1
    call @touch(v1)
    v2 = load.i8x16 align 16 v1
    return v2
}
";
        for text in [half, shared] {
            let (changed, text) = apply(text);
            assert!(!changed, "{text}");
            assert!(text.contains("load.i8x16"), "{text}");
        }
        let (_, text) = apply(
            "func @f(ptr, ptr, i64) -> i64x2 {
    ss0 = stack_slot 16, align 16
block0(v0: ptr, v1: ptr, v2: i64):
    v3 = iconst.i64 8
    v4 = load.i64 v0
    store v2, v1
    v5 = ptradd v0, v3
    v6 = load.i64 v5
    v7 = stack_addr ss0
    v8 = ptradd v7, v3
    store v4, v7
    store v6, v8
    v9 = load.i64x2 v7
    return v9
}
",
        );
        assert!(!text.contains("load.i64x2 v0"), "{text}");
    }
}
