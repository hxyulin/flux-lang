//! Unroll or vectorize a loop completely when it runs a few steps, known
//! before it starts.
//!
//! RustCrypto's ciphers and hashes keep their state in small arrays of vectors
//! and walk them with loops of 4 to 16 steps. While a loop indexes an array in a
//! stack slot, the whole slot stays in memory. Once every step has its own copy
//! of the loop's blocks, each access has a constant offset, and the slot passes
//! keep the array in registers. A loop over the bytes of a block, such as an
//! exclusive or of two blocks, becomes one vector operation per 16 bytes
//! instead: keel's vectorizer leaves a loop of a known count shorter than four
//! vectors alone.
//!
//! The pass runs a loop step by step on what it knows of its values: constants,
//! and addresses at constant offsets from a slot or from a pointer the loop does
//! not change. It stops at the first step that cannot go back to the header,
//! and gives up after [`MAX_STEPS`]. Branches it can decide become jumps in the
//! copies; the others stay.

use keel_ir::dominators::{ControlFlowGraph, DominatorTree};
use keel_ir::fxhash::{FxHashMap, FxHashSet};
use keel_ir::{
    BinaryOp, Block, BlockCall, ConvertOp, Function, Inst, InstData, IntCC, OverflowOp, StackSlot,
    Type, UnaryOp, Value, ValueDef, VectorBinaryOp, VectorType,
};
use keel_opt::{OptimizationContext, Pass};

use super::thread_jumps::replace;
use super::vector_slots::BYTES;

/// Before vectorization, the pass leaves loops with calls, which later rounds
/// may inline, and loops over small numbers, which keel may vectorize.
pub(crate) struct ShortLoops {
    pub(crate) late: bool,
}

impl Pass for ShortLoops {
    fn name(&self) -> &'static str {
        if self.late {
            "unroll-short-loops-late"
        } else {
            "unroll-short-loops"
        }
    }

    fn description(&self) -> &'static str {
        "unroll or vectorize a loop of a few known steps"
    }

    fn run(&self, f: &mut Function, _: &OptimizationContext) -> bool {
        run(f, self.late)
    }

    fn deterministic(&self) -> bool {
        true
    }

    fn parallel_function_pass(&self) -> bool {
        true
    }
}

/// Steps that the pass follows a loop for, to vectorize it.
const MAX_STEPS: usize = 64;
/// Steps of a loop that the pass copies.
const MAX_UNROLLED: usize = 16;
const MAX_BLOCKS: usize = 32;
/// Instructions in all copies of one loop, not counting those whose results
/// the pass knows, and that therefore disappear.
const MAX_COPIED: usize = 400;
/// Instructions that all copies in one function may add.
const MAX_GROWTH: usize = 2400;
const MAX_FUNCTION: usize = 40_000;
/// Loops changed in one function by one run.
const MAX_LOOPS: usize = 64;

fn run(f: &mut Function, late: bool) -> bool {
    if f.num_insts() > MAX_FUNCTION
        || f.sig.returns_twice
        || f.debug_return.is_some()
        || f.debug_loc.is_some()
        || !f.debug_vars.is_empty()
        || !has_back_jump(f)
    {
        return false;
    }
    let mut budget = MAX_GROWTH;
    let mut changed = false;
    for _ in 0..MAX_LOOPS {
        let cfg = ControlFlowGraph::compute(f);
        let dominators = DominatorTree::compute(f, &cfg);
        // The repair of values used after the loop walks predecessors, and an
        // unreachable one has no value to give.
        if dominators.rpo().len() != f.blocks().count() {
            return changed;
        }
        let exposed = escaped_slots(f);
        let Some((lp, plan, action)) = loops(f, &cfg, &dominators).into_iter().find_map(|lp| {
            let plan = simulate(f, &lp)?;
            let action = choose(f, &lp, &plan, &exposed, late, budget)?;
            Some((lp, plan, action))
        }) else {
            return changed;
        };
        let mut trial = f.clone();
        let done = match &action {
            Action::Vectorize(lanes) => vectorize(&mut trial, &lp, &plan, lanes),
            Action::Unroll => unroll(&mut trial, &lp, &plan),
        };
        if !done {
            return changed;
        }
        *f = trial;
        if let Action::Unroll = action {
            budget -= plan.cost;
        }
        changed = true;
    }
    changed
}

enum Action {
    Vectorize(Lanes),
    Unroll,
}

fn choose(
    f: &Function,
    lp: &Loop,
    plan: &Plan,
    exposed: &FxHashSet<StackSlot>,
    late: bool,
    budget: usize,
) -> Option<Action> {
    if let Some(lanes) = lanes(f, lp, plan, exposed) {
        return Some(Action::Vectorize(lanes));
    }
    let fits = plan.steps.len() <= MAX_UNROLLED && plan.cost <= MAX_COPIED.min(budget);
    // Before vectorization, a later round may inline the calls, and keel may
    // vectorize a loop over small numbers in one or two blocks.
    let waits = !late && (plan.calls || (plan.small && lp.blocks.len() <= 2));
    (fits && plan.indexes && !waits).then_some(Action::Unroll)
}

/// Whether some branch goes to a block before its own, as a loop's must.
fn has_back_jump(f: &Function) -> bool {
    let mut seen = FxHashSet::default();
    f.blocks().any(|block| {
        seen.insert(block);
        let last = f.block_insts(block).last();
        last.is_some_and(|&last| {
            (f.inst_data(last).branch_dests().iter()).any(|dest| seen.contains(&dest.block))
        })
    })
}

struct Loop {
    header: Block,
    /// In reverse postorder, so the header comes first and every other block
    /// after the blocks that branch to it.
    blocks: Vec<Block>,
    inside: FxHashSet<Block>,
    /// The edges from outside to the header.
    entries: Vec<(Inst, usize)>,
}

