//! Keep a vector in a register when its bytes pass through a stack slot.
//!
//! A vector type is an array of lanes in memory. Its values are copied as
//! words, built lane by lane and loaded whole for the operation, and keel
//! forwards a store only to a load of the same type. Within a block, this pass
//! gives each load from a slot whose address goes nowhere else the value that
//! the stores before it left there, whatever their types. Stores that nothing
//! reads any more are left to `dead-stores`. `vector_registers` does away with
//! the slots that are still read after that.
//!
//! A vector of 8 bytes is an `f64`, which is in both halves of the vector that
//! an operation works on. Operations that read only low halves take the vector
//! that the `f64` was the low half of.

use keel_ir::fxhash::{FxHashMap, FxHashSet};
use keel_ir::{
    BinaryOp, Block, ConvertOp, Function, InsertPoint, Inst, InstData, MemoryFlags,
    NeonIntrinsic as N, StackSlot, Type, UnaryOp, Value, ValueDef, VectorBinaryOp, VectorType,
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

pub(super) const BYTES: u32 = 16;

/// Bytes of a slot that hold `value`.
pub(super) struct Written {
    pub(super) offset: i64,
    pub(super) value: Value,
}

pub(super) fn run(f: &mut Function) -> bool {
    let touches_vector = |inst| match *f.inst_data(inst) {
        InstData::Load { ty, .. } => is_vector(ty) || ty == Type::F64,
        InstData::Store { value, .. } => is_vector(f.value_type(value)),
        InstData::VectorSplat { arg, .. } => f.value_type(arg) == Type::F64,
        _ => false,
    };
    if f.sig.returns_twice || !f.layout_insts().any(|(_, inst)| touches_vector(inst)) {
        return false;
    }
    let mut changed = byte_shuffles(f);
    changed |= expand_slot_copies(f);
    let exposed = exposed_slots(f);
    let blocks: Vec<_> = f.blocks().collect();
    for block in blocks {
        changed |= forward(f, block, &exposed);
    }
    changed |= super::vector_registers::run(f, &exposed);
    changed |= super::vector_registers::join_pairs(f);
    changed | read_low_halves(f)
}

/// Table lookups whose constant indexes move bytes within each lane, as
/// shifts or byte swaps. keel keeps a lookup in place among the loads and
/// stores around it, and these operations it moves and forwards.
fn byte_shuffles(f: &mut Function) -> bool {
    let lookups: Vec<Inst> = (f.layout_insts())
        .filter(|&(_, inst)| matches!(f.inst_data(inst), InstData::Neon { op: N::Tbl1, .. }))
        .map(|(_, inst)| inst)
        .collect();
    let mut changed = false;
    for inst in lookups {
        let InstData::Neon { ty, ref args, .. } = *f.inst_data(inst) else {
            continue;
        };
        let (table, indexes) = (args[0], args[1]);
        if ty != Type::Vector(VectorType::I8x16) {
            continue;
        }
        let Some(bytes) = constant_bytes(f, indexes) else {
            continue;
        };
        let Some(moved) = move_bytes(f, inst, table, &bytes) else {
            continue;
        };
        let result = f.inst_results(inst)[0];
        f.replace_all_uses(result, moved);
        f.remove_inst(inst);
        changed = true;
    }
    changed
}

/// The 16 bytes of a vector of constants.
fn constant_bytes(f: &Function, value: Value) -> Option<[u8; 16]> {
    let value = unnamed(f, value);
    let lane_bytes = |ty: Type| match ty {
        Type::Vector(shape) if !shape.lane_type().is_float() => shape.lane_type().bytes(),
        _ => None,
    };
    let mut bytes = [0u8; 16];
    match *definition(f, value)?.1 {
        InstData::VectorSplat { ty, arg } => {
            let size = lane_bytes(ty)? as usize;
            let lane = constant(f, arg)?;
            for (i, byte) in bytes.iter_mut().enumerate() {
                *byte = (lane >> (8 * (i % size))) as u8;
            }
        }
        InstData::VectorInsert {
            args: [vector, scalar],
            lane,
        } => {
            let size = lane_bytes(f.value_type(value))? as usize;
            bytes = constant_bytes(f, vector)?;
            let scalar = constant(f, scalar)?;
            let start = usize::from(lane) * size;
            for (i, byte) in bytes.get_mut(start..start + size)?.iter_mut().enumerate() {
                *byte = (scalar >> (8 * i)) as u8;
            }
        }
        _ => return None,
    }
    Some(bytes)
}

/// `table` with its bytes where `indexes` take them from, if they stay in
/// lanes of 2, 4 or 8 bytes and turn or reverse each the same way.
fn move_bytes(f: &mut Function, at: Inst, table: Value, indexes: &[u8; 16]) -> Option<Value> {
    for (size, shape) in [
        (2, VectorType::I16x8),
        (4, VectorType::I32x4),
        (8, VectorType::I64x2),
    ] {
        let within = |j: usize| indexes[j] as usize / size == j / size;
        if !(0..16).all(within) {
            continue;
        }
        let place = |j: usize| indexes[j] as usize % size;
        let lanes = Type::Vector(shape);
        let reversed = (0..16).all(|j| place(j) == size - 1 - j % size);
        // Byte `j` of a lane turned left by `turn` bytes comes from `j - turn`.
        let turn = (size - place(0)) % size;
        let turned = turn != 0 && (0..16).all(|j| place(j) == (j % size + size - turn) % size);
        if !(reversed || turned) {
            return None;
        }
        let value = convert(f, at, table, lanes);
        let moved = if reversed {
            insert(
                f,
                at,
                InstData::VectorUnary {
                    op: UnaryOp::Bswap,
                    arg: value,
                },
            )
        } else {
            let lane_type = shape.lane_type();
            let left = 8 * turn as i64;
            let count = |f: &mut Function, bits: i64| {
                let imm = insert(
                    f,
                    at,
                    InstData::Iconst {
                        ty: lane_type,
                        imm: bits,
                    },
                );
                insert(
                    f,
                    at,
                    InstData::VectorSplat {
                        ty: lanes,
                        arg: imm,
                    },
                )
            };
            let (by_left, by_right) = (count(f, left), count(f, 8 * size as i64 - left));
            let op = VectorBinaryOp::Shl;
            let high = insert(
                f,
                at,
                InstData::VectorBinary {
                    op,
                    args: [value, by_left],
                },
            );
            let op = VectorBinaryOp::Ushr;
            let low = insert(
                f,
                at,
                InstData::VectorBinary {
                    op,
                    args: [value, by_right],
                },
            );
            let op = VectorBinaryOp::Or;
            insert(
                f,
                at,
                InstData::VectorBinary {
                    op,
                    args: [high, low],
                },
            )
        };
        return Some(convert(f, at, moved, Type::Vector(VectorType::I8x16)));
    }
    None
}

/// The longest copy between two slots that [`expand_slot_copies`] expands.
const MAX_COPY: i64 = 256;

/// Copies whole vectors from one slot to another as loads and stores. keel
/// calls `memcpy` for more than 32 bytes, and the call takes both slots'
/// addresses, so neither stays out of memory. `transmute_copy` of an array of
/// eight blocks copies 128.
fn expand_slot_copies(f: &mut Function) -> bool {
    let copies: Vec<(Inst, Value, Value, i64)> = (f.layout_insts())
        .filter_map(|(_, inst)| {
            let InstData::Intrinsic {
                id: keel_ir::Intrinsic::Memcpy,
                args,
            } = f.inst_data(inst)
            else {
                return None;
            };
            let &[to, from, length] = args.as_slice() else {
                return None;
            };
            let length = constant(f, length)?;
            let fits = (1..=MAX_COPY).contains(&length) && length % i64::from(BYTES) == 0;
            (fits && slot_address(f, to).is_some() && slot_address(f, from).is_some())
                .then_some((inst, to, from, length))
        })
        .collect();
    let flags = MemoryFlags {
        trap_ub: !f.attrs.preserve_memory_faults,
        ..MemoryFlags::default()
    };
    let ty = Type::Vector(VectorType::I8x16);
    for &(inst, to, from, length) in &copies {
        let at = |f: &mut Function, base: Value, offset: i64| {
            let ty = Type::I64;
            let delta = insert(f, inst, InstData::Iconst { ty, imm: offset });
            let args = [base, delta];
            let op = BinaryOp::Ptradd;
            insert(f, inst, InstData::Binary { op, args })
        };
        let offsets = (0..length).step_by(BYTES as usize);
        let values: Vec<Value> = (offsets.clone())
            .map(|offset| {
                let addr = at(f, from, offset);
                insert(f, inst, InstData::Load { ty, addr, flags })
            })
            .collect();
        for (offset, value) in offsets.zip(values) {
            let addr = at(f, to, offset);
            f.insert_inst(
                InsertPoint::Before(inst),
                InstData::Store { value, addr, flags },
            );
        }
        f.remove_inst(inst);
    }
    !copies.is_empty()
}

/// Lets operations that read only the low half of a vector read it where it is.
fn read_low_halves(f: &mut Function) -> bool {
    let insts: Vec<_> = f.layout_insts().map(|(_, inst)| inst).collect();
    let mut changed = false;
    for inst in insts {
        let data = f.inst_data(inst);
        let read: std::ops::Range<usize> = match data {
            InstData::Convert {
                op: ConvertOp::SwidenLow | ConvertOp::UwidenLow,
                ..
            } => 0..1,
            InstData::Convert { .. } => continue,
            InstData::VectorExtract { arg, lane } => {
                let Type::Vector(shape) = f.value_type(*arg) else {
                    continue;
                };
                if shape.bytes() != BYTES || *lane >= shape.lanes() / 2 {
                    continue;
                }
                0..1
            }
            InstData::VectorShuffle { args, lanes } => {
                let Type::Vector(shape) = f.value_type(args[0]) else {
                    continue;
                };
                let count = shape.lanes();
                if shape.bytes() != BYTES || lanes.iter().any(|i| i % count >= count / 2) {
                    continue;
                }
                0..2
            }
            InstData::Neon { op, .. } => match op {
                N::Saddl
                | N::Uaddl
                | N::Ssubl
                | N::Usubl
                | N::Smull
                | N::Umull
                | N::Sabdl
                | N::Uabdl
                | N::Sqdmull => 0..2,
                N::Smlal
                | N::Umlal
                | N::Smlsl
                | N::Umlsl
                | N::Sabal
                | N::Uabal
                | N::Sqdmlal
                | N::Sqdmlsl => 1..3,
                N::Saddw | N::Uaddw | N::Ssubw | N::Usubw => 1..2,
                N::Fcvtl => 0..1,
                _ => continue,
            },
            _ => continue,
        };
        for at in read {
            let mut operands = Vec::new();
            f.inst_data(inst)
                .for_each_operand(|value| operands.push(value));
            let Some(&value) = operands.get(at) else {
                continue;
            };
            let Some(whole) = low_half_of(f, value) else {
                continue;
            };
            let whole = convert(f, inst, whole, f.value_type(value));
            f.replace_inst_operand(inst, value, whole);
            changed = true;
        }
    }
    changed
}

/// The vector whose low half is in both halves of `value`.
fn low_half_of(f: &Function, value: Value) -> Option<Value> {
    let InstData::VectorSplat { arg, .. } = *definition(f, unnamed(f, value))?.1 else {
        return None;
    };
    let of = f.value_type(arg);
    let (vector, 0) = extracted(f, arg)? else {
        return None;
    };
    (matches!(of, Type::F64 | Type::I64) && is_vector(f.value_type(vector))).then_some(vector)
}

pub(super) fn is_vector(ty: Type) -> bool {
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
pub(super) fn read(
    f: &mut Function,
    at: Inst,
    written: &[Written],
    offset: i64,
    ty: Type,
) -> Option<Value> {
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
            return read_word(f, at, value, offset - from.offset, ty);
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
    if !is_vector(ty) && ty != Type::F64 {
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
    Some(if ty == Type::F64 {
        lane_of(f, at, vector, ty, 0)
    } else {
        convert(f, at, vector, ty)
    })
}

/// A lane of `ty` in `vector`, whatever its own lanes are.
pub(super) fn lane_of(f: &mut Function, at: Inst, vector: Value, ty: Type, lane: u8) -> Value {
    let shape = shape_of(ty).expect("a lane's type");
    let arg = convert(f, at, vector, Type::Vector(shape));
    insert(f, at, InstData::VectorExtract { arg, lane })
}

/// The bytes of an `f64` or `i64` from `start` on as a number of type `ty`.
/// They are in vector registers on at least one side: keel's passes forward
/// the rest.
fn read_word(f: &mut Function, at: Inst, value: Value, start: i64, ty: Type) -> Option<Value> {
    let of = f.value_type(value);
    let bytes = i64::from(ty.bytes()?);
    let is_word = |ty| matches!(ty, Type::F64 | Type::I64);
    if !is_word(of) || shape_of(ty).is_none() || start % bytes != 0 {
        return None;
    }
    if of == Type::I64 && ty != Type::F64 {
        return None;
    }
    // The word may be in a vector already.
    if let Some((vector, word)) = extracted(f, value)
        && is_vector(f.value_type(vector))
    {
        let lane = (i64::from(word) * 8 + start) / bytes;
        return Some(lane_of(f, at, vector, ty, lane as u8));
    }
    if bytes == 8 {
        let op = ConvertOp::Bitcast;
        return Some(insert(f, at, InstData::Convert { op, ty, arg: value }));
    }
    let both = Type::Vector(VectorType::F64x2);
    let vector = insert(
        f,
        at,
        InstData::VectorSplat {
            ty: both,
            arg: value,
        },
    );
    Some(lane_of(f, at, vector, ty, (start / bytes) as u8))
}

/// The vector of these lanes.
pub(super) fn assemble(
    f: &mut Function,
    at: Inst,
    shape: VectorType,
    lanes: &[Value],
) -> Option<Value> {
    let ty = Type::Vector(shape);
    let same = |f: &Function, a: Value, b: Value| {
        a == b || constant(f, a).is_some_and(|a| constant(f, b) == Some(a))
    };
    if lanes.iter().all(|&lane| same(f, lane, lanes[0])) {
        return Some(insert(f, at, InstData::VectorSplat { ty, arg: lanes[0] }));
    }
    if let &[low, high] = lanes {
        let (low, high) = halves_of_product(f, low, high).unwrap_or((low, high));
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
    if let Some(vector) = constant_vector(f, at, shape, lanes) {
        return Some(vector);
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

/// A vector of integer constants, built from its two words. A table for `tbl`
/// is 16 bytes, which take 16 stores and a load through memory.
fn constant_vector(
    f: &mut Function,
    at: Inst,
    shape: VectorType,
    lanes: &[Value],
) -> Option<Value> {
    let bits = shape.lane_type().bytes()? * 8;
    if shape.lane_type().is_float() || lanes.len() as u32 * bits != BYTES * 8 {
        return None;
    }
    let mut words = [0u64; 2];
    for (i, &lane) in lanes.iter().enumerate() {
        let bit = i as u32 * bits;
        let value = constant(f, lane)? as u64 & (u64::MAX >> (64 - bits));
        words[(bit / 64) as usize] |= value << (bit % 64);
    }
    let ty = Type::I64;
    let [low, high] = words.map(|word| word as i64);
    let low_word = insert(f, at, InstData::Iconst { ty, imm: low });
    let ty = Type::Vector(VectorType::I64x2);
    let mut vector = insert(f, at, InstData::VectorSplat { ty, arg: low_word });
    if high != low {
        let ty = Type::I64;
        let high = insert(f, at, InstData::Iconst { ty, imm: high });
        let args = [vector, high];
        vector = insert(f, at, InstData::VectorInsert { args, lane: 1 });
    }
    Some(convert(f, at, vector, Type::Vector(shape)))
}

/// The words that a 128-bit number was made of, from its halves. A carry-less
/// product is such a number in Rust.
fn halves_of_product(f: &Function, low: Value, high: Value) -> Option<(Value, Value)> {
    let convert = |value, op| match *definition(f, value)?.1 {
        InstData::Convert { op: is, arg, .. } if is == op => Some(f.resolve(arg)),
        _ => None,
    };
    let shifted = |value, op| match *definition(f, value)?.1 {
        InstData::Binary { op: is, args } if is == op && constant(f, args[1]) == Some(64) => {
            Some(f.resolve(args[0]))
        }
        _ => None,
    };
    let number = convert(low, ConvertOp::Trunc)?;
    if f.value_type(number) != Type::I128
        || shifted(convert(high, ConvertOp::Trunc)?, BinaryOp::Ushr) != Some(number)
    {
        return None;
    }
    let InstData::Binary {
        op: BinaryOp::Or,
        args: [a, b],
    } = *definition(f, number)?.1
    else {
        return None;
    };
    let word =
        |value| convert(value, ConvertOp::Uext).filter(|&word| f.value_type(word) == Type::I64);
    Some((word(a)?, word(shifted(b, BinaryOp::Shl)?)?))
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

pub(super) fn convert(f: &mut Function, at: Inst, value: Value, ty: Type) -> Value {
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

pub(super) fn insert(f: &mut Function, at: Inst, data: InstData) -> Value {
    let inst = f.insert_inst(InsertPoint::Before(at), data);
    f.inst_results(inst)[0]
}

/// The 16-byte vector with lanes of `ty`.
pub(super) fn shape_of(ty: Type) -> Option<VectorType> {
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

pub(super) fn width(f: &Function, value: Value) -> Option<i64> {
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

    /// ChaCha's turn of each word by 8 bits, as a table lookup.
    #[test]
    fn a_lookup_that_turns_each_word_is_two_shifts() {
        let (changed, text) = apply(
            "func @f(ptr) {
block0(v0: ptr):
    v1 = load.i8x16 align 16 v0
    v2 = iconst.i64 433757367256023043
    v3 = vsplat.i64x2 v2
    v4 = iconst.i64 1012478749960636427
    v5 = vinsert v3, v4, 1
    v6 = bitcast.i8x16 v5
    v7 = neon_tbl1.i8x16(v1, v6)
    store align 16 v7, v0
    return
}
",
        );
        assert!(changed);
        assert!(!text.contains("neon_tbl1"), "{text}");
        assert!(text.contains("vshl") && text.contains("vushr"), "{text}");
    }

    /// A lookup that reverses the bytes of each word.
    #[test]
    fn a_lookup_that_reverses_each_word_is_a_byte_swap() {
        let (changed, text) = apply(
            "func @f(ptr) {
block0(v0: ptr):
    v1 = load.i8x16 align 16 v0
    v2 = iconst.i64 289644378169868803
    v3 = vsplat.i64x2 v2
    v4 = iconst.i64 868365760874482187
    v5 = vinsert v3, v4, 1
    v6 = bitcast.i8x16 v5
    v7 = neon_tbl1.i8x16(v1, v6)
    store align 16 v7, v0
    return
}
",
        );
        assert!(changed);
        assert!(
            text.contains("vbswap") && !text.contains("neon_tbl1"),
            "{text}"
        );
    }

    /// A copy of 48 bytes between slots, as `transmute_copy` of three blocks.
    #[test]
    fn a_copy_between_slots_is_three_vector_moves() {
        let mut module = keel_ir::parse(
            "func @f(i8x16) -> i8x16 {
    ss0 = stack_slot 48, align 16
    ss1 = stack_slot 48, align 16
block0(v0: i8x16):
    v1 = stack_addr ss0
    v2 = stack_addr ss1
    v3 = iconst.i64 48
    store align 16 v0, v1
    intrinsic memcpy(v2, v1, v3)
    v4 = load.i8x16 align 16 v2
    return v4
}
",
        )
        .unwrap();
        let f = &mut module.functions[0];
        assert!(expand_slot_copies(f));
        let text = f.to_string();
        assert!(!text.contains("memcpy"), "{text}");
        assert_eq!(text.matches("load.i8x16").count(), 4, "{text}");
        keel_ir::verify_module(&module).unwrap();
    }

    /// Four different words make a table in two constants, not in memory.
    #[test]
    fn lanes_of_constants_are_one_vector_of_two_words() {
        let (changed, text) = apply(
            "func @f(i32x4) -> i32x4 {
    ss0 = stack_slot 16, align 16
block0(v0: i32x4):
    v1 = stack_addr ss0
    v2 = iconst.i64 4
    v3 = iconst.i64 8
    v4 = iconst.i64 12
    v5 = ptradd v1, v2
    v6 = ptradd v1, v3
    v7 = ptradd v1, v4
    v8 = iconst.i32 1
    v9 = iconst.i32 2
    v10 = iconst.i32 3
    v11 = iconst.i32 4
    store align 4 v8, v1
    store align 4 v9, v5
    store align 4 v10, v6
    store align 4 v11, v7
    v12 = load.i32x4 align 16 v1
    v13 = viadd v12, v0
    return v13
}
",
        );
        assert!(changed);
        assert!(!text.contains("stack_addr"), "{text}");
        assert!(text.contains("iconst.i64 8589934593"), "{text}");
        assert!(text.contains("iconst.i64 17179869187"), "{text}");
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
        // Another store writes part of it on the way, the part that is read.
        let (_, after) = apply(&text("    store align 8 v2, v3\n"));
        assert!(!after.contains("stack_addr"), "{after}");
        assert!(after.contains("= iconst.i64 16\n    return"), "{after}");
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
        let (_, text) = apply(half);
        assert!(text.contains("vinsert"), "{text}");
        let (changed, text) = apply(shared);
        assert!(!changed, "{text}");
        assert!(text.contains("load.i8x16"), "{text}");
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
