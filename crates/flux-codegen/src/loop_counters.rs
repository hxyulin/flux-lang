//! Leave a loop one counter, which nothing reads after the loop.
//!
//! Collecting into a vector counts the items it reads and the elements it
//! writes, and the last count is the vector's length. keel vectorizes neither
//! a loop with two counters nor one whose counter is read later. A counter that
//! starts elsewhere or runs down to 0 is made to start at 0 and run up first.

use keel_ir::dominators::{ControlFlowGraph, DominatorTree};
use keel_ir::fxhash::{FxHashMap, FxHashSet};
use keel_ir::{
    BinaryOp, Block, ConvertOp, Function, InsertPoint, Inst, InstData, IntCC, Type, Value, ValueDef,
};
use keel_opt::{OptimizationContext, Pass};

use super::thread_jumps::replace;

pub(crate) struct LoopCounters;

impl Pass for LoopCounters {
    fn name(&self) -> &'static str {
        "loop-counters"
    }

    fn description(&self) -> &'static str {
        "leave a loop one counter, which nothing reads after the loop"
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

/// A branch to a loop's header, and which of its edges that is.
type Edge = (Inst, usize);

/// A loop whose header's first parameter starts anywhere and grows by `step`.
struct Counted {
    header: Block,
    counter: Value,
    entry: Edge,
    repeats: Vec<Edge>,
    step: i64,
}

fn run(f: &mut Function) -> bool {
    let mut headers: Vec<_> = f
        .blocks()
        .filter(|&block| f.entry_block() != Some(block) && tested(f, block).is_some())
        .collect();
    if headers.is_empty() {
        return false;
    }
    let cfg = ControlFlowGraph::compute(f);
    let dominators = DominatorTree::compute(f, &cfg);
    let mut changed = false;
    for &header in &headers {
        changed |= count_up(f, &cfg, &dominators, header);
        changed |= count_from_zero(f, &cfg, &dominators, header);
    }
    // Process dominating (outer) loops before inner loops so inner bounds never
    // capture an outer header parameter that is about to be removed.
    headers.sort_by_key(|&block| dom_depth(&dominators, block));
    // What some values are equal to once their loop has ended, by the block
    // it continues in.
    let mut ends: FxHashMap<Value, (Block, Value)> = FxHashMap::default();
    for header in headers {
        let Some(counted) = counted(f, &cfg, &dominators, header) else {
            continue;
        };
        let end = end(f, &cfg, &dominators, &counted);
        let mut last = Vec::new();
        for index in (1..f.block_params(header).len()).rev() {
            changed |= merge(
                f,
                &counted,
                index,
                end.map(|(.., bound)| bound),
                &mut last,
                &mut ends,
            );
        }
        let Some((branch, exit, bound)) = end else {
            continue;
        };
        last.push((counted.counter, bound));
        let mut dest = f.inst_data(branch).branch_dests()[exit].clone();
        let mut passes = false;
        for arg in &mut dest.args {
            if let Some(&(_, end)) = last.iter().find(|(value, _)| f.resolve(*arg) == *value) {
                *arg = end;
                passes = true;
            }
        }
        if cfg.preds(dest.block) == [header] {
            ends.extend(last.iter().map(|&(value, end)| (value, (dest.block, end))));
        }
        if passes {
            f.replace_branch_dest(branch, exit, dest);
            changed = true;
        }
    }
    if ends.is_empty() {
        return changed;
    }
    let mut after = Vec::new();
    for (block, inst) in f.layout_insts() {
        f.inst_data(inst).for_each_operand(|value| {
            let original = f.resolve(value);
            let mut replacement = original;
            for _ in 0..ends.len() {
                if let Some(&(exit, end)) = ends.get(&replacement)
                    && dominators.dominates(exit, block)
                {
                    let next = f.resolve(end);
                    if next == replacement {
                        break;
                    }
                    replacement = next;
                } else {
                    break;
                }
            }
            if replacement != original {
                after.push((inst, original, replacement));
            }
        });
    }
    changed |= !after.is_empty();
    for (inst, value, end) in after {
        let end = f.resolve(end);
        replace(f, inst, value, end);
    }
    changed
}

fn dom_depth(dominators: &DominatorTree, mut block: Block) -> usize {
    let mut depth = 0;
    while let Some(idom) = dominators.idom(block) {
        if idom == block {
            break;
        }
        block = idom;
        depth += 1;
    }
    depth
}

