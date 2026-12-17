//! Optimizer scheduling and opt-in observations with replayable input.
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use keel_ir::{InstData, Module, Target};
use keel_opt::{
    InlineLimits, OptError, OptimizationContext, OptimizationReport, OptimizationTier, Pass,
    Pipeline, VectorTarget,
};

use crate::{Error, Stage, workers};

#[path = "local_indirect.rs"]
mod local_indirect;
#[path = "widened_products.rs"]
mod widened_products;

#[path = "assembly.rs"]
mod assembly;
#[path = "dead_stores.rs"]
mod dead_stores;
#[path = "loop_counters.rs"]
mod loop_counters;
#[path = "private_returns.rs"]
mod private_returns;
#[path = "short_loops.rs"]
mod short_loops;
#[path = "small_switches.rs"]
mod small_switches;
#[path = "terminal_regions.rs"]
mod terminal_regions;
#[path = "thread_jumps.rs"]
mod thread_jumps;
#[path = "vector_registers.rs"]
mod vector_registers;
#[path = "vector_slots.rs"]
mod vector_slots;

/// Flux's own function passes, scheduled by name among keel's, and the passes
/// of keel's that it changes.
static PASSES: [&dyn Pass; 10] = [
    &assembly::BesideAssembly("stack-forward"),
    &assembly::BesideAssembly("stack-promote-large"),
    &short_loops::ShortLoops { late: false },
    &short_loops::ShortLoops { late: true },
    &dead_stores::DeadStores,
    &thread_jumps::ThreadJumps,
    &thread_jumps::CounterFirst,
    &loop_counters::LoopCounters,
    &vector_slots::VectorSlots,
    &small_switches::SplitSmallSwitches,
];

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

/// Once per module, before any inlining.
const PROLOGUE: [&str; 6] = [
    "specialize-zero-flags",
    "private-aggregate-cleanup",
    "known-bits",
    "const-fold",
    "devirtualize-const-table",
    "loop-matmul",
];

/// Inlines one layer of calls and simplifies the result. Iterator chains are
/// many small functions deep, and their state lives in stack slots until
/// "stack-promote-large" moves it to registers; only then do the next calls
/// look cheap enough to inline.
const INLINE_ROUND: [&str; 23] = [
    "inline-cheap-reserve",
    "compact-unused-functions",
    "simplify-cfg",
    "canonicalize",
    "instcombine",
    "call-contracts",
    "thread-jumps",
    "simplify-cfg",
    "gvn",
    "small-memory",
    "vector-slots",
    "constant-data",
    "stack-forward",
    "stack-notrap",
    "load-reuse",
    "stack-promote-large",
    "dead-stores",
    "phi-simplify",
    "canonicalize",
    "instcombine",
    "simplify-cfg",
    // The next round's slot passes keep the arrays that the copies index
    // with constants in registers.
    "unroll-short-loops",
    "dce",
];

/// Vectorizes the loops that the rounds before it have laid bare.
const VECTORIZE: [&str; 15] = [
    "gvn",
    "branch-facts",
    "simplify-cfg",
    "dce",
    "counter-first",
    "loop-counters",
    "dce",
    "gcm",
    "adjacent-abs",
    "loop-unroll-exact",
    "fast-loop-dot",
    "loop-jam",
    "loop-vectorize",
    "loop-reduce",
    "unroll-short-loops-late",
];

/// The end of keel's full pipeline, from its first pass after the inlining
/// rounds.
const KEEL_EPILOGUE: &str = "stack-promote-large";

/// Runs after every pass that can still change a loop's shape, because
/// rotation only accepts a simplified loop.
const LATE_LOOPS: [&str; 19] = [
    // The end of keel's pipeline decides the last checks, such as the one in
    // `bytes[..8].try_into().unwrap()`, and so joins the blocks between the
    // store of a slot and its load.
    "stack-forward",
    "stack-promote-large",
    // keel's last inliners add loops that no round before has seen.
    "unroll-short-loops-late",
    "vector-slots",
    "phi-simplify",
    "instcombine",
    "dead-stores",
    "dce",
    "simplify-cfg",
    "counter-first",
    "loop-vectorize",
    "loop-reduce",
    "loop-reduce-multi",
    "loop-unroll",
    "loop-rotate",
    "phi-simplify",
    "gcm",
    "dce",
    // Other passes know a switch, and form one again from its compares.
    "split-small-switches",
];

/// What a release build inlines, more than keel does by default. A Rust loop
/// over iterators and slices reaches hundreds of small functions, so keel's
/// 128 calls per caller run out inside of it: whether the rounds of SHA-512
/// were inlined completely depended on how the program was divided, and a hash
/// took 2.6 or 3.0 ms. With 512 calls, 25 kernels ran 0.5% faster on average
/// and their size did not change.
///
/// Callees of 12 blocks and 96 instructions instead of 8 and 64 made the
/// kernels another 0.5% faster, and one that hashes strings 4 to 8%. They make
/// `fluxc` 3% larger and the kernels 6 to 11%, and builds take 1% longer. With
/// 24 blocks and 192 instructions, and larger copies between units, two
/// kernels lost their vectorized loops and ran 2.4 and 4.7 times slower.
const INLINE_LIMITS: InlineLimits = InlineLimits {
    callee_blocks: 12,
    callee_instructions: 96,
    caller_calls: 512,
    caller_growth: 8192,
};

