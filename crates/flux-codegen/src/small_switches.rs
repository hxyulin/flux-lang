//! Turn a `switch` with few cases into compares.
//!
//! keel emits a jump table from four dense cases on. The table costs an
//! address, a load and an indirect branch that shares one prediction history
//! with every case. A split into two halves leaves at most a few compares,
//! each with a branch the processor predicts on its own. LLVM makes the same
//! choice for arm64, up to nine cases.

use keel_ir::{BlockCall, Function, InsertPoint, Inst, InstData, IntCC, Type};
use keel_opt::{OptimizationContext, Pass};

/// keel compares one case after another below this number.
const CHAIN: usize = 3;
/// The most cases worth splitting.
const MAX_CASES: usize = 9;

pub(crate) struct SplitSmallSwitches;

impl Pass for SplitSmallSwitches {
    fn name(&self) -> &'static str {
        "split-small-switches"
    }

    fn description(&self) -> &'static str {
        "turn a switch with few cases into compares"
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

fn run(f: &mut Function) -> bool {
    let switches: Vec<Inst> = f
        .blocks()
        .filter_map(|block| f.block_insts(block).last().copied())
        .filter(|&inst| {
            matches!(f.inst_data(inst), InstData::Switch { cases, .. }
                if (CHAIN + 1..=MAX_CASES).contains(&cases.len()))
        })
        .collect();
    let mut changed = false;
    for switch in switches {
        changed |= split(f, switch);
    }
    changed
}

/// Splits `switch` in two halves, and those again while they are too long.
fn split(f: &mut Function, switch: Inst) -> bool {
    let InstData::Switch { arg, dests, cases } = f.inst_data(switch).clone() else {
        unreachable!("only switches are split");
    };
    if cases.len() <= CHAIN {
        return false;
    }
    let ty = f.value_type(arg);
    let Some(mask) = mask(ty) else {
        return false;
    };
    let default = dests[0].clone();
    let mut arms: Vec<(i64, BlockCall)> = cases
        .iter()
        .copied()
        .zip(dests[1..].iter().cloned())
        .collect();
    arms.sort_by_key(|&(case, _)| case as u64 & mask);
    let upper = arms.split_off(arms.len().div_ceil(2));
    let middle = upper[0].0;
    let loc = f.inst_loc(switch);
    let halves = [arms, upper].map(|arms| {
        let block = f.create_block();
        let (cases, hits): (Vec<i64>, Vec<BlockCall>) = arms.into_iter().unzip();
        let dests = std::iter::once(default.clone()).chain(hits).collect();
        let cases = Box::new(cases);
        let inst = f.append_inst(block, InstData::Switch { arg, dests, cases });
        f.set_inst_loc(inst, loc);
        (block, inst)
    });
    let at = InsertPoint::Before(switch);
    let middle = f.insert_inst(at, InstData::Iconst { ty, imm: middle });
    let middle = f.inst_results(middle)[0];
    let below = InstData::Icmp {
        cond: IntCC::Ult,
        args: [arg, middle],
    };
    let below = f.insert_inst(at, below);
    let cond = f.inst_results(below)[0];
    let dests = halves.map(|(block, _)| BlockCall {
        block,
        args: Default::default(),
    });
    let dests = Box::new(dests);
    f.replace_inst(switch, InstData::Brif { cond, dests });
    for (_, half) in halves {
        split(f, half);
    }
    true
}

/// The bits of `ty` that a case is compared on.
fn mask(ty: Type) -> Option<u64> {
    match ty {
        Type::I8 => Some(u8::MAX.into()),
        Type::I16 => Some(u16::MAX.into()),
        Type::I32 => Some(u32::MAX.into()),
        Type::I64 => Some(u64::MAX),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A function that returns a number for each of `cases` and for others.
    fn switch(ty: &str, cases: &[i64]) -> String {
        let arms: Vec<String> = (cases.iter())
            .map(|case| format!("{case}: block1(v{})", 2 + case.rem_euclid(3)))
            .collect();
        format!(
            "func @f({ty}, i64, i64, i64, i64) -> i64 {{
block0(v0: {ty}, v1: i64, v2: i64, v3: i64, v4: i64):
    switch v0, block1(v1), [{}]
block1(v5: i64):
    return v5
}}
",
            arms.join(", ")
        )
    }

    fn apply(text: &str) -> (bool, String) {
        let mut module = keel_ir::parse(text).unwrap();
        let changed = run(&mut module.functions[0]);
        keel_ir::verify_module(&module).unwrap();
        assert!(!run(&mut module.functions[0]));
        (changed, module.functions[0].to_string())
    }

    #[test]
    fn a_switch_with_few_cases_is_split_into_chains() {
        let (changed, text) = apply(&switch("i32", &[5, 0, 3, 1, 4, 2]));
        assert!(changed);
        assert_eq!(text.matches("switch v0, block1(v1)").count(), 2, "{text}");
        for half in [
            "[0: block1(v2), 1: block1(v3), 2: block1(v4)]",
            "[3: block1(v2), 4: block1(v3), 5: block1(v4)]",
        ] {
            assert!(text.contains(half), "{text}");
        }
        assert_eq!(text.matches("iconst.i32 3").count(), 1, "{text}");
        assert_eq!(text.matches("icmp.ult v0").count(), 1, "{text}");
        // Halves of five are split again.
        let nine: Vec<i64> = (0..9).collect();
        let (_, text) = apply(&switch("i64", &nine));
        assert_eq!(text.matches("switch v0").count(), 4, "{text}");
    }

    #[test]
    fn negative_cases_are_the_largest() {
        let (_, text) = apply(&switch("i8", &[-1, 0, 1, -2]));
        assert!(text.contains("iconst.i8 -2"), "{text}");
        assert!(text.contains("[0: block1(v2), 1: block1(v3)]"), "{text}");
        assert!(text.contains("[-2: block1(v3), -1: block1(v4)]"), "{text}");
    }

    #[test]
    fn short_and_long_switches_stay() {
        let ten: Vec<i64> = (0..10).collect();
        for cases in [&[0, 1, 2][..], &ten] {
            assert!(!apply(&switch("i32", cases)).0);
        }
    }
}
