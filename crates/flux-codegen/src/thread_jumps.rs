//! Skip blocks that only branch on a constant their predecessor passes.
//!
//! Inlined `Iterator::next` calls return an `Option` whose tag is a constant
//! on each path. Until those paths go straight to the `match` arms, keel sees
//! neither a counted loop nor an iterator it can keep out of memory.

use keel_ir::dominators::{ControlFlowGraph, DominatorTree};
use keel_ir::fxhash::{FxHashMap, FxHashSet};
use keel_ir::{Block, BlockCall, Function, InsertPoint, Inst, InstData, Value, ValueDef};
use keel_opt::{OptimizationContext, Pass};

pub(crate) struct ThreadJumps;

impl Pass for ThreadJumps {
    fn name(&self) -> &'static str {
        "thread-jumps"
    }

    fn description(&self) -> &'static str {
        "skip blocks that only branch on a constant their predecessor passes"
    }

    fn run(&self, function: &mut Function, _: &OptimizationContext) -> bool {
        run(function)
    }

    fn deterministic(&self) -> bool {
        true
    }

    fn parallel_function_pass(&self) -> bool {
        true
    }
}

/// An edge into a candidate, and which way the candidate then branches.
struct Edge {
    from: Inst,
    index: usize,
    taken: usize,
}

fn run(f: &mut Function) -> bool {
    let hoisted = hoist_constants(f);
    let candidates: Vec<(Block, Inst, usize)> = f
        .blocks()
        .filter_map(|block| branch_on_param(f, block))
        .collect();
    if candidates.is_empty() {
        return hoisted;
    }
    let cfg = ControlFlowGraph::compute(f);
    let edges: Vec<Vec<Edge>> = candidates
        .iter()
        .map(|&(block, branch, param)| constant_edges(f, &cfg, block, branch, param))
        .collect();
    if edges.iter().all(Vec::is_empty) {
        return hoisted;
    }
    let dominators = DominatorTree::compute(f, &cfg);
    let mut uses: FxHashMap<Value, Vec<(Block, Inst)>> = FxHashMap::default();
    for (&(block, _, _), edges) in candidates.iter().zip(&edges) {
        if !edges.is_empty() {
            uses.extend(f.block_params(block).iter().map(|&v| (v, Vec::new())));
        }
    }
    for (block, inst) in f.layout_insts() {
        f.inst_data(inst).for_each_operand(|value| {
            if let Some(uses) = uses.get_mut(&f.resolve(value)) {
                uses.push((block, inst));
            }
        });
    }
    // Threading adds edges to a candidate's successors. The only dominance it
    // removes is the candidate's own, so the facts above hold for the others.
    let mut touched = FxHashSet::default();
    let mut changed = hoisted;
    for (&(block, branch, _), edges) in candidates.iter().zip(edges) {
        let dests = f.inst_data(branch).branch_dests().to_vec();
        let successors: Vec<_> = dests.iter().map(|dest| dest.block).collect();
        let distinct: FxHashSet<_> = successors.iter().copied().collect();
        if edges.is_empty()
            || distinct.len() != successors.len()
            || touched.contains(&block)
            || successors.iter().any(|b| touched.contains(b))
            || cfg
                .preds(block)
                .iter()
                .any(|&pred| dominators.dominates(block, pred))
        {
            continue;
        }
        let params = f.block_params(block).to_vec();
        // Which successor's blocks use each parameter.
        let owns = |dest: Block, at: Block| {
            cfg.preds(dest) == [block] && dest != block && dominators.dominates(dest, at)
        };
        let mut needed = vec![Vec::new(); successors.len()];
        let local = params.iter().all(|&param| {
            uses[&param].iter().all(|&(at, inst)| {
                if inst == branch {
                    return true;
                }
                let Some(side) = successors.iter().position(|&dest| owns(dest, at)) else {
                    return false;
                };
                if !needed[side].contains(&param) {
                    needed[side].push(param);
                }
                true
            })
        });
        if !local {
            continue;
        }
        touched.insert(block);
        touched.extend(successors);
        for side in 0..dests.len() {
            if !edges.iter().any(|edge| edge.taken == side) {
                continue;
            }
            let dest = &dests[side];
            for &param in &needed[side] {
                let copy = f.append_block_param(dest.block, f.value_type(param));
                for &(at, inst) in &uses[&param] {
                    if inst != branch && owns(dest.block, at) {
                        replace(f, inst, param, copy);
                    }
                }
            }
            let mut args = dest.args.clone();
            args.extend(&needed[side]);
            f.replace_branch_dest(
                branch,
                side,
                BlockCall {
                    block: dest.block,
                    args: args.clone(),
                },
            );
            for edge in edges.iter().filter(|edge| edge.taken == side) {
                let passed = f.inst_data(edge.from).branch_dests()[edge.index]
                    .args
                    .clone();
                let args: Vec<_> = args
                    .iter()
                    .map(|&arg| {
                        let arg = f.resolve(arg);
                        params
                            .iter()
                            .position(|&param| param == arg)
                            .map_or(arg, |at| f.resolve(passed[at]))
                    })
                    .collect();
                for arg in &args {
                    if let Some(uses) = uses.get_mut(arg) {
                        uses.push((f.inst_block(edge.from), edge.from));
                    }
                }
                f.replace_branch_dest(
                    edge.from,
                    edge.index,
                    BlockCall {
                        block: dest.block,
                        args,
                    },
                );
            }
        }
        changed = true;
    }
    changed
}