/// The innermost loops of `f`, by the reverse postorder of their headers.
fn loops(f: &Function, cfg: &ControlFlowGraph, dominators: &DominatorTree) -> Vec<Loop> {
    let order = dominators.rpo();
    let position: FxHashMap<Block, usize> =
        order.iter().enumerate().map(|(i, &b)| (b, i)).collect();
    let mut found = Vec::new();
    'headers: for &header in order {
        let latches: Vec<Block> = (cfg.preds(header).iter())
            .copied()
            .filter(|&pred| dominators.dominates(header, pred))
            .collect();
        if latches.is_empty() || f.entry_block() == Some(header) {
            continue;
        }
        let mut inside = FxHashSet::default();
        inside.insert(header);
        let mut work = latches;
        while let Some(block) = work.pop() {
            if inside.insert(block) {
                if inside.len() > MAX_BLOCKS {
                    continue 'headers;
                }
                work.extend(cfg.preds(block));
            }
        }
        let mut blocks: Vec<Block> = inside.iter().copied().collect();
        blocks.sort_by_key(|block| position[block]);
        // Only back edges to the header: no loop inside this one.
        for &block in &blocks {
            let Some(&last) = f.block_insts(block).last() else {
                continue 'headers;
            };
            if matches!(
                f.inst_data(last),
                InstData::Invoke { .. } | InstData::X86RflagsRegion { .. }
            ) {
                continue 'headers;
            }
            for &succ in cfg.succs(block) {
                if inside.contains(&succ) && succ != header && position[&succ] <= position[&block] {
                    continue 'headers;
                }
            }
            if block != header && cfg.preds(block).iter().any(|pred| !inside.contains(pred)) {
                continue 'headers;
            }
        }
        let mut entries = Vec::new();
        for &pred in cfg.preds(header) {
            if inside.contains(&pred) {
                continue;
            }
            let last = *f.block_insts(pred).last().expect("a terminator");
            let data = f.inst_data(last);
            if !matches!(
                data,
                InstData::Jump { .. } | InstData::Brif { .. } | InstData::Switch { .. }
            ) {
                continue 'headers;
            }
            for (index, dest) in data.branch_dests().iter().enumerate() {
                if dest.block == header && !entries.contains(&(last, index)) {
                    entries.push((last, index));
                }
            }
        }
        found.push(Loop {
            header,
            blocks,
            inside,
            entries,
        });
    }
    found
}

/// What the pass knows of a value in one step.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Known {
    /// An integer, sign-extended from its type as keel's constants are.
    Int(i64),
    Addr(Base, i64),
    /// A value from outside the loop, which a parameter may pass on unchanged.
    Same(Value),
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Base {
    Slot(StackSlot),
    /// A pointer from outside the loop.
    Pointer(Value),
}

struct Step {
    live: FxHashSet<Block>,
    /// The destination that a branch takes, where its condition is known.
    taken: FxHashMap<Inst, usize>,
}

struct Plan {
    steps: Vec<Step>,
    /// Instructions that copies of all steps keep.
    cost: usize,
    /// Whether an access reaches a stack slot at an offset that changes from
    /// step to step.
    indexes: bool,
    /// Whether such an access is of a number of at most 4 bytes.
    small: bool,
    calls: bool,
    /// Whether some branch has a condition that the pass does not know.
    branches: bool,
    /// Each load's and store's address, in the steps it ran in.
    accesses: FxHashMap<Inst, Vec<(usize, Known)>>,
    /// The steps in which an instruction had a result the pass did not know.
    unknown: FxHashMap<Inst, Vec<usize>>,
    /// What each value of the loop is in all steps it is defined in.
    joined: FxHashMap<Value, Known>,
    /// The values of the last step.
    last: FxHashMap<Value, Known>,
    /// The edges that the last step leaves the loop by.
    exits: Vec<(Inst, usize)>,
}

fn simulate(f: &Function, lp: &Loop) -> Option<Plan> {
    let mut outside = FxHashMap::default();
    let empty = FxHashMap::default();
    let mut params: Option<Vec<Known>> = None;
    for &(inst, index) in &lp.entries {
        let dest = &f.inst_data(inst).branch_dests()[index];
        let args = (dest.args.iter())
            .map(|&arg| known(f, lp, &empty, &mut outside, arg))
            .collect();
        join(&mut params, args);
    }
    let mut params = params?;
    let mut plan = Plan {
        steps: Vec::new(),
        cost: 0,
        indexes: false,
        small: false,
        calls: false,
        branches: false,
        accesses: FxHashMap::default(),
        unknown: FxHashMap::default(),
        joined: FxHashMap::default(),
        last: FxHashMap::default(),
        exits: Vec::new(),
    };
    for step in 0..MAX_STEPS {
        let mut values: FxHashMap<Value, Known> = FxHashMap::default();
        values.extend(f.block_params(lp.header).iter().copied().zip(params));
        let mut incoming: FxHashMap<Block, Vec<Known>> = FxHashMap::default();
        let mut live = FxHashSet::default();
        live.insert(lp.header);
        let mut taken = FxHashMap::default();
        let mut next: Option<Vec<Known>> = None;
        let mut exits = Vec::new();
        for &block in &lp.blocks {
            if !live.contains(&block) {
                continue;
            }
            if block != lp.header {
                let args = incoming.remove(&block).expect("a live block has arguments");
                values.extend(f.block_params(block).iter().copied().zip(args));
            }
            let (&last, body) = f.block_insts(block).split_last()?;
            for &inst in body {
                let data = f.inst_data(inst);
                plan.calls |= calls(f, data);
                let mut value = |v| known(f, lp, &values, &mut outside, v);
                let results = evaluate(f, inst, &mut value);
                let access = match *data {
                    InstData::Load { addr, ty, .. } => Some((addr, ty)),
                    InstData::Store { addr, value, .. } => Some((addr, f.value_type(value))),
                    _ => None,
                };
                if let Some((addr, ty)) = access {
                    let at = value(addr);
                    let seen = plan.accesses.entry(inst).or_default();
                    if let (Known::Addr(base, _), Some(&(_, first))) = (at, seen.first())
                        && first != at
                        && slot_of(f, base).is_some()
                    {
                        plan.indexes = true;
                        plan.small |= ty.bytes().is_some_and(|bytes| bytes <= 4) && !ty.is_vector();
                    }
                    seen.push((step, at));
                }
                let outputs = f.inst_results(inst);
                if outputs.is_empty() || results[0] == Known::Unknown {
                    plan.cost += 1;
                }
                if outputs
                    .iter()
                    .zip(&results)
                    .any(|(_, &known)| known == Known::Unknown)
                {
                    plan.unknown.entry(inst).or_default().push(step);
                }
                values.extend(outputs.iter().copied().zip(results));
            }
            let data = f.inst_data(last);
            let mut value = |v| known(f, lp, &values, &mut outside, v);
            let choice = match *data {
                InstData::Jump { .. } => Some(0),
                InstData::Brif { cond, .. } => match value(cond) {
                    Known::Int(c) => Some(usize::from(c == 0)),
                    _ => None,
                },
                InstData::Switch { arg, ref cases, .. } => match value(arg) {
                    Known::Int(c) => {
                        let ty = f.value_type(arg);
                        let case = cases.iter().position(|&case| ty.canonical_imm(case) == c);
                        Some(case.map_or(0, |case| case + 1))
                    }
                    _ => None,
                },
                InstData::Return { .. }
                | InstData::Trap
                | InstData::ReturnCall { .. }
                | InstData::ReturnCallIndirect { .. } => {
                    plan.branches = true;
                    None
                }
                _ => return None,
            };
            if matches!(data, InstData::Brif { .. } | InstData::Switch { .. }) {
                match choice {
                    Some(choice) => {
                        taken.insert(last, choice);
                    }
                    None => {
                        plan.cost += 1;
                        plan.branches = true;
                    }
                }
            }
            for (index, dest) in data.branch_dests().iter().enumerate() {
                if choice.is_some_and(|choice| choice != index) {
                    continue;
                }
                let args = dest.args.iter().map(|&arg| value(arg)).collect();
                if dest.block == lp.header {
                    join(&mut next, args);
                } else if lp.inside.contains(&dest.block) {
                    live.insert(dest.block);
                    let mut joined = incoming.remove(&dest.block);
                    join(&mut joined, args);
                    incoming.insert(dest.block, joined.expect("joined arguments"));
                } else {
                    exits.push((last, index));
                }
            }
        }
        for (&value, &known) in &values {
            plan.joined
                .entry(value)
                .and_modify(|joined| {
                    if *joined != known {
                        *joined = Known::Unknown;
                    }
                })
                .or_insert(known);
        }
        plan.steps.push(Step { live, taken });
        if plan.cost > 4 * MAX_COPIED {
            return None;
        }
        match next {
            Some(next) => params = next,
            None => {
                plan.last = values;
                plan.exits = exits;
                return Some(plan);
            }
        }
    }
    None
}