pub(crate) fn optimize(
    module: &mut Module,
    tier: OptimizationTier,
    target: Target,
) -> Result<(), Error> {
    let context = context(target);
    let full = tier == OptimizationTier::Full;
    if full {
        mark_faults_undefined(module);
        suggest_inlining(module);
        align_large_data(module);
    }
    let limits = if full {
        INLINE_LIMITS
    } else {
        InlineLimits::default()
    };
    let directory = std::env::var_os("FLUX_KEEL_PROFILE");
    let directory = directory.as_deref().map(Path::new);
    optimize_pipeline(module, &passes(tier), context, limits, directory)?;
    if full && local_indirect::run(module) {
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
            context,
            limits,
            directory,
        )?;
    }
    if full && widened_products::run(module) {
        optimize_pipeline(
            module,
            &["dce", "instcombine", "gvn", "dce"],
            context,
            limits,
            directory,
        )?;
    }
    if full {
        optimize_pipeline(module, &LATE_LOOPS, context, limits, directory)?;
    }
    // Only the passes above use what references promise. keel's code
    // generation gives a function that still says so a fixed signature.
    for function in &mut module.functions {
        function.restrict_params.clear();
    }
    Ok(())
}

/// What keel may assume of the target. Without it, keel leaves out the passes
/// that need to know the pointer layout or the vector instructions.
fn context(target: Target) -> OptimizationContext {
    match target {
        Target::Aarch64AppleDarwin | Target::Aarch64LinuxGnu => VectorTarget::Aarch64Neon,
        Target::X86_64LinuxGnu => VectorTarget::X86Sse2,
        Target::Wasm32UnknownUnknown => VectorTarget::Portable,
    }
    .into()
}

/// Starts each object of 16 bytes or more at a multiple of 16, as LLVM does,
/// so that a vector load from it never reads two cache lines or two pages
/// because of where the linker put it. A byte table that begins 42 bytes
/// before the end of a page made XXH3 2.4 times as slow. Objects in a
/// section of their own keep their alignment, since a program may read the
/// section as one array, and so do literals, which the linker merges.
fn align_large_data(module: &mut Module) {
    for object in &mut module.data {
        if object.section.is_some() || object.literal {
            continue;
        }
        if let Some(init) = &mut object.init
            && init.align < 16
            && init.size() >= 16
        {
            init.align = 16;
        }
    }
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

/// Doubles the size of function that keel considers inlining. Its limit of eight
/// blocks suits C; a Rust iterator's `next` is often past it, because of checks
/// that disappear once it is inlined.
fn suggest_inlining(module: &mut Module) {
    for function in &mut module.functions {
        let attrs = &mut function.attrs;
        attrs.inlinehint |= !(attrs.noinline || attrs.cold || attrs.noreturn);
    }
}

fn optimize_pipeline(
    module: &mut Module,
    schedule: &[&str],
    context: OptimizationContext,
    limits: InlineLimits,
    directory: Option<&Path>,
) -> Result<(), Error> {
    if let Some(directory) = directory {
        return record(module, schedule, context, limits, directory);
    }
    pipeline(schedule)?
        .context(context)
        .inline_limits(limits)
        .workers(workers::limit())
        .run(module)
        .map_err(Error::optimize)
}

fn passes(tier: OptimizationTier) -> Vec<&'static str> {
    let standard = tier.pipeline().iter().map(|&pass| match pass {
        "unused-functions" => "compact-unused-functions",
        pass => pass,
    });
    if tier != OptimizationTier::Full {
        return standard.collect();
    }
    let epilogue = tier
        .pipeline()
        .iter()
        .rposition(|&pass| pass == KEEL_EPILOGUE);
    let mut passes = PROLOGUE.to_vec();
    for _ in 0..2 {
        passes.extend(INLINE_ROUND);
        passes.extend(INLINE_ROUND);
        passes.extend(VECTORIZE);
    }
    passes.extend([
        "stack-forward",
        "stack-notrap",
        "load-reuse",
        "simplify-cfg",
    ]);
    passes.extend(standard.skip(epilogue.expect("keel's full pipeline promotes stack slots")));
    passes
}

fn record(
    module: &mut Module,
    schedule: &[&str],
    context: OptimizationContext,
    limits: InlineLimits,
    directory: &Path,
) -> Result<(), Error> {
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
        .context(context)
        .inline_limits(limits)
        .report(&mut report)
        .run(module);
    std::fs::write(stem.with_extension("json"), report.to_json()).map_err(io)?;
    result.map_err(Error::optimize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_of_16_bytes_or_more_starts_at_a_multiple_of_16() {
        let mut module = keel_ir::parse(
            "data @table = local const align 1 { zero 42 }
data @small = local const align 1 { zero 15 }
data @text = local literal const align 1 { zero 20 }
data @placed = local section \"__DATA,__list\" const align 8 { zero 32 }
",
        )
        .unwrap();
        align_large_data(&mut module);
        let aligns: Vec<u32> = (module.data.iter())
            .map(|object| object.init.as_ref().unwrap().align)
            .collect();
        assert_eq!(aligns, [16, 1, 1, 8]);
    }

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
        record(
            &mut module,
            &passes(OptimizationTier::Full),
            context(Target::Aarch64AppleDarwin),
            INLINE_LIMITS,
            &directory,
        )
        .unwrap();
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