/// Moves constants out of blocks that otherwise only branch on a parameter,
/// where they are for the edges' arguments.
fn hoist_constants(f: &mut Function) -> bool {
    let Some(entry) = f.entry_block() else {
        return false;
    };
    let constants: Vec<Inst> = f
        .blocks()
        .filter(|&block| block != entry)
        .filter_map(|block| {
            let (&branch, constants) = f.block_insts(block).split_last()?;
            tested_param(f, block, branch)?;
            let is_constant = |&inst: &Inst| {
                matches!(
                    f.inst_data(inst),
                    InstData::Iconst { .. } | InstData::Fconst { .. } | InstData::StackAddr { .. }
                )
            };
            constants.iter().all(is_constant).then_some(constants)
        })
        .flatten()
        .copied()
        .collect();
    let Some(&first) = f.block_insts(entry).first() else {
        return false;
    };
    for &inst in &constants {
        f.move_inst(inst, InsertPoint::Before(first));
    }
    !constants.is_empty()
}

/// `block` if it only branches on one of its parameters, and which one.
fn branch_on_param(f: &Function, block: Block) -> Option<(Block, Inst, usize)> {
    let &[branch] = f.block_insts(block) else {
        return None;
    };
    let param = tested_param(f, block, branch)?;
    (f.entry_block() != Some(block)).then_some((block, branch, param))
}

/// Which of `block`'s parameters `branch` tests.
fn tested_param(f: &Function, block: Block, branch: Inst) -> Option<usize> {
    let (InstData::Brif { cond: tested, .. } | InstData::Switch { arg: tested, .. }) =
        f.inst_data(branch)
    else {
        return None;
    };
    let tested = f.resolve(*tested);
    f.block_params(block).iter().position(|&p| p == tested)
}

fn constant_edges(
    f: &Function,
    cfg: &ControlFlowGraph,
    block: Block,
    branch: Inst,
    param: usize,
) -> Vec<Edge> {
    let mut edges = Vec::new();
    for &pred in cfg.preds(block) {
        let Some(&from) = f.block_insts(pred).last() else {
            continue;
        };
        if !matches!(
            f.inst_data(from),
            InstData::Jump { .. } | InstData::Brif { .. } | InstData::Switch { .. }
        ) {
            continue;
        }
        for (index, dest) in f.inst_data(from).branch_dests().iter().enumerate() {
            if dest.block == block
                && let ValueDef::Result(inst, 0) = f.value_def(f.resolve(dest.args[param]))
                && let InstData::Iconst { ty, imm } = f.inst_data(inst)
            {
                // Constants are bit patterns, written signed or unsigned.
                let bits = ty.bytes().map_or(64, |bytes| (bytes * 8).min(64));
                let same = |case: i64| (imm ^ case) << (64 - bits) == 0;
                let taken = match f.inst_data(branch) {
                    InstData::Switch { cases, .. } => {
                        let case = cases.iter().position(|&case| same(case));
                        case.map_or(0, |case| case + 1)
                    }
                    _ => usize::from(same(0)),
                };
                edges.push(Edge { from, index, taken });
            }
        }
    }
    edges
}

pub(super) fn replace(f: &mut Function, inst: Inst, old: Value, new: Value) {
    let mut data = f.inst_data(inst).clone();
    data.for_each_operand_mut(|value| {
        if f.resolve(*value) == old {
            *value = new;
        }
    });
    // The new operand has the old one's value, so what was known about the
    // instruction still holds.
    let contract = f.call_contract(inst).cloned();
    let facts = f.inst_facts(inst).cloned();
    *f.inst_data_mut(inst) = data;
    if let Some(contract) = contract {
        f.set_call_contract(inst, contract)
            .expect("the call keeps its signature");
    }
    if let Some(facts) = facts {
        f.set_inst_facts(inst, facts)
            .expect("the instruction keeps its type");
    }
}

/// Makes the parameter that a loop's condition tests the header's first.
///
/// keel recognizes a counted loop by that order, but a counter that was
/// promoted from memory comes last.
pub(crate) struct CounterFirst;