fn counted(
    f: &Function,
    cfg: &ControlFlowGraph,
    dominators: &DominatorTree,
    header: Block,
) -> Option<Counted> {
    let mut entries = Vec::new();
    let mut repeats = Vec::new();
    for &pred in cfg.preds(header) {
        let &branch = f.block_insts(pred).last()?;
        let edges = if dominators.dominates(header, pred) {
            &mut repeats
        } else {
            &mut entries
        };
        for (index, dest) in f.inst_data(branch).branch_dests().iter().enumerate() {
            if dest.block == header && !edges.contains(&(branch, index)) {
                edges.push((branch, index));
            }
        }
    }
    let &[entry] = &entries[..] else {
        return None;
    };
    let step = step(f, header, 0, &repeats)?;
    let counter = f.block_params(header)[0];
    Some(Counted {
        header,
        counter,
        entry,
        repeats,
        step,
    })
}

/// How a loop tests its counter before each iteration.
struct Test {
    compare: Inst,
    cond: IntCC,
    args: [Value; 2],
}

/// The test of a loop's counter, if its steps are read by nothing but the
/// next iteration and `exit` names the edge that leaves the loop. Then the
/// counter does not go on after the test has failed.
fn test(
    f: &Function,
    cfg: &ControlFlowGraph,
    counted: &Counted,
    steps: &FxHashSet<Inst>,
    exit: impl Fn(IntCC, [Value; 2]) -> Option<usize>,
) -> Option<Test> {
    let (branch, cond, args) = tested(f, counted.header)?;
    if !leaves(f, cfg, counted, (branch, exit(cond, args)?)) {
        return None;
    }
    let InstData::Brif { cond: test, .. } = *f.inst_data(branch) else {
        return None;
    };
    let ValueDef::Result(compare, 0) = f.value_def(f.resolve(test)) else {
        return None;
    };
    let mut reads = 0;
    for (_, inst) in f.layout_insts() {
        f.inst_data(inst).for_each_operand(|value| {
            if let ValueDef::Result(def, 0) = f.value_def(f.resolve(value)) {
                reads += usize::from(steps.contains(&def));
            }
        });
    }
    (reads == counted.repeats.len()).then_some(Test {
        compare,
        cond,
        args,
    })
}

/// The instructions that step a loop's counter.
fn steps(f: &Function, counted: &Counted) -> FxHashSet<Inst> {
    let defs = counted
        .repeats
        .iter()
        .map(|&edge| f.value_def(passed(f, edge, 0)));
    defs.filter_map(|def| match def {
        ValueDef::Result(inst, 0) => Some(inst),
        _ => None,
    })
    .collect()
}

/// The instructions other than `except` that read `value`.
fn readers(f: &Function, value: Value, except: impl Fn(Inst) -> bool) -> Vec<Inst> {
    let insts = f.layout_insts().map(|(_, inst)| inst);
    insts
        .filter(|&inst| {
            let mut reads = false;
            f.inst_data(inst)
                .for_each_operand(|operand| reads |= f.resolve(operand) == value);
            reads && !except(inst)
        })
        .collect()
}

fn insert(f: &mut Function, before: Inst, data: InstData) -> Value {
    let inst = f.insert_inst(InsertPoint::Before(before), data);
    f.first_result(inst)
}

/// Lets a loop's counter start at 0 and run to `end`.
fn recount(f: &mut Function, counted: &Counted, test: &Test, end: Value) {
    let (branch, edge) = counted.entry;
    let zero = insert(
        f,
        branch,
        InstData::iconst(f.value_type(counted.counter), 0),
    );
    *f.inst_data_mut(test.compare) = InstData::Icmp {
        cond: test.cond,
        args: [counted.counter, end],
    };
    let mut dest = f.inst_data(branch).branch_dests()[edge].clone();
    dest.args[0] = zero;
    f.replace_branch_dest(branch, edge, dest);
}