/// Whether `data` calls a function that a later round may inline.
fn calls(f: &Function, data: &InstData) -> bool {
    match data {
        InstData::Call { func, .. } => {
            let attrs = &f.callee(*func).attrs;
            !(attrs.cold || attrs.noreturn || attrs.noinline)
        }
        InstData::CallIndirect { .. } => true,
        _ => false,
    }
}

fn join(into: &mut Option<Vec<Known>>, args: Vec<Known>) {
    match into {
        None => *into = Some(args),
        Some(known) => {
            for (known, arg) in known.iter_mut().zip(args) {
                if *known != arg {
                    *known = Known::Unknown;
                }
            }
        }
    }
}

fn defined_inside(f: &Function, lp: &Loop, value: Value) -> bool {
    match f.value_def(value) {
        ValueDef::Result(inst, _) => lp.inside.contains(&f.inst_block(inst)),
        ValueDef::Param(block, _) => lp.inside.contains(&block),
        ValueDef::Alias(_) => false,
    }
}

fn known(
    f: &Function,
    lp: &Loop,
    values: &FxHashMap<Value, Known>,
    outside: &mut FxHashMap<Value, Known>,
    value: Value,
) -> Known {
    let value = f.resolve(value);
    if let Some(&known) = values.get(&value) {
        return known;
    }
    if defined_inside(f, lp, value) {
        return Known::Unknown;
    }
    if let Some(&known) = outside.get(&value) {
        return known;
    }
    let pointer = if f.value_type(value) == Type::Ptr {
        Known::Addr(Base::Pointer(value), 0)
    } else {
        Known::Same(value)
    };
    let result = match f.value_def(value) {
        ValueDef::Result(inst, 0) => match *f.inst_data(inst) {
            InstData::Iconst { imm, .. } => Known::Int(imm),
            InstData::StackAddr { slot } => Known::Addr(Base::Slot(slot), 0),
            InstData::Binary {
                op: BinaryOp::Ptradd,
                args,
            } => match (
                known(f, lp, values, outside, args[0]),
                known(f, lp, values, outside, args[1]),
            ) {
                (Known::Addr(base, offset), Known::Int(by)) => {
                    Known::Addr(base, offset.wrapping_add(by))
                }
                _ => pointer,
            },
            _ => pointer,
        },
        _ => pointer,
    };
    outside.insert(value, result);
    result
}

/// The bits of an integer type, if the pass computes with it.
fn bits(ty: Type) -> Option<u32> {
    match ty {
        Type::I8 | Type::I16 | Type::I32 | Type::I64 => Some(ty.bytes()? * 8),
        _ => None,
    }
}

fn unsigned(x: i64, bits: u32) -> u64 {
    (x as u64) & (u64::MAX >> (64 - bits))
}

/// What the instruction's results are, as far as the pass knows.
fn evaluate(f: &Function, inst: Inst, value: &mut impl FnMut(Value) -> Known) -> [Known; 2] {
    use Known::{Addr, Int, Unknown};
    let result_type = || f.value_type(f.inst_results(inst)[0]);
    let first = match *f.inst_data(inst) {
        InstData::Iconst { imm, .. } => Int(imm),
        InstData::StackAddr { slot } => Addr(Base::Slot(slot), 0),
        InstData::Binary { op, args } => match (op, value(args[0]), value(args[1])) {
            (BinaryOp::Ptradd, Addr(base, offset), Int(by)) => Addr(base, offset.wrapping_add(by)),
            (_, Int(a), Int(b)) => binary(op, result_type(), a, b).map_or(Unknown, Int),
            _ => Unknown,
        },
        InstData::Unary {
            op: UnaryOp::Ineg,
            arg,
        } => match value(arg) {
            Int(x) => Int(result_type().canonical_imm(x.wrapping_neg())),
            _ => Unknown,
        },
        InstData::Icmp { cond, args } => {
            let ty = f.value_type(args[0]);
            match (value(args[0]), value(args[1])) {
                (Int(a), Int(b)) => {
                    bits(ty).map_or(Unknown, |bits| Int(i64::from(compare(cond, bits, a, b))))
                }
                (Addr(x, a), Addr(y, b)) if x == y => Int(i64::from(compare(cond, 64, a, b))),
                _ => Unknown,
            }
        }
        InstData::Select { args } => match value(args[0]) {
            Int(c) => value(args[if c != 0 { 1 } else { 2 }]),
            _ => {
                let (a, b) = (value(args[1]), value(args[2]));
                if a == b { a } else { Unknown }
            }
        },
        InstData::Convert { op, ty, arg } => match (op, value(arg), bits(ty)) {
            (ConvertOp::Uext, Int(x), Some(_)) => match bits(f.value_type(arg)) {
                Some(from) => Int(ty.canonical_imm(unsigned(x, from) as i64)),
                None => Unknown,
            },
            (ConvertOp::Sext, Int(x), Some(_)) => Int(x),
            (ConvertOp::Trunc, Int(x), Some(_)) => Int(ty.canonical_imm(x)),
            _ => Unknown,
        },
        InstData::Overflow { op, args } => {
            let ty = f.value_type(args[0]);
            return match (value(args[0]), value(args[1]), bits(ty)) {
                (Int(a), Int(b), Some(bits)) => {
                    let (result, overflows) = overflow(op, bits, a, b);
                    [Int(ty.canonical_imm(result)), Int(i64::from(overflows))]
                }
                _ => [Unknown, Unknown],
            };
        }
        _ => Unknown,
    };
    [first, Unknown]
}