impl Pass for CounterFirst {
    fn name(&self) -> &'static str {
        "counter-first"
    }

    fn description(&self) -> &'static str {
        "make a loop's counter its header's first parameter"
    }

    fn run(&self, f: &mut Function, _: &OptimizationContext) -> bool {
        let headers: Vec<_> = f
            .blocks()
            .filter_map(|block| Some((block, late_counter(f, block)?)))
            .collect();
        if headers.is_empty() {
            return false;
        }
        let cfg = ControlFlowGraph::compute(f);
        let dominators = DominatorTree::compute(f, &cfg);
        let mut changed = false;
        for (header, counter) in headers {
            let preds = cfg.preds(header);
            let is_loop = preds.iter().any(|&p| dominators.dominates(header, p));
            let jumps: Vec<_> = preds
                .iter()
                .filter_map(|&pred| f.block_insts(pred).last().copied())
                .filter(|&inst| matches!(f.inst_data(inst), InstData::Jump { .. }))
                .collect();
            if !is_loop || jumps.len() != preds.len() {
                continue;
            }
            // Move the parameters before the counter behind it.
            for _ in 0..counter {
                let old = f.block_params(header)[0];
                let new = f.append_block_param(header, f.value_type(old));
                f.replace_all_uses(old, new);
                f.remove_block_param(header, 0);
            }
            for &jump in &jumps {
                let mut dest = f.inst_data(jump).branch_dests()[0].clone();
                dest.args.rotate_left(counter);
                f.replace_branch_dest(jump, 0, dest);
            }
            changed = true;
        }
        changed
    }

    fn deterministic(&self) -> bool {
        true
    }

    fn parallel_function_pass(&self) -> bool {
        true
    }
}

/// The position of the only parameter that `block` compares to choose its
/// successor, unless it comes first.
fn late_counter(f: &Function, block: Block) -> Option<usize> {
    let &branch = f.block_insts(block).last()?;
    let InstData::Brif { cond, .. } = f.inst_data(branch) else {
        return None;
    };
    let ValueDef::Result(compare, 0) = f.value_def(f.resolve(*cond)) else {
        return None;
    };
    let InstData::Icmp { args, .. } = f.inst_data(compare) else {
        return None;
    };
    let params = f.block_params(block);
    let at = |value| params.iter().position(|&p| p == f.resolve(value));
    match (at(args[0]), at(args[1])) {
        (Some(at), None) | (None, Some(at)) if at > 0 && f.entry_block() != Some(block) => Some(at),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(pass: &'static dyn Pass, text: &str) -> String {
        let mut module = keel_ir::parse(text).unwrap();
        assert!(pass.run(&mut module.functions[0], &OptimizationContext::default()));
        assert!(!pass.run(&mut module.functions[0], &OptimizationContext::default()));
        keel_ir::verify_module(&module).unwrap();
        keel_opt::run_passes(&mut module, &["simplify-cfg", "dce", "simplify-cfg"]).unwrap();
        module.functions[0].to_string()
    }

    #[test]
    fn iterator_tags_reach_their_arms_directly() {
        for branch in ["brif v6, block4, block5", "switch v6, block5, [1: block4]"] {
            let text = apply(
                &ThreadJumps,
                &format!(
                    "func @sum(i64) -> i64 {{
block0(v0: i64):
    v1 = iconst.i64 0
    v2 = iconst.i64 1
    jump block1(v1, v1)
block1(v3: i64, v4: i64):
    v5 = icmp.ult v3, v0
    brif v5, block2, block3(v1, v1)
block2:
    v8 = iadd v3, v2
    jump block3(v2, v8)
block3(v6: i64, v7: i64):
    {branch}
block4:
    v9 = iadd v4, v7
    jump block1(v7, v9)
block5:
    return v4
}}
"
                ),
            );
            assert!(!text.contains("block3"), "{text}");
            assert!(!text.contains("switch"), "{text}");
        }
    }

    #[test]
    fn values_used_after_the_arms_meet_keep_their_block() {
        let mut module = keel_ir::parse(
            "func @f(i64, i64) -> i64 {
block0(v0: i64, v1: i64):
    v2 = iconst.i64 0
    v3 = iconst.i64 1
    brif v0, block1(v2, v1), block1(v3, v0)
block1(v4: i64, v5: i64):
    brif v4, block2, block3
block2:
    jump block4
block3:
    jump block4
block4:
    return v5
}
",
        )
        .unwrap();
        assert!(!run(&mut module.functions[0]));
    }

    #[test]
    fn loop_counters_come_first() {
        let text = apply(
            &CounterFirst,
            "func @f(i64) -> i64 {
block0(v0: i64):
    v1 = iconst.i64 7
    v2 = iconst.i64 0
    v3 = iconst.i64 1
    jump block1(v1, v2)
block1(v4: i64, v5: i64):
    v6 = icmp.ult v5, v0
    brif v6, block2, block3
block2:
    v7 = iadd v5, v3
    v8 = imul v4, v7
    jump block1(v8, v7)
block3:
    return v4
}
",
        );
        assert!(text.contains("jump block1(v2, v1)"), "{text}");
        assert!(text.contains("jump block1(v7, v8)"), "{text}");
    }
}