/// Counts a loop up from 0 that counts down to 0 and stops there: keel
/// vectorizes only loops that count up.
fn count_up(
    f: &mut Function,
    cfg: &ControlFlowGraph,
    dominators: &DominatorTree,
    header: Block,
) -> bool {
    let Some(counted) = counted(f, cfg, dominators, header).filter(|loop_| loop_.step == -1) else {
        return false;
    };
    let counter = counted.counter;
    let steps = steps(f, &counted);
    let exit = |cond, [a, b]: [Value; 2]| match cond {
        _ if a != counter || constant(f, b) != Some(0) => None,
        IntCC::Ne => Some(1),
        IntCC::Eq => Some(0),
        _ => None,
    };
    let Some(mut test) = test(f, cfg, &counted, &steps, exit) else {
        return false;
    };
    test.cond = match test.cond {
        IntCC::Ne => IntCC::Ult,
        _ => IntCC::Uge,
    };
    let others = readers(f, counter, |inst| {
        inst == test.compare || steps.contains(&inst)
    });
    if !others.is_empty() {
        return false;
    }
    let start = passed(f, counted.entry, 0);
    for step in steps {
        let one = insert(f, step, InstData::iconst(f.value_type(counter), 1));
        *f.inst_data_mut(step) = InstData::Binary {
            op: BinaryOp::Iadd,
            args: [counter, one],
        };
    }
    recount(f, &counted, &test, start);
    true
}

/// Counts a loop from 0 whose counter starts elsewhere than another value
/// that grows alike, so that this value too has a known end.
fn count_from_zero(
    f: &mut Function,
    cfg: &ControlFlowGraph,
    dominators: &DominatorTree,
    header: Block,
) -> bool {
    let Some(counted) = counted(f, cfg, dominators, header).filter(|loop_| loop_.step == 1) else {
        return false;
    };
    let start = passed(f, counted.entry, 0);
    let alike = (1..f.block_params(header).len()).any(|index| {
        f.value_type(f.block_params(header)[index]) == f.value_type(counted.counter)
            && step(f, header, index, &counted.repeats) == Some(1)
            && passed(f, counted.entry, index) != start
    });
    if constant(f, start) == Some(0) || !alike {
        return false;
    }
    let steps = steps(f, &counted);
    let counter = counted.counter;
    let exit = |cond, args| Some(bounded(counter, cond, args)?.1);
    let Some(mut test) = test(f, cfg, &counted, &steps, exit) else {
        return false;
    };
    let Some((bound, exit)) = bounded(counter, test.cond, test.args) else {
        return false;
    };
    if !outside(f, dominators, header, bound) {
        return false;
    }
    test.cond = [IntCC::Uge, IntCC::Ult][exit];
    let at = counted.entry.0;
    let runs = InstData::Icmp {
        cond: IntCC::Ugt,
        args: [bound, start],
    };
    let runs = insert(f, at, runs);
    let distance = InstData::Binary {
        op: BinaryOp::Isub,
        args: [bound, start],
    };
    let distance = insert(f, at, distance);
    let none = insert(f, at, InstData::iconst(f.value_type(counter), 0));
    let args = [runs, distance, none];
    let end = insert(f, at, InstData::Select { args });
    let others = readers(f, counter, |inst| {
        inst == test.compare || steps.contains(&inst)
    });
    if !others.is_empty() {
        let first = f.block_insts(header)[0];
        let data = InstData::Binary {
            op: BinaryOp::Iadd,
            args: [counter, start],
        };
        let value = insert(f, first, data);
        for inst in others {
            replace(f, inst, counter, value);
        }
    }
    recount(f, &counted, &test, end);
    true
}

/// Whether a value is computed before a loop is entered.
fn outside(f: &Function, dominators: &DominatorTree, header: Block, value: Value) -> bool {
    let home = match f.value_def(value) {
        ValueDef::Result(inst, _) => f.inst_block(inst),
        ValueDef::Param(block, _) => block,
        _ => return false,
    };
    home != header && dominators.dominates(home, header)
}

