//! Remove stores to stack bytes that nothing reads afterwards.
//!
//! A value that moves from one place to the next leaves a copy in each stack
//! slot on its way. Once its readers take the value itself, the copies are only
//! written. keel removes such a store when it promotes the field, and it keeps
//! fields of vectors, fields that are read and written in different types, and
//! blocks of memory. This pass follows the bytes instead: backwards through the
//! function, it keeps track of which bytes of a slot something still reads. It
//! looks only at slots whose address goes nowhere else.

use super::vector_slots::{constant, slot_address};
use keel_ir::fxhash::{FxHashMap, FxHashSet};
use keel_ir::{
    BinaryOp, Block, EntityRef, Function, Inst, InstData, Intrinsic, StackSlot, Type, Value,
};
use keel_opt::{OptimizationContext, Pass};

pub(crate) struct DeadStores;

impl Pass for DeadStores {
    fn name(&self) -> &'static str {
        "dead-stores"
    }

    fn description(&self) -> &'static str {
        "remove stores to stack bytes that nothing reads afterwards"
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

/// Words of liveness, over all blocks, up to which the pass follows control
/// flow. Past it, a byte that is read anywhere counts as read everywhere.
const MAX_WORDS: usize = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Read,
    Write,
    /// The bytes have no value before or after.
    Reset,
}

/// What an instruction does to some bytes of a slot.
#[derive(Clone, Copy)]
struct Access {
    slot: StackSlot,
    start: i64,
    end: i64,
    kind: Kind,
}

fn run(f: &mut Function) -> bool {
    if f.num_stack_slots() == 0
        || f.sig.returns_twice
        || !f.debug_vars.is_empty()
        || f.callees().any(|(_, callee)| callee.sig.returns_twice)
    {
        return false;
    }
    let Some(exposed) = exposed_slots(f) else {
        return false;
    };
    let mut accesses: FxHashMap<Inst, [Option<Access>; 2]> = FxHashMap::default();
    let mut edges: FxHashMap<StackSlot, Vec<i64>> = FxHashMap::default();
    let mut written = false;
    for (_, inst) in f.layout_insts() {
        let mut found = accesses_of(f, inst);
        for access in &mut found {
            let Some(Access {
                slot,
                start,
                end,
                kind,
            }) = *access
            else {
                continue;
            };
            if exposed.contains(&slot) {
                *access = None;
                continue;
            }
            match kind {
                Kind::Read => edges.entry(slot).or_default().extend([start, end]),
                Kind::Write => written = true,
                Kind::Reset => {}
            }
        }
        if found.iter().any(Option::is_some) {
            accesses.insert(inst, found);
        }
    }
    if !written {
        return false;
    }
    let mut parts = Parts::default();
    for (slot, mut edges) in edges {
        edges.sort_unstable();
        edges.dedup();
        let first = parts.count;
        parts.count += edges.len() - 1;
        parts.slots.insert(slot, (first, edges));
    }
    let blocks: Vec<Block> = f.blocks().collect();
    let live_out = live_out(f, &blocks, &accesses, &parts);
    let mut changed = false;
    let mut live = Bits::new(parts.count);
    for (at, &block) in blocks.iter().enumerate() {
        match &live_out {
            Some(all) => live.0.copy_from_slice(&all[at].0),
            None => live.0.fill(u64::MAX),
        }
        let mut dead = Vec::new();
        for &inst in f.block_insts(block).iter().rev() {
            let Some(found) = accesses.get(&inst) else {
                continue;
            };
            let writes = found.iter().flatten().find(|a| a.kind == Kind::Write);
            if let Some(write) = writes
                && !parts.touched(write).any(|part| live.get(part))
            {
                dead.push(inst);
                continue;
            }
            // Without the order of blocks, a write says nothing about others.
            if live_out.is_some() {
                parts.step(found, &mut live);
            }
        }
        if !dead.is_empty() {
            dead.reverse();
            f.remove_insts(block, &dead);
            changed = true;
        }
    }
    changed
}

/// The bytes of each slot, cut wherever a read starts or ends.
#[derive(Default)]
struct Parts {
    /// The number of the slot's first part, and the cuts.
    slots: FxHashMap<StackSlot, (usize, Vec<i64>)>,
    count: usize,
}