fn binary(op: BinaryOp, ty: Type, a: i64, b: i64) -> Option<i64> {
    let bits = bits(ty)?;
    let (ua, ub) = (unsigned(a, bits), unsigned(b, bits));
    let shift = (ub % u64::from(bits)) as u32;
    let result = match op {
        BinaryOp::Iadd => a.wrapping_add(b),
        BinaryOp::Isub => a.wrapping_sub(b),
        BinaryOp::Imul => a.wrapping_mul(b),
        BinaryOp::And => a & b,
        BinaryOp::Or => a | b,
        BinaryOp::Xor => a ^ b,
        BinaryOp::Shl => (ua << shift) as i64,
        BinaryOp::Ushr => (ua >> shift) as i64,
        BinaryOp::Sshr => a >> shift,
        BinaryOp::Udiv if ub != 0 => (ua / ub) as i64,
        BinaryOp::Urem if ub != 0 => (ua % ub) as i64,
        BinaryOp::Sdiv if b != 0 => a.checked_div(b)?,
        BinaryOp::Srem if b != 0 => a.checked_rem(b)?,
        _ => return None,
    };
    Some(ty.canonical_imm(result))
}

fn compare(cond: IntCC, bits: u32, a: i64, b: i64) -> bool {
    let (ua, ub) = (unsigned(a, bits), unsigned(b, bits));
    match cond {
        IntCC::Eq => a == b,
        IntCC::Ne => a != b,
        IntCC::Slt => a < b,
        IntCC::Sle => a <= b,
        IntCC::Sgt => a > b,
        IntCC::Sge => a >= b,
        IntCC::Ult => ua < ub,
        IntCC::Ule => ua <= ub,
        IntCC::Ugt => ua > ub,
        IntCC::Uge => ua >= ub,
    }
}

fn overflow(op: OverflowOp, bits: u32, a: i64, b: i64) -> (i64, bool) {
    let (ua, ub) = (i128::from(unsigned(a, bits)), i128::from(unsigned(b, bits)));
    let (sa, sb) = (i128::from(a), i128::from(b));
    let unsigned_range = 0..=(1i128 << bits) - 1;
    let signed_range = -(1i128 << (bits - 1))..=(1i128 << (bits - 1)) - 1;
    let (exact, range) = match op {
        OverflowOp::Uadd => (ua.checked_add(ub), unsigned_range),
        OverflowOp::Usub => (ua.checked_sub(ub), unsigned_range),
        OverflowOp::Umul => (ua.checked_mul(ub), unsigned_range),
        OverflowOp::Sadd => (sa.checked_add(sb), signed_range),
        OverflowOp::Ssub => (sa.checked_sub(sb), signed_range),
        OverflowOp::Smul => (sa.checked_mul(sb), signed_range),
    };
    match exact {
        Some(exact) => (exact as i64, !range.contains(&exact)),
        // Only a product of two 64-bit numbers leaves the range of `i128`.
        None => (a.wrapping_mul(b), true),
    }
}

/// A loop that one vector operation per 16 bytes does the work of.
struct Lanes {
    shape: VectorType,
    /// The loads, stores and operations of a step, in order.
    template: Vec<Inst>,
    /// Steps that run the template.
    steps: usize,
    exit: (Inst, usize),
}

