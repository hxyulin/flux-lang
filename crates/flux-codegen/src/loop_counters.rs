//! Leave a loop one counter, which nothing reads after the loop.
//!
//! Collecting into a vector counts the items it reads and the elements it
//! writes, and the last count is the vector's length. keel vectorizes neither
//! a loop with two counters nor one whose counter is read later.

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
    // Process dominating (outer) loops before inner loops so inner bounds never
    // capture an outer header parameter that is about to be removed.
    headers.sort_by_key(|&block| dom_depth(&dominators, block));
    let mut changed = false;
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
    let (start, other) = (passed(f, entry, 0), passed(f, entry, index));
    let same =
        other == start || constant(f, start).is_some() && constant(f, start) == constant(f, other);
    if !same && constant(f, start) != Some(0) {
        return false;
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
    let &Counted {
        header,
        counter,
        entry,
        ref repeats,
        step,
    } = counted;
    if step != 1 || constant(f, passed(f, entry, 0)) != Some(0) {
        return None;
    }
    let (branch, cond, [a, b]) = tested(f, header)?;
    let (bound, exit) = match cond {
        IntCC::Ult if a == counter => (b, 1),
        IntCC::Ugt if b == counter => (a, 1),
        IntCC::Uge if a == counter => (b, 0),
        IntCC::Ule if b == counter => (a, 0),
        _ => return None,
    };
    let home = match f.value_def(bound) {
        ValueDef::Result(inst, _) => f.inst_block(inst),
        ValueDef::Param(block, _) => block,
        _ => return None,
    };
    if home == header || !dominators.dominates(home, header) {
        return None;
    }
    let mut within = FxHashSet::from_iter([header]);
    let mut pending: Vec<_> = repeats
        .iter()
        .map(|&(branch, _)| f.inst_block(branch))
        .collect();
    while let Some(block) = pending.pop() {
        if within.insert(block) {
            pending.extend(cfg.preds(block));
        }
    }
    let dest = f.inst_data(branch).branch_dests()[exit].block;
    (!within.contains(&dest)).then_some((branch, exit, bound))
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
        let &InstData::Binary {
            op: BinaryOp::Iadd,
            args,
        } = f.inst_data(inst)
        else {
            return None;
        };
        match args.map(|value| f.resolve(value)) {
            [a, b] if a == param => constant(f, b),
            [a, b] if b == param => constant(f, a),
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
}