/// Computes a header's parameter from its counter if they grow alike. `last`
/// gets the value that replaces it and, if the counter ends at a known `end`,
/// what that value is then.
fn merge(
    f: &mut Function,
    counted: &Counted,
    index: usize,
    end: Option<Value>,
    last: &mut Vec<(Value, Value)>,
    ends: &mut FxHashMap<Value, (Block, Value)>,
) -> bool {
    let &Counted {
        header,
        counter,
        entry,
        ref repeats,
        step,
    } = counted;
    let param = f.block_params(header)[index];
    let wider = f.value_type(param) != f.value_type(counter);
    // A counter that stops at a bound does not wrap before its wider copy.
    if f.value_type(param) != Type::I64
        || wider && end.is_none()
        || self::step(f, header, index, repeats) != Some(step)
    {
        return false;
    }
    let (start, mut other) = (passed(f, entry, 0), passed(f, entry, index));
    let same =
        other == start || constant(f, start).is_some() && constant(f, start) == constant(f, other);
    if !same && constant(f, start) != Some(0) {
        // A wider copy has an end, so its counter starts at 0.
        let data = InstData::Binary {
            op: BinaryOp::Isub,
            args: [other, start],
        };
        let inst = f.insert_inst(InsertPoint::Before(entry.0), data);
        other = f.first_result(inst);
    }
    let compute = |f: &mut Function, at: Inst, mut value: Value| {
        if wider {
            let op = ConvertOp::Uext;
            let data = InstData::Convert {
                op,
                ty: Type::I64,
                arg: value,
            };
            let inst = f.insert_inst(InsertPoint::Before(at), data);
            value = f.first_result(inst);
        }
        if !same {
            let data = InstData::Binary {
                op: BinaryOp::Iadd,
                args: [value, other],
            };
            let inst = f.insert_inst(InsertPoint::Before(at), data);
            value = f.first_result(inst);
        }
        value
    };
    let first = f.block_insts(header)[0];
    let value = compute(f, first, counter);
    if let Some(end) = end
        && value != counter
    {
        let end = compute(f, entry.0, end);
        last.push((value, end));
    }
    for (_, exit_end) in ends.values_mut() {
        if f.resolve(*exit_end) == param {
            *exit_end = value;
        }
    }
    if let Some(entry) = ends.remove(&param) {
        ends.entry(value).or_insert(entry);
    }
    f.replace_all_uses(param, value);
    f.remove_block_param(header, index);
    for &(branch, edge) in repeats.iter().chain([&entry]) {
        let mut dest = f.inst_data(branch).branch_dests()[edge].clone();
        dest.args.remove(index);
        f.replace_branch_dest(branch, edge, dest);
    }
    true
}

/// The branch that ends a loop running while its counter is below a fixed
/// bound, which of its edges does, and the bound, which the counter is then
/// equal to: it starts at 0 and steps by 1.
fn end(
    f: &Function,
    cfg: &ControlFlowGraph,
    dominators: &DominatorTree,
    counted: &Counted,
) -> Option<(Inst, usize, Value)> {
    if counted.step != 1 || constant(f, passed(f, counted.entry, 0)) != Some(0) {
        return None;
    }
    let (branch, cond, args) = tested(f, counted.header)?;
    let (bound, exit) = bounded(counted.counter, cond, args)?;
    (outside(f, dominators, counted.header, bound) && leaves(f, cfg, counted, (branch, exit)))
        .then_some((branch, exit, bound))
}

/// The bound that a test compares `counter` with, and the edge it takes once
/// the counter has reached it.
fn bounded(counter: Value, cond: IntCC, [a, b]: [Value; 2]) -> Option<(Value, usize)> {
    match cond {
        IntCC::Ult if a == counter => Some((b, 1)),
        IntCC::Ugt if b == counter => Some((a, 1)),
        IntCC::Uge if a == counter => Some((b, 0)),
        IntCC::Ule if b == counter => Some((a, 0)),
        _ => None,
    }
}

/// Whether an edge of the header goes to a block outside the loop.
fn leaves(f: &Function, cfg: &ControlFlowGraph, counted: &Counted, (branch, exit): Edge) -> bool {
    let mut within = FxHashSet::from_iter([counted.header]);
    let mut pending: Vec<_> = counted
        .repeats
        .iter()
        .map(|&(branch, _)| f.inst_block(branch))
        .collect();
    while let Some(block) = pending.pop() {
        if within.insert(block) {
            pending.extend(cfg.preds(block));
        }
    }
    !within.contains(&f.inst_data(branch).branch_dests()[exit].block)
}

/// The comparison of `block`'s first parameter that decides how it continues,
/// and the branch on it.
fn tested(f: &Function, block: Block) -> Option<(Inst, IntCC, [Value; 2])> {
    let &counter = f.block_params(block).first()?;
    let &branch = f.block_insts(block).last()?;
    let InstData::Brif { cond, .. } = f.inst_data(branch) else {
        return None;
    };
    let ValueDef::Result(compare, 0) = f.value_def(f.resolve(*cond)) else {
        return None;
    };
    let &InstData::Icmp { cond, args } = f.inst_data(compare) else {
        return None;
    };
    let args = args.map(|value| f.resolve(value));
    let counts = matches!(f.value_type(counter), Type::I32 | Type::I64) && args.contains(&counter);
    counts.then_some((branch, cond, args))
}