fn lanes(f: &Function, lp: &Loop, plan: &Plan, exposed: &FxHashSet<StackSlot>) -> Option<Lanes> {
    let &[exit] = plan.exits.as_slice() else {
        return None;
    };
    if plan.branches || plan.calls {
        return None;
    }
    let mut template = Vec::new();
    let mut element = None;
    // The steps that each instruction of the template ran in.
    let mut ran_steps: Vec<Vec<usize>> = Vec::new();
    for &block in &lp.blocks {
        if !plan.steps[0].live.contains(&block) {
            continue;
        }
        let (_, body) = f.block_insts(block).split_last()?;
        for &inst in body {
            let data = f.inst_data(inst);
            if let Some(addresses) = plan.accesses.get(&inst) {
                let ty = match *data {
                    InstData::Load { ty, flags, .. } if !flags.volatile => ty,
                    InstData::Store { value, flags, .. } if !flags.volatile => f.value_type(value),
                    _ => return None,
                };
                if *element.get_or_insert(ty) != ty {
                    return None;
                }
                ran_steps.push(addresses.iter().map(|&(step, _)| step).collect());
                template.push(inst);
                continue;
            }
            match plan.unknown.get(&inst) {
                Some(steps) => {
                    ran_steps.push(steps.clone());
                    template.push(inst);
                }
                None if data.is_lifetime_marker() || !f.inst_results(inst).is_empty() => {}
                None => return None,
            }
        }
    }
    let ran = ran_steps.first()?;
    if ran_steps.iter().any(|steps| steps != ran) {
        return None;
    }
    let steps = ran.len();
    if ran.iter().enumerate().any(|(i, &step)| i != step) {
        return None;
    }
    let element = element?;
    let size = i64::from(element.bytes()?);
    let shape = super::vector_slots::shape_of(element)?;
    if (steps as i64 * size) % i64::from(BYTES) != 0 {
        return None;
    }
    // Each access walks its bytes in order, one element a step.
    let mut ranges = Vec::new();
    for &inst in &template {
        let Some(addresses) = plan.accesses.get(&inst) else {
            continue;
        };
        let (base, start) = match addresses[0].1 {
            Known::Addr(base, start) => (base, start),
            _ => return None,
        };
        let walks = (addresses.iter().enumerate())
            .all(|(i, &(_, at))| at == Known::Addr(base, start + i as i64 * size));
        if !walks {
            return None;
        }
        let stores = matches!(f.inst_data(inst), InstData::Store { .. });
        ranges.push((stores, base, start));
    }
    let length = steps as i64 * size;
    for (i, &(stores, base, start)) in ranges.iter().enumerate() {
        for (j, &(other_stores, other, other_start)) in ranges.iter().enumerate() {
            if i == j || !(stores || other_stores) {
                continue;
            }
            let apart = if base == other {
                start == other_start
                    || start + length <= other_start
                    || other_start + length <= start
            } else {
                distinct(f, base, other, exposed)
            };
            if !apart {
                return None;
            }
        }
    }
    for &inst in &template {
        let data = f.inst_data(inst);
        let operands: Vec<Value> = match *data {
            InstData::Load { .. } => continue,
            InstData::Store { value, .. } => vec![value],
            InstData::Binary { op, args } => {
                lane_op(op, element)?;
                args.to_vec()
            }
            InstData::Unary {
                op: UnaryOp::Bnot,
                arg,
            } => vec![arg],
            _ => return None,
        };
        let results = f.inst_results(inst);
        if results.len() > 1 || results.first().is_some_and(|&r| f.value_type(r) != element) {
            return None;
        }
        for operand in operands {
            let operand = f.resolve(operand);
            if f.value_type(operand) != element {
                return None;
            }
            let from_template = match f.value_def(operand) {
                ValueDef::Result(def, _) => template.contains(&def),
                _ => false,
            };
            let constant = matches!(
                plan.joined.get(&operand),
                Some(Known::Int(_) | Known::Same(_))
            );
            if !(from_template || !defined_inside(f, lp, operand) || constant) {
                return None;
            }
        }
    }
    Some(Lanes {
        shape,
        template,
        steps,
        exit,
    })
}

/// The slots whose addresses go anywhere but to loads, stores and other
/// addresses in the same slot.
fn escaped_slots(f: &Function) -> FxHashSet<StackSlot> {
    let slot_of = |mut value: Value| loop {
        let ValueDef::Result(inst, 0) = f.value_def(f.resolve(value)) else {
            return None;
        };
        match *f.inst_data(inst) {
            InstData::StackAddr { slot } => return Some(slot),
            InstData::Binary {
                op: BinaryOp::Ptradd,
                args,
            } => value = args[0],
            _ => return None,
        }
    };
    let mut escaped = FxHashSet::default();
    for (_, inst) in f.layout_insts() {
        let data = f.inst_data(inst);
        if data.is_lifetime_marker() {
            continue;
        }
        let mut reach = |value: Value| {
            if let Some(slot) = slot_of(value) {
                escaped.insert(slot);
            }
        };
        match *data {
            InstData::Load { .. } => {}
            InstData::Store { value, .. } => reach(value),
            InstData::Binary {
                op: BinaryOp::Ptradd,
                ..
            } => {}
            _ => data.for_each_operand(reach),
        }
    }
    escaped
}

/// The vector operation that does `op` on each lane of `element`.
fn lane_op(op: BinaryOp, element: Type) -> Option<VectorBinaryOp> {
    use VectorBinaryOp as V;
    let floats = element.is_float();
    Some(match op {
        BinaryOp::Iadd if !floats => V::Iadd,
        BinaryOp::Isub if !floats => V::Isub,
        BinaryOp::Imul if !floats && element != Type::I64 => V::Imul,
        BinaryOp::And if !floats => V::And,
        BinaryOp::Or if !floats => V::Or,
        BinaryOp::Xor if !floats => V::Xor,
        BinaryOp::Fadd if floats => V::Fadd,
        BinaryOp::Fsub if floats => V::Fsub,
        BinaryOp::Fmul if floats => V::Fmul,
        BinaryOp::Fdiv if floats => V::Fdiv,
        _ => return None,
    })
}

/// Whether no byte can be reached from both addresses.
fn distinct(f: &Function, a: Base, b: Base, exposed: &FxHashSet<StackSlot>) -> bool {
    let restrict = |base| match base {
        Base::Pointer(pointer) => restricted(f, pointer),
        Base::Slot(_) => None,
    };
    // An address at an offset the pass does not know is still in its slot.
    let region = |base| slot_of(f, base).map_or(base, Base::Slot);
    match (region(a), region(b)) {
        (Base::Slot(a), Base::Slot(b)) => a != b,
        (Base::Slot(slot), pointer) | (pointer, Base::Slot(slot)) => {
            !exposed.contains(&slot) || restrict(pointer).is_some()
        }
        (a, b) => {
            let (a, b) = (restrict(a), restrict(b));
            (a.is_some() || b.is_some()) && a != b
        }
    }
}

/// The slot that every address from `base` is in.
fn slot_of(f: &Function, base: Base) -> Option<StackSlot> {
    let mut value = match base {
        Base::Slot(slot) => return Some(slot),
        Base::Pointer(pointer) => pointer,
    };
    loop {
        let ValueDef::Result(inst, 0) = f.value_def(f.resolve(value)) else {
            return None;
        };
        match *f.inst_data(inst) {
            InstData::StackAddr { slot } => return Some(slot),
            InstData::Binary {
                op: BinaryOp::Ptradd,
                args,
            } => value = args[0],
            _ => return None,
        }
    }
}

/// The parameter that `pointer` is an address in, if the function is told that
/// nothing else reaches the bytes it reaches.
fn restricted(f: &Function, pointer: Value) -> Option<u32> {
    let mut value = f.resolve(pointer);
    loop {
        match f.value_def(value) {
            ValueDef::Result(inst, 0) => match *f.inst_data(inst) {
                InstData::Binary {
                    op: BinaryOp::Ptradd,
                    args,
                } => value = f.resolve(args[0]),
                _ => return None,
            },
            ValueDef::Param(block, index) if Some(block) == f.entry_block() => {
                return f.restrict_params.contains(&index).then_some(index);
            }
            _ => return None,
        }
    }
}