impl Parts {
    /// The parts that `access` overlaps.
    fn touched(&self, access: &Access) -> impl Iterator<Item = usize> + use<'_> {
        let &Access { start, end, .. } = access;
        let (first, cuts) = match self.slots.get(&access.slot) {
            Some((first, cuts)) => (*first, &cuts[..]),
            None => (0, &[][..]),
        };
        cuts.windows(2)
            .enumerate()
            .filter(move |(_, part)| part[0] < end && start < part[1])
            .map(move |(at, _)| first + at)
    }

    /// The parts that `access` covers whole.
    fn covered(&self, access: &Access) -> impl Iterator<Item = usize> + use<'_> {
        let &Access { start, end, .. } = access;
        let (first, cuts) = match self.slots.get(&access.slot) {
            Some((first, cuts)) => (*first, &cuts[..]),
            None => (0, &[][..]),
        };
        cuts.windows(2)
            .enumerate()
            .filter(move |(_, part)| start <= part[0] && part[1] <= end)
            .map(move |(at, _)| first + at)
    }

    /// Turns the bytes that are live after an instruction into those that are
    /// live before it.
    fn step(&self, accesses: &[Option<Access>; 2], live: &mut Bits) {
        for access in accesses.iter().flatten() {
            if access.kind != Kind::Read {
                self.covered(access).for_each(|part| live.clear(part));
            }
        }
        for access in accesses.iter().flatten() {
            if access.kind == Kind::Read {
                self.touched(access).for_each(|part| live.set(part));
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Bits(Vec<u64>);

impl Bits {
    fn new(count: usize) -> Self {
        Self(vec![0; count.div_ceil(64)])
    }

    fn get(&self, at: usize) -> bool {
        self.0[at / 64] & 1 << (at % 64) != 0
    }

    fn set(&mut self, at: usize) {
        self.0[at / 64] |= 1 << (at % 64);
    }

    fn clear(&mut self, at: usize) {
        self.0[at / 64] &= !(1 << (at % 64));
    }
}

/// The parts that are live at the end of each block.
fn live_out(
    f: &Function,
    blocks: &[Block],
    accesses: &FxHashMap<Inst, [Option<Access>; 2]>,
    parts: &Parts,
) -> Option<Vec<Bits>> {
    if parts.count.div_ceil(64) * blocks.len() > MAX_WORDS {
        return None;
    }
    let mut index = vec![usize::MAX; f.num_blocks()];
    for (at, block) in blocks.iter().enumerate() {
        index[block.index()] = at;
    }
    let mut preds = vec![Vec::new(); blocks.len()];
    for (at, &block) in blocks.iter().enumerate() {
        let last = f.block_insts(block).last();
        for dest in last.map_or(&[][..], |&last| f.inst_data(last).branch_dests()) {
            preds[index[dest.block.index()]].push(at);
        }
    }
    let mut out = vec![Bits::new(parts.count); blocks.len()];
    let mut pending: Vec<usize> = (0..blocks.len()).collect();
    let mut queued = vec![true; blocks.len()];
    while let Some(at) = pending.pop() {
        queued[at] = false;
        let mut live = out[at].clone();
        for inst in f.block_insts(blocks[at]).iter().rev() {
            if let Some(found) = accesses.get(inst) {
                parts.step(found, &mut live);
            }
        }
        for &pred in &preds[at] {
            let before = &mut out[pred].0;
            let mut grew = false;
            for (word, &more) in before.iter_mut().zip(&live.0) {
                grew |= more & !*word != 0;
                *word |= more;
            }
            if grew && !std::mem::replace(&mut queued[pred], true) {
                pending.push(pred);
            }
        }
    }
    Some(out)
}

/// What `inst` does to slots, when it uses them in no other way.
fn accesses_of(f: &Function, inst: Inst) -> [Option<Access>; 2] {
    let access = |addr: Value, bytes: i64, kind: Kind| {
        let (slot, start) = slot_address(f, addr)?;
        let end = start.checked_add(bytes)?;
        let size = i64::from(f.stack_slot(slot).size);
        (start >= 0 && bytes > 0 && end <= size).then_some(Access {
            slot,
            start,
            end,
            kind,
        })
    };
    match f.inst_data(inst) {
        &InstData::Load { ty, addr, flags } if !flags.volatile => {
            [bytes_of(ty).and_then(|b| access(addr, b, Kind::Read)), None]
        }
        &InstData::Store { value, addr, flags } if !flags.volatile => {
            let bytes = bytes_of(f.value_type(value));
            [bytes.and_then(|b| access(addr, b, Kind::Write)), None]
        }
        InstData::Intrinsic { id, args } => match id {
            Intrinsic::Memcpy | Intrinsic::Memmove => match constant(f, args[2]) {
                Some(bytes) => [
                    access(args[0], bytes, Kind::Write),
                    access(args[1], bytes, Kind::Read),
                ],
                None => [None; 2],
            },
            Intrinsic::Memset => match constant(f, args[2]) {
                Some(bytes) => [access(args[0], bytes, Kind::Write), None],
                None => [None; 2],
            },
            _ => {
                let slot = f.lifetime_marker_slot(inst);
                let reset = slot.map(|slot| Access {
                    slot,
                    start: 0,
                    end: i64::from(f.stack_slot(slot).size),
                    kind: Kind::Reset,
                });
                [reset, None]
            }
        },
        _ => [None; 2],
    }
}

fn bytes_of(ty: Type) -> Option<i64> {
    match ty {
        Type::Ptr => Some(8),
        ty => ty.bytes().map(i64::from),
    }
}

/// The slots that an instruction uses in a way that [`accesses_of`] does not
/// describe, or `None` when one can read the whole frame.
fn exposed_slots(f: &Function) -> Option<FxHashSet<StackSlot>> {
    let mut exposed = FxHashSet::default();
    for (_, inst) in f.layout_insts() {
        let data = f.inst_data(inst);
        if let InstData::Intrinsic {
            id: Intrinsic::FrameAddress | Intrinsic::StackSave | Intrinsic::StackRestore,
            ..
        } = data
        {
            return None;
        }
        if let InstData::Binary {
            op: BinaryOp::Ptradd,
            args: [_, delta],
        } = *data
            && constant(f, delta).is_some()
        {
            // Whatever uses the sum counts.
            continue;
        }
        let mut found = accesses_of(f, inst).map(|access| access.map(|access| access.slot));
        data.for_each_operand(|value| {
            let Some((slot, _)) = slot_address(f, value) else {
                return;
            };
            match found.iter_mut().find(|known| **known == Some(slot)) {
                Some(known) => *known = None,
                None => drop(exposed.insert(slot)),
            }
        });
    }
    Some(exposed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stores that are left, by the value they store.
    fn stores(body: &str) -> Vec<String> {
        let text = format!(
            "decl @use(ptr)
func @f(ptr, i64, i32x4) -> i64 {{
    ss0 = stack_slot 32, align 16
    ss1 = stack_slot 32, align 16
block0(v0: ptr, v1: i64, v2: i32x4):
    v3 = stack_addr ss0
    v4 = stack_addr ss1
    v5 = iconst.i64 8
    v6 = ptradd v3, v5
    v7 = iconst.i64 32
{body}}}"
        );
        let mut module = keel_ir::parse(&text).unwrap();
        keel_ir::verify_module(&module).unwrap();
        let before = module.functions[0].to_string();
        let changed = run(&mut module.functions[0]);
        keel_ir::verify_module(&module).unwrap();
        let after = module.functions[0].to_string();
        assert_eq!(changed, before != after);
        let writes = |line: &&str| line.starts_with("store") || line.contains("mem");
        after
            .lines()
            .map(str::trim)
            .filter(writes)
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn stores_that_nothing_reads_go() {
        let left = stores(
            "    store v2, v3
    store v1, v6
    store v1, v4
    v8 = load.i64 v4
    return v8
",
        );
        assert_eq!(left, ["store v1, v4"]);
    }

    #[test]
    fn a_read_keeps_the_stores_whose_bytes_it_takes() {
        // The vector covers both words, the word at 8 replaces half of it.
        let left = stores(
            "    store v2, v3
    store v1, v6
    v8 = load.i64 v3
    v9 = load.i64 v6
    v10 = iadd v8, v9
    return v10
",
        );
        assert_eq!(left, ["store v2, v3", "store v1, v6"]);
        let left = stores(
            "    store v2, v3
    store v1, v6
    v8 = load.i64 v6
    return v8
",
        );
        assert_eq!(left, ["store v1, v6"]);
    }

    #[test]
    fn a_store_lives_on_the_paths_that_read_it() {
        let left = stores(
            "    store v1, v3
    brif v1, block1, block2
block1:
    store v7, v3
    jump block3
block2:
    store v5, v3
    jump block3
block3:
    v8 = load.i64 v3
    return v8
",
        );
        assert_eq!(left, ["store v7, v3", "store v5, v3"]);
    }

    #[test]
    fn a_loop_reads_what_the_iteration_before_stored() {
        let left = stores(
            "    store v1, v3
    store v1, v4
    jump block1(v1)
block1(v8: i64):
    v9 = load.i64 v3
    v10 = iadd v8, v9
    store v10, v3
    store v10, v4
    brif v10, block1(v10), block2
block2:
    return v10
",
        );
        assert_eq!(left, ["store v1, v3", "store v10, v3"]);
    }

    #[test]
    fn an_address_that_goes_elsewhere_keeps_every_store() {
        for escape in [
            "call @use(v3)",
            "store v3, v0",
            "v8 = load.i64 volatile v3",
            "v8 = ptradd v3, v1\n    v9 = load.i64 v8",
            "intrinsic memcpy(v0, v3, v1)",
        ] {
            let left = stores(&format!(
                "    store v1, v3
    {escape}
    store v1, v3
    return v1
"
            ));
            let kept = left.iter().filter(|line| *line == "store v1, v3").count();
            assert_eq!(kept, 2, "{escape}: {left:?}");
        }
    }

    #[test]
    fn blocks_of_memory_are_read_and_written() {
        let left = stores(
            "    store v1, v3
    intrinsic memcpy(v4, v3, v7)
    store v2, v3
    v8 = load.i64 v4
    return v8
",
        );
        assert_eq!(left, ["store v1, v3", "intrinsic memcpy(v4, v3, v7)"]);
        let left = stores(
            "    store v1, v3
    intrinsic memcpy(v4, v3, v7)
    return v1
",
        );
        assert_eq!(left, [""; 0]);
    }

    #[test]
    fn a_new_lifetime_reads_nothing_of_the_old() {
        let left = stores(
            "    store v1, v3
    intrinsic lifetime_end(v3)
    intrinsic lifetime_start(v3)
    store v5, v3
    v8 = load.i64 v3
    return v8
",
        );
        assert_eq!(left, ["store v5, v3"]);
    }
}