/// What an edge passes for a parameter.
fn passed(f: &Function, (branch, edge): Edge, index: usize) -> Value {
    f.resolve(f.inst_data(branch).branch_dests()[edge].args[index])
}

/// The constant that every further iteration adds to a parameter.
fn step(f: &Function, header: Block, index: usize, repeats: &[Edge]) -> Option<i64> {
    let param = f.block_params(header)[index];
    let mut steps = repeats.iter().map(|&edge| {
        let ValueDef::Result(inst, 0) = f.value_def(passed(f, edge, index)) else {
            return None;
        };
        let &InstData::Binary { op, args } = f.inst_data(inst) else {
            return None;
        };
        match (op, args.map(|value| f.resolve(value))) {
            (BinaryOp::Iadd, [a, b]) if a == param => constant(f, b),
            (BinaryOp::Iadd, [a, b]) if b == param => constant(f, a),
            (BinaryOp::Isub, [a, b]) if a == param => constant(f, b)?.checked_neg(),
            _ => None,
        }
    });
    let first = steps.next()??;
    steps.all(|step| step == Some(first)).then_some(first)
}

fn constant(f: &Function, value: Value) -> Option<i64> {
    match f.value_def(value) {
        ValueDef::Result(inst, 0) => match f.inst_data(inst) {
            &InstData::Iconst { imm, .. } => Some(imm),
            _ => None,
        },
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
        assert!(!run(&mut module.functions[0]));
        keel_opt::run_passes(&mut module, &["canonicalize", "gvn", "dce", "gcm", "dce"]).unwrap();
        (changed, module.functions[0].to_string())
    }

    #[test]
    fn the_length_of_a_collected_vector_is_its_bound() {
        for (ty, uext) in [("i64", 0), ("i32", 1)] {
            let (changed, text) = apply(&format!(
                "func @f({ty}, i64, ptr) -> i64 {{
block0(v0: {ty}, v1: i64, v2: ptr):
    v3 = iconst.{ty} 0
    v4 = iconst.{ty} 1
    v5 = iconst.i64 1
    jump block1(v3, v1)
block1(v6: {ty}, v7: i64):
    v8 = icmp.ult v6, v0
    brif v8, block2, block3
block2:
    v9 = ptradd v2, v7
    store v6, v9
    v10 = iadd v6, v4
    v11 = iadd v7, v5
    jump block1(v10, v11)
block3:
    return v7
}}
"
            ));
            assert!(changed);
            assert!(text.contains(&format!("block1(v6: {ty}):")), "{text}");
            let exit = &text[text.rfind("block3:").unwrap()..];
            assert!(!exit.contains("v6"), "{text}");
            assert_eq!(exit.matches("uext").count(), uext, "{text}");
        }
    }

    #[test]
    fn a_counter_that_can_pass_its_bound_keeps_its_last_value() {
        // Both sides of the test continue the loop.
        let (changed, _) = apply(
            "func @f(i64, i64) -> i64 {
block0(v0: i64, v1: i64):
    v2 = iconst.i64 0
    v3 = iconst.i64 1
    jump block1(v2)
block1(v4: i64):
    v5 = icmp.ult v4, v0
    brif v5, block2, block3
block2:
    jump block4
block3:
    v6 = icmp.eq v4, v1
    brif v6, block5, block4
block4:
    v7 = iadd v4, v3
    jump block1(v7)
block5:
    return v4
}
",
        );
        assert!(!changed);
    }

    #[test]
    fn counters_with_other_steps_stay() {
        let (changed, _) = apply(
            "func @f(i64) -> i64 {
block0(v0: i64):
    v1 = iconst.i64 1
    v2 = iconst.i64 2
    jump block1(v1, v1)
block1(v3: i64, v4: i64):
    v5 = icmp.ult v3, v0
    brif v5, block2, block3
block2:
    v6 = iadd v3, v1
    v7 = iadd v4, v2
    jump block1(v6, v7)
block3:
    return v4
}
",
        );
        assert!(!changed);
    }

    #[test]
    fn inner_loop_bound_from_removed_outer_param_stays_valid() {
        // Place the inner loop header before the outer loop header in layout
        // order so block iteration visits the inner loop first unless sorted.
        let (changed, text) = apply(
            "func @f(i64, i64, ptr) -> i64 {
block0(v0: i64, v1: i64, v2: ptr):
    v3 = iconst.i64 0
    v4 = iconst.i64 1
    jump block4(v3, v1)
block1(v5: i64):
    v6 = icmp.ult v5, v11
    brif v6, block2, block3
block2:
    v7 = ptradd v2, v5
    store v5, v7
    v8 = iadd v5, v4
    jump block1(v8)
block3:
    v9 = ptradd v2, v5
    store v5, v9
    v12 = iadd v10, v4
    v13 = iadd v11, v4
    jump block4(v12, v13)
block4(v10: i64, v11: i64):
    v14 = icmp.ult v10, v0
    brif v14, block5, block6
block5:
    jump block1(v3)
block6:
    return v11
}
",
        );
        assert!(changed);
        let header_line = text
            .lines()
            .find(|line| line.starts_with("block4("))
            .expect("outer loop header present");
        assert!(
            !header_line.contains(','),
            "outer header should have only one counter param: {header_line}\n{text}"
        );
    }

    #[test]
    fn a_count_down_becomes_a_count_up() {
        for (cond, dests) in [("ne", "block2, block3"), ("eq", "block3, block2")] {
            let (changed, text) = apply(&format!(
                "func @f(i64, ptr) {{
block0(v0: i64, v1: ptr):
    v2 = iconst.i64 0
    v3 = iconst.i64 1
    jump block1(v0, v2)
block1(v4: i64, v5: i64):
    v6 = icmp.{cond} v4, v2
    brif v6, {dests}
block2:
    v7 = ptradd v1, v5
    store v5, v7
    v8 = isub v4, v3
    v9 = iadd v5, v3
    jump block1(v8, v9)
block3:
    return
}}
"
            ));
            assert!(changed);
            assert!(text.contains("block1(v4: i64):"), "{text}");
            let test = if cond == "ne" {
                "icmp.ugt v0, v4"
            } else {
                "icmp.ule v0, v4"
            };
            assert!(text.contains(test), "{text}");
        }
    }

    #[test]
    fn a_counter_that_starts_elsewhere_starts_at_zero() {
        let (changed, text) = apply(
            "func @f(i64, i64, ptr) -> i64 {
block0(v0: i64, v1: i64, v2: ptr):
    v3 = iconst.i64 0
    v4 = iconst.i64 1
    jump block1(v0, v3)
block1(v5: i64, v6: i64):
    v7 = icmp.ult v5, v1
    brif v7, block2, block3
block2:
    v8 = ptradd v2, v6
    store v5, v8
    v9 = iadd v5, v4
    v10 = iadd v6, v4
    jump block1(v9, v10)
block3:
    return v6
}
",
        );
        assert!(changed);
        // The bound is how far the counter runs, and 0 if it starts beyond.
        assert!(text.contains("icmp.ult v0, v1"), "{text}");
        assert!(text.contains("isub v1, v0"), "{text}");
        assert!(text.contains("select"), "{text}");
        assert!(text.contains("block1(v5: i64):"), "{text}");
    }

    #[test]
    fn a_counter_that_goes_on_after_its_test_keeps_its_start() {
        // Below the bound the first loop ends and the second goes on: both
        // reach the test again after the counter has wrapped.
        for (cond, dests) in [
            ("icmp.ult v5, v1", "block3, block2"),
            ("icmp.uge v5, v1", "block2, block3"),
            ("icmp.ult v5, v1", "block4, block2"),
            ("icmp.ne v5, v3", "block3, block2"),
            ("icmp.ne v5, v3", "block4, block2"),
        ] {
            for step in ["iadd", "isub"] {
                let module = keel_ir::parse(&format!(
                    "func @f(i64, i64, ptr) -> i64 {{
block0(v0: i64, v1: i64, v2: ptr):
    v3 = iconst.i64 0
    v4 = iconst.i64 1
    jump block1(v0, v3)
block1(v5: i64, v6: i64):
    v7 = {cond}
    brif v7, {dests}
block2:
    v8 = ptradd v2, v6
    v9 = load.i64 v8
    brif v9, block4, block3
block4:
    v10 = {step} v5, v4
    v11 = iadd v6, v4
    jump block1(v10, v11)
block3:
    return v6
}}
"
                ));
                let f = &mut module.unwrap().functions[0];
                let cfg = ControlFlowGraph::compute(f);
                let dominators = DominatorTree::compute(f, &cfg);
                let header = f.blocks().nth(1).unwrap();
                let before = f.to_string();
                assert!(!count_up(f, &cfg, &dominators, header), "{f}");
                assert!(!count_from_zero(f, &cfg, &dominators, header), "{f}");
                assert_eq!(before, f.to_string());
            }
        }
    }
}