/// Replaces the loop by its loads, operations and stores on whole vectors.
fn vectorize(f: &mut Function, lp: &Loop, plan: &Plan, lanes: &Lanes) -> bool {
    let block = f.create_block();
    for &(inst, index) in &lp.entries {
        let args = Vec::new();
        f.replace_branch_dest(inst, index, BlockCall { block, args });
    }
    let ty = Type::Vector(lanes.shape);
    let size = lanes.shape.lane_type().bytes().expect("a lane's size");
    let per_vector = (BYTES / size) as usize;
    let mut splats: FxHashMap<Value, Value> = FxHashMap::default();
    for chunk in 0..lanes.steps / per_vector {
        let offset = chunk as i64 * i64::from(BYTES);
        let mut vectors: FxHashMap<Value, Value> = FxHashMap::default();
        let mut operand = |f: &mut Function, vectors: &FxHashMap<Value, Value>, value: Value| {
            let value = f.resolve(value);
            if let Some(&vector) = vectors.get(&value).or(splats.get(&value)) {
                return vector;
            }
            let scalar = match plan.joined.get(&value) {
                Some(&Known::Int(imm)) if defined_inside(f, lp, value) => {
                    let ty = f.value_type(value);
                    emit(f, block, InstData::Iconst { ty, imm })
                }
                Some(&Known::Same(same)) if defined_inside(f, lp, value) => same,
                _ => value,
            };
            let vector = emit(f, block, InstData::VectorSplat { ty, arg: scalar });
            splats.insert(value, vector);
            vector
        };
        for &inst in &lanes.template {
            let data = f.inst_data(inst).clone();
            let address = |f: &mut Function| {
                let Some(&(_, Known::Addr(base, start))) = plan.accesses[&inst].first() else {
                    unreachable!("a checked access");
                };
                address(f, block, base, start + offset)
            };
            match data {
                InstData::Load { flags, .. } => {
                    let addr = address(f);
                    let vector = emit(f, block, InstData::Load { ty, addr, flags });
                    vectors.insert(f.inst_results(inst)[0], vector);
                }
                InstData::Store { value, flags, .. } => {
                    let value = operand(f, &vectors, value);
                    let addr = address(f);
                    f.append_inst(block, InstData::Store { value, addr, flags });
                }
                InstData::Binary { op, args } => {
                    let op = lane_op(op, lanes.shape.lane_type()).expect("a checked operation");
                    let args = [operand(f, &vectors, args[0]), operand(f, &vectors, args[1])];
                    let vector = emit(f, block, InstData::VectorBinary { op, args });
                    vectors.insert(f.inst_results(inst)[0], vector);
                }
                InstData::Unary { op, arg } => {
                    let arg = operand(f, &vectors, arg);
                    let vector = emit(f, block, InstData::VectorUnary { op, arg });
                    vectors.insert(f.inst_results(inst)[0], vector);
                }
                _ => unreachable!("a checked operation"),
            }
        }
    }
    // What the loop leaves behind, from what the last step knew.
    let ending = |f: &mut Function, value: Value| -> Option<Value> {
        let value = f.resolve(value);
        if !defined_inside(f, lp, value) {
            return Some(value);
        }
        let ty = f.value_type(value);
        Some(match *plan.last.get(&value)? {
            Known::Int(imm) => emit(f, block, InstData::Iconst { ty, imm }),
            Known::Addr(base, offset) => address(f, block, base, offset),
            Known::Same(same) => same,
            Known::Unknown => return None,
        })
    };
    let (inst, index) = lanes.exit;
    let dest = f.inst_data(inst).branch_dests()[index].clone();
    let mut args = Vec::new();
    for &arg in &dest.args {
        let Some(arg) = ending(f, arg) else {
            return false;
        };
        args.push(arg);
    }
    let mut uses = Vec::new();
    for outer in f.blocks() {
        if lp.inside.contains(&outer) {
            continue;
        }
        for &user in f.block_insts(outer) {
            f.inst_data(user).for_each_operand(|value| {
                let value = f.resolve(value);
                if defined_inside(f, lp, value) && !uses.contains(&(user, value)) {
                    uses.push((user, value));
                }
            });
        }
    }
    for (user, value) in uses {
        let Some(end) = ending(f, value) else {
            return false;
        };
        replace(f, user, value, end);
    }
    let target = dest.block;
    f.append_inst(
        block,
        InstData::Jump {
            dest: BlockCall {
                block: target,
                args,
            },
        },
    );
    f.remove_blocks(&lp.blocks);
    true
}

fn emit(f: &mut Function, block: Block, data: InstData) -> Value {
    let inst = f.append_inst(block, data);
    f.inst_results(inst)[0]
}

fn address(f: &mut Function, block: Block, base: Base, offset: i64) -> Value {
    let start = match base {
        Base::Slot(slot) => emit(f, block, InstData::StackAddr { slot }),
        Base::Pointer(pointer) => pointer,
    };
    if offset == 0 {
        return start;
    }
    let ty = Type::I64;
    let by = emit(f, block, InstData::Iconst { ty, imm: offset });
    let args = [start, by];
    let op = BinaryOp::Ptradd;
    emit(f, block, InstData::Binary { op, args })
}

