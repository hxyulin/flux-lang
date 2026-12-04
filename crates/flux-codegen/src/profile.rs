//! Optimizer scheduling and opt-in observations with replayable input.
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use keel_ir::{InstData, Module};
use keel_opt::{OptError, OptimizationReport, OptimizationTier, Pass, Pipeline};

use crate::{Error, Stage, workers};

#[path = "local_indirect.rs"]
mod local_indirect;
#[path = "widened_products.rs"]
mod widened_products;

#[path = "private_returns.rs"]
mod private_returns;
#[path = "terminal_regions.rs"]
mod terminal_regions;
#[path = "thread_jumps.rs"]
mod thread_jumps;

/// Flux's own function passes, scheduled by name among keel's.
static PASSES: [&dyn Pass; 2] = [&thread_jumps::ThreadJumps, &thread_jumps::CounterFirst];

/// keel's passes by name, and flux's own.
fn pipeline<'a>(schedule: &[&str]) -> Result<Pipeline<'a>, Error> {
    let passes = schedule
        .iter()
        .map(|&name| {
            PASSES
                .into_iter()
                .find(|pass| pass.name() == name)
                .or_else(|| keel_opt::find_pass(name))
                .ok_or_else(|| OptError::UnknownPass(name.to_owned()))
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(Error::optimize)?;
    Ok(Pipeline::new(&passes))
}

pub(crate) fn share_terminal_returns(module: &mut Module) -> Result<(), Error> {
    let seeds = terminal_regions::run(module);
    if seeds.is_empty() {
        return Ok(());
    }
    private_returns::run(module, &seeds).map_err(Error::optimize)
}

pub(crate) fn optimize(
    module: &mut Module,
    tier: OptimizationTier,
    clean_imports: bool,
) -> Result<(), Error> {
    if tier == OptimizationTier::Full {
        mark_faults_undefined(module);
    }
    let mut schedule = passes(tier);
    if clean_imports {
        // Inlined dependency methods expose initialization and mutation of
        // caller-owned stack temporaries. Clean those up before and after
        // inlining newly cheap callees.
        let promote = [
            "stack-forward",
            "load-reuse",
            "stack-promote-large",
            "phi-simplify",
            "canonicalize",
            "instcombine",
            "simplify-cfg",
            "dce",
        ];
        schedule.extend(promote);
        for _ in 0..2 {
            schedule.extend([
                "inline-cheap-reserve",
                "private-aggregate-cleanup",
                "small-memory",
            ]);
            schedule.extend(promote);
        }
    }
    if clean_imports {
        schedule.extend([
            "if-convert",
            "simplify-cfg",
            "instcombine",
            "branch-facts",
            "phi-simplify",
            "simplify-cfg",
            "dce",
        ]);
    }
    let directory = std::env::var_os("FLUX_KEEL_PROFILE");
    let directory = directory.as_deref().map(Path::new);
    optimize_pipeline(module, &schedule, directory)?;
    if clean_imports && local_indirect::run(module) {
        optimize_pipeline(
            module,
            &[
                "inline-cheap-reserve",
                "simplify-cfg",
                "small-memory",
                "stack-forward",
                "load-reuse",
                "stack-promote-large",
                "phi-simplify",
                "if-convert",
                "instcombine",
                "branch-facts",
                "simplify-cfg",
                "dce",
                "compact-unused-functions",
            ],
            directory,
        )?;
    }
    if clean_imports && widened_products::run(module) {
        optimize_pipeline(module, &["dce", "instcombine", "gvn", "dce"], directory)?;
    }
    Ok(())
}

/// Says that no program relies on an ordinary access faulting. In Rust, such
/// a fault is undefined behavior; keel needs to know it to vectorize a loop.
fn mark_faults_undefined(module: &mut Module) {
    for function in &mut module.functions {
        let accesses: Vec<_> = function.layout_insts().map(|(_, inst)| inst).collect();
        for inst in accesses {
            if let InstData::Load { flags, .. } | InstData::Store { flags, .. } =
                function.inst_data_mut(inst)
            {
                flags.trap_ub = !flags.volatile;
            }
        }
    }
}

/// How many instructions inlining may copy. keel's default, half of the
/// module, runs out in Rust code: most of a module is small generic functions
/// that disappear once inlined and cleaned up.
fn inline_allowance(module: &Module) -> usize {
    4 * module
        .functions
        .iter()
        .map(|function| function.layout_insts().count())
        .sum::<usize>()
}

fn optimize_pipeline(
    module: &mut Module,
    schedule: &[&str],
    directory: Option<&Path>,
) -> Result<(), Error> {
    if let Some(directory) = directory {
        return record(module, schedule, directory);
    }
    pipeline(schedule)?
        .inline_allowance(inline_allowance(module))
        .workers(workers::limit())
        .run(module)
        .map_err(Error::optimize)
}

fn passes(tier: OptimizationTier) -> Vec<&'static str> {
    let standard = tier.pipeline();
    if keel_opt::find_pass("compact-unused-functions").is_none() {
        return standard.to_vec();
    }
    let mut passes = Vec::with_capacity(standard.len() + 3);
    for &pass in standard {
        // Promotion skips functions that still have unreachable blocks.
        if tier == OptimizationTier::Full && pass == "stack-promote-large" {
            passes.push("simplify-cfg");
        }
        passes.push(if pass == "unused-functions" {
            "compact-unused-functions"
        } else {
            pass
        });
        if tier == OptimizationTier::Full && pass == "inline-cheap-reserve" {
            passes.push("compact-unused-functions");
        }
        // Inlining has exposed these jumps; the next simplify-cfg removes
        // the blocks they skip.
        if tier == OptimizationTier::Full && pass == "call-contracts" {
            passes.push("thread-jumps");
        }
        // Iterators leave memory here, after keel's last vectorizer run.
        if tier == OptimizationTier::Full && pass == "stack-promote-large" {
            passes.extend([
                "phi-simplify",
                "gvn",
                "branch-facts",
                "simplify-cfg",
                "dce",
                "counter-first",
                "loop-vectorize",
            ]);
        }
    }
    passes
}

fn record(module: &mut Module, schedule: &[&str], directory: &Path) -> Result<(), Error> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let io = |error| Error::io(Stage::Write, "cannot write keel optimizer profile", error);
    std::fs::create_dir_all(directory).map_err(io)?;
    let stem = directory.join(format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut input =
        BufWriter::new(std::fs::File::create(stem.with_extension("input.kl")).map_err(io)?);
    write!(input, "{module}").map_err(io)?;
    input.flush().map_err(io)?;
    let mut report = OptimizationReport::default();
    let result = pipeline(schedule)?
        .inline_allowance(inline_allowance(module))
        .report(&mut report)
        .run(module);
    std::fs::write(stem.with_extension("json"), report.to_json()).map_err(io)?;
    result.map_err(Error::optimize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compacting_cleanup_removes_inlined_bodies_before_the_next_round() {
        if keel_opt::find_pass("compact-unused-functions").is_none() {
            eprintln!("skipped: backend does not expose compacting cleanup");
            return;
        }
        let mut module = keel_ir::parse("func @helper(i64) -> i64 cc(fast) local {\nblock0(v0: i64):\n v1 = iconst.i64 1\n v2 = iadd v0, v1\n return v2\n}\nfunc @live(i64) -> i64 {\nblock0(v0: i64):\n v1 = call @helper(v0)\n return v1\n}").unwrap();
        let mut report = OptimizationReport::default();
        pipeline(&passes(OptimizationTier::Full))
            .unwrap()
            .report(&mut report)
            .run(&mut module)
            .unwrap();
        keel_ir::verify_module(&module).unwrap();
        let mut rounds = report
            .invocations
            .iter()
            .filter(|pass| pass.pass == "inline-cheap-reserve" && pass.function.is_none());
        assert_eq!(rounds.next().unwrap().before.functions, 2);
        assert_eq!(
            rounds.next().unwrap().before.functions,
            1,
            "an inlined private body must not reach the next inlining round"
        );
        assert_eq!(module.functions.len(), 1);
    }

    #[test]
    fn observations_preserve_optimized_ir_and_save_replayable_input() {
        let mut module = keel_ir::parse(
            "func @probe() -> i64 {\nblock0:\n v0 = iconst.i64 7\n v1 = iconst.i64 0\n v2 = iadd v0, v1\n return v2\n}\n",
        )
        .unwrap();
        let original = module.to_string();
        let mut expected = module.clone();
        pipeline(&passes(OptimizationTier::Full))
            .unwrap()
            .run(&mut expected)
            .unwrap();
        let directory =
            std::env::temp_dir().join(format!("flux-keel-profile-{}", std::process::id()));
        record(&mut module, &passes(OptimizationTier::Full), &directory).unwrap();
        assert_eq!(module.to_string(), expected.to_string());
        let files: Vec<_> = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(files.len(), 2);
        let input = files
            .iter()
            .find(|path| path.extension().unwrap() == "kl")
            .unwrap();
        let replay = std::fs::read_to_string(input).unwrap();
        assert_eq!(replay, original);
        keel_ir::verify_module(&keel_ir::parse(&replay).unwrap()).unwrap();
        let report = files
            .iter()
            .find(|path| path.extension().unwrap() == "json")
            .unwrap();
        assert!(
            std::fs::read_to_string(report)
                .unwrap()
                .contains("\"pass\"")
        );
        std::fs::remove_dir_all(directory).unwrap();
    }
}