/// Copies the loop's blocks once for each step, and gives the values that it
/// defined and that are used after it the copy of the step that left.
fn unroll(f: &mut Function, lp: &Loop, plan: &Plan) -> bool {
    let mut escaping: FxHashMap<Value, Vec<Inst>> = FxHashMap::default();
    for block in f.blocks() {
        if lp.inside.contains(&block) {
            continue;
        }
        for &inst in f.block_insts(block) {
            f.inst_data(inst).for_each_operand(|value| {
                let value = f.resolve(value);
                if defined_inside(f, lp, value) {
                    let users = escaping.entry(value).or_default();
                    if !users.contains(&inst) {
                        users.push(inst);
                    }
                }
            });
        }
    }
    let mut copies: Vec<FxHashMap<Block, Block>> = Vec::new();
    let mut maps: Vec<FxHashMap<Value, Value>> = Vec::new();
    for step in &plan.steps {
        let mut blocks = FxHashMap::default();
        let mut map = FxHashMap::default();
        for &block in &lp.blocks {
            if !step.live.contains(&block) {
                continue;
            }
            let copy = f.create_block();
            for param in f.block_params(block).to_vec() {
                let new = f.append_block_param(copy, f.value_type(param));
                map.insert(param, new);
            }
            blocks.insert(block, copy);
        }
        copies.push(blocks);
        maps.push(map);
    }
    for (k, step) in plan.steps.iter().enumerate() {
        for &block in &lp.blocks {
            let Some(&copy) = copies[k].get(&block) else {
                continue;
            };
            let (&last, body) = f.block_insts(block).split_last().expect("a terminator");
            let body = body.to_vec();
            for inst in body {
                let mut data = f.inst_data(inst).clone();
                data.for_each_operand_mut(|value| *value = remap(f, &maps[k], *value));
                let new = f.append_inst(copy, data);
                if let Some(contract) = f.call_contract(inst).cloned() {
                    f.set_call_contract(new, contract)
                        .expect("the copy keeps its signature");
                }
                if let Some(facts) = f.inst_facts(inst).cloned() {
                    f.set_inst_facts(new, facts)
                        .expect("the copy keeps its type");
                }
                let pairs: Vec<_> = (f.inst_results(inst).iter().copied())
                    .zip(f.inst_results(new).iter().copied())
                    .collect();
                maps[k].extend(pairs);
            }
            let mut data = f.inst_data(last).clone();
            if let Some(&choice) = step.taken.get(&last) {
                let dest = data.branch_dests()[choice].clone();
                data = InstData::Jump { dest };
            }
            data.for_each_operand_mut(|value| *value = remap(f, &maps[k], *value));
            for dest in data.branch_dests_mut() {
                if dest.block == lp.header {
                    dest.block = copies[k + 1][&lp.header];
                } else if lp.inside.contains(&dest.block) {
                    dest.block = copies[k][&dest.block];
                }
            }
            f.append_inst(copy, data);
        }
    }
    let first = copies[0][&lp.header];
    for &(inst, index) in &lp.entries {
        let mut dest = f.inst_data(inst).branch_dests()[index].clone();
        dest.block = first;
        f.replace_branch_dest(inst, index, dest);
    }
    f.remove_blocks(&lp.blocks);
    if escaping.is_empty() {
        return true;
    }
    let mut ends: FxHashMap<Block, usize> = FxHashMap::default();
    for (k, blocks) in copies.iter().enumerate() {
        ends.extend(blocks.values().map(|&copy| (copy, k)));
    }
    let cfg = ControlFlowGraph::compute(f);
    let mut escaping: Vec<_> = escaping.into_iter().collect();
    escaping.sort_by_key(|(value, _)| *value);
    for (value, users) in escaping {
        let mut repair = Repair {
            cfg: &cfg,
            ends: &ends,
            maps: &maps,
            value,
            ty: f.value_type(value),
            reaching: FxHashMap::default(),
        };
        for user in users {
            let Some(new) = repair.read(f, f.inst_block(user), 0) else {
                return false;
            };
            replace(f, user, value, new);
        }
    }
    true
}

fn remap(f: &Function, map: &FxHashMap<Value, Value>, value: Value) -> Value {
    let value = f.resolve(value);
    map.get(&value).copied().unwrap_or(value)
}

/// The value that reaches each block after the loop, which gets a parameter
/// where ways from different steps meet.
struct Repair<'a> {
    cfg: &'a ControlFlowGraph,
    /// Which step each copied block belongs to.
    ends: &'a FxHashMap<Block, usize>,
    maps: &'a [FxHashMap<Value, Value>],
    value: Value,
    ty: Type,
    reaching: FxHashMap<Block, Value>,
}

impl Repair<'_> {
    const MAX_DEPTH: usize = 4096;

    /// The value at the start of `block`, which lies after the loop.
    fn read(&mut self, f: &mut Function, block: Block, depth: usize) -> Option<Value> {
        if let Some(&value) = self.reaching.get(&block) {
            return Some(value);
        }
        if depth > Self::MAX_DEPTH {
            return None;
        }
        let mut preds = self.cfg.preds(block).to_vec();
        let mut seen = FxHashSet::default();
        preds.retain(|&pred| seen.insert(pred));
        match *preds {
            [] => None,
            [pred] => {
                let value = self.end(f, pred, depth)?;
                self.reaching.insert(block, value);
                Some(value)
            }
            _ => {
                let param = f.append_block_param(block, self.ty);
                self.reaching.insert(block, param);
                for pred in preds {
                    let value = self.end(f, pred, depth)?;
                    let last = *f.block_insts(pred).last().expect("a terminator");
                    if matches!(f.inst_data(last), InstData::Invoke { .. }) {
                        return None;
                    }
                    for dest in f.inst_data_mut(last).branch_dests_mut() {
                        if dest.block == block {
                            dest.args.push(value);
                        }
                    }
                }
                Some(param)
            }
        }
    }

    /// The value at the end of `block`.
    fn end(&mut self, f: &mut Function, block: Block, depth: usize) -> Option<Value> {
        match self.ends.get(&block) {
            Some(&step) => self.maps[step].get(&self.value).copied(),
            None => self.read(f, block, depth + 1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(late: bool, text: &str) -> Option<String> {
        let mut module = keel_ir::parse(text).unwrap();
        if !run(&mut module.functions[0], late) {
            return None;
        }
        keel_ir::verify_module(&module).unwrap();
        keel_opt::run_passes(
            &mut module,
            &[
                "const-fold",
                "simplify-cfg",
                "phi-simplify",
                "instcombine",
                "gvn",
                "dce",
            ],
        )
        .unwrap();
        Some(module.functions[0].to_string())
    }

    /// Four vectors in a slot, each updated by a loop over a pointer range,
    /// and the last one read after it.
    #[test]
    fn a_loop_over_an_array_on_the_stack_has_a_copy_for_each_element() {
        let text = apply(
            false,
            "func @f(i64x2) -> i64x2 {
    ss0 = stack_slot 64, align 16
block0(v0: i64x2):
    v1 = stack_addr ss0
    v2 = iconst.i64 64
    v3 = ptradd v1, v2
    v4 = iconst.i64 16
    jump block1(v1)
block1(v5: ptr):
    v6 = icmp.eq v5, v3
    brif v6, block3, block2
block2:
    v7 = load.i64x2 v5
    v8 = vxor v7, v0
    store v8, v5
    v9 = ptradd v5, v4
    jump block1(v9)
block3:
    v10 = iconst.i64 48
    v11 = ptradd v1, v10
    v12 = load.i64x2 v11
    return v12
}
",
        )
        .unwrap();
        assert!(!text.contains("icmp"), "{text}");
        assert_eq!(text.matches("vxor").count(), 4, "{text}");
    }

    /// A counter whose loop leaves early on a value it loads, and a value
    /// defined in the loop that is used after both ways out.
    #[test]
    fn values_used_after_the_loop_come_from_the_step_that_left() {
        let text = apply(
            false,
            "func @f(ptr) -> i64 {
    ss0 = stack_slot 32, align 8
block0(v0: ptr):
    v1 = stack_addr ss0
    v2 = iconst.i64 0
    v3 = iconst.i64 1
    v4 = iconst.i64 4
    v5 = iconst.i64 8
    jump block1(v2)
block1(v6: i64):
    v7 = imul v6, v5
    v8 = ptradd v1, v7
    v9 = load.i64 v8
    v10 = icmp.eq v9, v2
    brif v10, block4, block2
block2:
    v11 = iadd v6, v3
    v12 = icmp.ult v11, v4
    brif v12, block1(v11), block3
block3:
    jump block4
block4:
    return v6
}
",
        )
        .unwrap();
        assert!(!text.contains("imul"), "{text}");
        assert_eq!(text.matches("load.i64").count(), 4, "{text}");
        let returned = text.lines().filter(|line| line.contains("return")).count();
        assert!(returned >= 1, "{text}");
    }

    /// Each step stores its own number, which no vector operation computes, so
    /// the loop waits for keel's vectorizer and is unrolled after it.
    #[test]
    fn loops_over_small_numbers_wait_for_the_vectorizer() {
        let text = "func @f() {
    ss0 = stack_slot 16, align 16
block0:
    v1 = stack_addr ss0
    v2 = iconst.i64 0
    v3 = iconst.i64 1
    v4 = iconst.i64 16
    jump block1(v2)
block1(v5: i64):
    v6 = ptradd v1, v5
    v0 = trunc.i8 v5
    store v0, v6
    v7 = iadd v5, v3
    v8 = icmp.ult v7, v4
    brif v8, block1(v7), block2
block2:
    return
}
";
        assert!(apply(false, text).is_none());
        let late = apply(true, text).unwrap();
        assert_eq!(late.matches("store").count(), 16, "{late}");
    }

    const XOR: &str = "func @f(ptr, ptr) -> i64 {
    ss0 = stack_slot 32, align 16
block0(v0: ptr, v1: ptr):
    v2 = stack_addr ss0
    v3 = iconst.i64 0
    v4 = iconst.i64 1
    v5 = iconst.i64 32
    v20 = iconst.i8 85
    jump block1(v3)
block1(v6: i64):
    v7 = icmp.ult v6, v5
    brif v7, block2, block3
block2:
    v8 = ptradd v0, v6
    v9 = load.i8 v8
    v10 = ptradd v1, v6
    v11 = load.i8 v10
    v12 = xor v9, v11
    v21 = and v12, v20
    v13 = ptradd v2, LATER
    store v21, v13
    v14 = iadd v6, v4
    jump block1(v14)
block3:
    v15 = load.i64 v2
    return v15
}
";

    /// Two blocks of 32 bytes combined byte by byte, into a slot that nothing
    /// else can reach.
    #[test]
    fn a_short_loop_over_bytes_is_one_vector_operation_per_16_bytes() {
        let text = apply(false, &XOR.replace("LATER", "v6")).unwrap();
        assert!(!text.contains("icmp"), "{text}");
        assert_eq!(text.matches("load.i8x16").count(), 4, "{text}");
        assert_eq!(text.matches("vxor").count(), 2, "{text}");
        assert_eq!(text.matches("vand").count(), 2, "{text}");
        assert!(text.contains("splat.i8x16"), "{text}");
    }

    /// The loop passes a value from before it to the block after it.
    #[test]
    fn values_that_pass_through_the_loop_are_the_values_before_it() {
        let text = XOR
            .replace("jump block1(v3)", "jump block1(v3, v1)")
            .replace("block1(v6: i64):", "block1(v6: i64, v30: ptr):")
            .replace("jump block1(v14)", "jump block1(v14, v30)")
            .replace("brif v7, block2, block3", "brif v7, block2, block3(v30)")
            .replace(
                "block3:\n    v15 = load.i64 v2",
                "block3(v31: ptr):\n    v15 = load.i64 v31",
            )
            .replace("LATER", "v6");
        let after = apply(false, &text).unwrap();
        assert!(after.contains("vxor"), "{after}");
        assert!(after.contains("load.i64 v1"), "{after}");
    }

    /// Each step reads a byte that the step before wrote.
    #[test]
    fn steps_that_read_what_others_wrote_stay_in_order() {
        let text = XOR
            .replace("v8 = ptradd v0, v6", "v8 = ptradd v2, v6")
            .replace("LATER", "v14");
        let text = text.replace(
            "    v13 = ptradd v2, v14\n    store v21, v13\n    v14 = iadd v6, v4\n",
            "    v14 = iadd v6, v4\n    v13 = ptradd v2, v14\n    store v21, v13\n",
        );
        let after = apply(false, &text);
        assert!(
            after.as_ref().is_none_or(|after| !after.contains("x16")),
            "{after:?}"
        );
    }

    /// The pass cannot know how often this loop runs.
    #[test]
    fn loops_with_unknown_counts_stay() {
        assert!(
            apply(
                true,
                "func @f(i64) {
    ss0 = stack_slot 16, align 16
block0(v0: i64):
    v1 = stack_addr ss0
    v2 = iconst.i64 0
    v3 = iconst.i64 1
    jump block1(v2)
block1(v5: i64):
    v6 = ptradd v1, v5
    store v5, v6
    v7 = iadd v5, v3
    v8 = icmp.ult v7, v0
    brif v8, block1(v7), block2
block2:
    return
}
"
            )
            .is_none()
        );
    }
}
