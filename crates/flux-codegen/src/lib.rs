//! Code generation through keel, entirely in-process: MIR to keel IR
//! ([`lower_module`]), keel IR to a native object ([`compile_object`]),
//! and the object to an executable with keel's own linker
//! ([`link_executable`]). Linux uses the C driver to locate installed runtime
//! objects and libraries; linking stays in-process.
//!
//! Each MIR local becomes a keel variable and keel's `FunctionBuilder`
//! constructs SSA form, so MIR's many temporaries cost nothing. `bool` is
//! an `i8` holding 0 or 1, and `()` and `!` have no value at all.
//!
//! Rust functions get mangled symbol names, so they cannot collide with C
//! functions; the C `main` the platform calls is a small wrapper that
//! calls the Rust `main` and returns 0. A failed MIR assertion calls libc's
//! `abort`, as a panic does with `panic=abort`.

mod aarch64_asm;
mod darwin_names;
mod digest;
mod error;
pub mod jit;
mod leb;
mod partition;
pub use error::{Error, Stage};
mod lifecycle;
mod linux;
mod lower;
mod native;
mod nounwind;
mod profile;
mod slice_last;
mod summary;
mod units;
mod wide_dispatch;
pub use flux_hir::workers;

use std::path::{Path, PathBuf};

pub use flux_ty_ir::type_identity::DefinitionOrdinalPrefix;
pub use keel_ir::{Module, Target};
pub use keel_opt::OptimizationTier;
pub use lower::{
    COVERED, Compilation, LibraryCode, LibraryEdit, LibraryReachability, LoweredCrate,
    LoweringTimings, NativeDefinitions, NativeRootPlan, NativeRootReuse, OutputKind, ProgramReuse,
    SharedDefinitions, SharedLowering, StoreSummaries, StoredSummaries, SummaryRecord,
    closure_source_positions, enable_reuse, expect_program, lower_crate,
    lower_crate_with_requirements, lower_linked_executable, lower_module, lower_native_entry,
    lower_native_object, lower_native_object_with_ordinals, lower_partitioned_crate, lower_program,
    lower_shared_program, lower_summarized, lower_with_library_roots,
    lower_with_native_definitions, lower_with_optimization, lower_with_requirements_and_timings,
    lower_with_timings, share_instances,
};
pub use native::{NativeLink, NativeLinkInputs};
pub use partition::{
    InlineCopies, OwnedPartition, Partition, PartitionEdit, PartitionPlan, release,
};
pub use slice_last::CallHints;
pub use units::split_fast_module;

/// Verifies, optimizes and compiles `module` to an object file for
/// `target`.
pub fn compile_object(
    module: &mut keel_ir::Module,
    target: Target,
    tier: OptimizationTier,
) -> Result<Vec<u8>, Error> {
    compile_object_inner(
        module,
        target,
        tier,
        flux_mir::PanicStrategy::Abort,
        None,
        None,
    )
}

/// Compiles an object with an explicit panic strategy.
///
/// Modules lowered from unwind MIR require `Unwind`, including modules whose
/// functions only forward calls. This retains unwind tables in ordinary frames.
/// The panic runtime and strategy-compatible dependency objects must be linked
/// by the caller. Unwind emission currently supports arm64 macOS only.
///
/// # Errors
/// Returns a staged error for an unsupported target, invalid IR, optimization,
/// native code generation or assembly.
pub fn compile_object_with_panic_strategy(
    module: &mut keel_ir::Module,
    target: Target,
    tier: OptimizationTier,
    panic_strategy: flux_mir::PanicStrategy,
) -> Result<Vec<u8>, Error> {
    compile_object_inner(module, target, tier, panic_strategy, None, None)
}

/// The optimization policy of an object build. Every policy selects native
/// instructions the same way.
#[derive(Clone, Copy, Debug)]
pub enum ObjectOptimization {
    /// One of keel's pipelines, with flux's changes to it.
    Tier(OptimizationTier),
    /// Size-focused optimization for objects built with the debug profile.
    CompactDebug,
    /// Short IR optimization.
    FastBuild,
    /// Optimize the startup and execution of a native build-script executable.
    BuildScript,
}

impl ObjectOptimization {
    /// Whether the object is for a debug build, where keel runs few passes or
    /// none and lowering makes up for the cheapest of them.
    pub fn is_debug(self) -> bool {
        matches!(
            self,
            Self::CompactDebug | Self::Tier(OptimizationTier::None)
        )
    }
}
/// Object policy carried independently of optimization and timing observations.
#[derive(Clone, Copy, Debug)]
pub struct ObjectOptions {
    pub optimization: ObjectOptimization,
    pub panic_strategy: flux_mir::PanicStrategy,
}
/// Compiles an object with explicit policy and panic strategy.
///
/// # Errors
/// Returns staged verification, optimization, code generation or assembly errors.
pub fn compile_object_with_options(
    module: &mut Module,
    target: Target,
    options: ObjectOptions,
) -> Result<Vec<u8>, Error> {
    compile_options(module, target, options, None, None)
}
/// The timed equivalent of [`compile_object_with_options`].
pub fn compile_object_with_options_and_timings(
    module: &mut Module,
    target: Target,
    options: ObjectOptions,
) -> (Result<Vec<u8>, Error>, ObjectTimings) {
    let mut timings = ObjectTimings::default();
    let result = compile_options(module, target, options, None, Some(&mut timings));
    (result, timings)
}
/// Compile a lowered crate, retaining type information used by native optimization.
///
/// # Errors
/// Returns staged verification, optimization, code generation or assembly errors.
pub fn compile_lowered_object(
    lowered: &mut LoweredCrate,
    target: Target,
    options: ObjectOptions,
    timings: Option<&mut ObjectTimings>,
) -> Result<Vec<u8>, Error> {
    lowered.library = None;
    compile_options(
        &mut lowered.module,
        target,
        options,
        Some(&lowered.call_hints),
        timings,
    )
}

/// Compiles one unit of a lowered crate. `hints` come from the whole crate.
///
/// # Errors
/// Returns staged verification, optimization, code generation or assembly errors.
pub fn compile_unit(
    module: &mut Module,
    hints: &CallHints,
    target: Target,
    options: ObjectOptions,
) -> Result<Vec<u8>, Error> {
    compile_options(module, target, options, Some(hints), None)
}

fn compile_options(
    module: &mut Module,
    target: Target,
    options: ObjectOptions,
    call_hints: Option<&slice_last::CallHints>,
    timings: Option<&mut ObjectTimings>,
) -> Result<Vec<u8>, Error> {
    let tier = match options.optimization {
        ObjectOptimization::Tier(tier) => tier,
        ObjectOptimization::CompactDebug => OptimizationTier::Size,
        ObjectOptimization::FastBuild => OptimizationTier::Fast,
        ObjectOptimization::BuildScript => OptimizationTier::Balanced,
    };
    compile_object_inner(
        module,
        target,
        tier,
        options.panic_strategy,
        call_hints,
        timings,
    )
}

/// Uses the short IR pipeline, the compiler's opt-in fast-build policy.
///
/// # Errors
/// Returns a staged backend error for invalid IR or failed optimization,
/// native code generation or assembly.
pub fn compile_fast_object(module: &mut keel_ir::Module, target: Target) -> Result<Vec<u8>, Error> {
    compile_object_inner(
        module,
        target,
        OptimizationTier::Fast,
        flux_mir::PanicStrategy::Abort,
        None,
        None,
    )
}

/// Completed or failed backend scopes. `None` means the scope was not reached.
/// Codegen excludes encoding done by its chunk callback; assembly includes that
/// encoding and final object emission. A codegen failure can retain partial assembly
/// time when earlier chunks were encoded. These are not a total: error formatting
/// and destruction of backend temporaries
/// can happen outside the measured calls.
#[derive(Default, Debug)]
pub struct ObjectTimings {
    pub verify: Option<std::time::Duration>,
    pub optimize: Option<std::time::Duration>,
    pub codegen: Option<std::time::Duration>,
    pub assemble: Option<std::time::Duration>,
}

/// The opt-in equivalent of [`compile_object`], retaining partial timings on errors.
/// The ordinary entry point performs no clock reads.
pub fn compile_object_with_timings(
    module: &mut keel_ir::Module,
    target: Target,
    tier: OptimizationTier,
) -> (Result<Vec<u8>, Error>, ObjectTimings) {
    let mut timings = ObjectTimings::default();
    let result = compile_object_inner(
        module,
        target,
        tier,
        flux_mir::PanicStrategy::Abort,
        None,
        Some(&mut timings),
    );
    (result, timings)
}

/// The timed equivalent of [`compile_fast_object`].
/// The result contains the same errors; timings retain completed scopes on failure.
pub fn compile_fast_object_with_timings(
    module: &mut keel_ir::Module,
    target: Target,
) -> (Result<Vec<u8>, Error>, ObjectTimings) {
    let mut timings = ObjectTimings::default();
    let result = compile_object_inner(
        module,
        target,
        OptimizationTier::Fast,
        flux_mir::PanicStrategy::Abort,
        None,
        Some(&mut timings),
    );
    (result, timings)
}

fn measured<T>(slot: Option<&mut Option<std::time::Duration>>, f: impl FnOnce() -> T) -> T {
    let Some(slot) = slot else { return f() };
    let start = std::time::Instant::now();
    let result = f();
    *slot = Some(start.elapsed());
    result
}

enum Assembler {
    Darwin(Box<keel_asm::ProgramAssembler>),
    Elf(Box<keel_asm::ObjectAssembler>),
}

/// One piece of a module's program on its way to the assembler.
enum Chunk {
    Plain(keel_asm_ir::Program),
    /// Encoded by the codegen worker that compiled it.
    Encoded(Box<keel_asm::EncodedProgram>),
}

/// Functions that repay another code generation thread.
const FUNCTIONS_PER_WORKER: usize = 16;

/// Jobs from which codegen workers encode their own chunks. Measured on an
/// 18-core machine: encoding on workers costs up to 7% of code generation
/// with 2 to 12 jobs and saves 6% to 17% with 18.
const ENCODING_WORKER_JOBS: usize = 16;

/// Permit explicit assembly in functions whose callers establish the CPU
/// feature preconditions.
fn darwin_features() -> keel_asm::TargetFeatures {
    keel_asm::TargetFeatures::default()
        .with_fp16()
        .with_pmull()
        .with_aes()
        .with_rdm()
        .with_jscvt()
        .with_fhm()
        .with_dotprod()
        .with_crc32()
        .with_sha1()
        .with_sha256()
}

const SPIN_LOOP_TEMPLATE: &str = "/* spin_loop */";

fn select_spin_loops(module: &mut Module, target: Target) {
    let instruction = match target {
        Target::Aarch64AppleDarwin | Target::Aarch64LinuxGnu => "isb sy",
        Target::X86_64LinuxGnu => "pause",
        Target::Wasm32UnknownUnknown => "",
    };
    for function in &mut module.functions {
        let hints: Vec<_> = function
            .layout_insts()
            .filter_map(|(_, inst)| {
                matches!(
                    function.inst_data(inst),
                    keel_ir::InstData::InlineAsm { asm, .. } if asm.template == SPIN_LOOP_TEMPLATE
                )
                .then_some(inst)
            })
            .collect();
        for inst in hints {
            if let keel_ir::InstData::InlineAsm { asm, .. } = function.inst_data_mut(inst) {
                asm.template = instruction.into();
            }
        }
    }
}

fn compile_object_inner(
    module: &mut keel_ir::Module,
    target: Target,
    tier: OptimizationTier,
    panic_strategy: flux_mir::PanicStrategy,
    call_hints: Option<&slice_last::CallHints>,
    mut timings: Option<&mut ObjectTimings>,
) -> Result<Vec<u8>, Error> {
    if target == Target::Aarch64LinuxGnu {
        return Err(Error::message(
            Stage::Codegen,
            "code generation for AArch64 Linux is not supported yet",
        ));
    }
    if panic_strategy == flux_mir::PanicStrategy::Unwind && target != Target::Aarch64AppleDarwin {
        return Err(Error::message(
            Stage::Codegen,
            "panic=unwind is supported only for arm64 macOS",
        ));
    }
    if panic_strategy == flux_mir::PanicStrategy::Abort
        && module
            .functions
            .iter()
            .any(|f| f.personality.as_deref() == Some(lower::UNWIND_PERSONALITY))
    {
        return Err(Error::message(
            Stage::Codegen,
            "unwind MIR requires panic=unwind object emission",
        ));
    }
    if panic_strategy == flux_mir::PanicStrategy::Unwind {
        measured(timings.as_deref_mut().map(|t| &mut t.optimize), || {
            nounwind::run(module)
        });
    }
    if let Err(errors) = measured(timings.as_deref_mut().map(|t| &mut t.verify), || {
        keel_ir::verify_module(module)
    }) {
        let lines: Vec<String> = errors.iter().map(|e| format!("  {e}")).collect();
        return Err(Error::message(
            Stage::Verify,
            format!(
                "internal error: flux produced invalid keel IR:\n{}\n{module}",
                lines.join("\n")
            ),
        ));
    }
    let full = tier == OptimizationTier::Full;
    let dispatches = measured(timings.as_deref_mut().map(|t| &mut t.optimize), || {
        let dispatches = if full && call_hints.is_some() {
            wide_dispatch::keep_large_dispatch_arms_out_of_line(module)
        } else {
            Default::default()
        };
        profile::optimize(module, tier, target)?;
        if full {
            profile::share_terminal_returns(module)?;
            if let Some(hints) = call_hints {
                slice_last::fuse(module, hints);
            }
        }
        Ok(dispatches)
    })?;
    select_spin_loops(module, target);
    let dispatch_allocator = wide_dispatch::Allocator(&dispatches);
    let optimized_arm = tier == OptimizationTier::Full
        && matches!(target, Target::Aarch64AppleDarwin | Target::Aarch64LinuxGnu);
    let allocator: &(dyn keel_codegen::regalloc::RegisterAllocator + Sync) = if optimized_arm {
        // Values may also live in x0 to x7 between calls. The plain tiers
        // leave those free, copy every parameter out of them, and give a leaf
        // with eight values a frame to save x19 in.
        &keel_codegen::regalloc::CallSiteAllocator {
            base: keel_codegen::regalloc::AllocationTier::Bounded,
        }
    } else if dispatches.is_empty() {
        &keel_codegen::regalloc::AllocationTier::Full
    } else {
        &dispatch_allocator
    };
    // Folding addresses and comparisons into the instructions that use them
    // leaves so much less to allocate and encode that it costs no build time.
    let pipeline = keel_codegen::CodegenPipeline {
        selector: &keel_codegen::SelectionTier::Full,
        allocator,
    };
    let mut assembler = match target {
        Target::Aarch64AppleDarwin => Some(Assembler::Darwin(Box::new(
            keel_asm::ProgramAssembler::new(darwin_features())
                // A frame with a landing pad names flux's own personality. The
                // system assembler's rule would give each one a DWARF entry; an
                // image has three compact personality slots, and flux, C++ and
                // Objective-C fill at most those.
                .with_compact_personalities(keel_asm::CompactPersonalities::Any),
        ))),
        Target::X86_64LinuxGnu => {
            let features = keel_codegen::x86_features::module_features(module, Default::default())
                .map_err(Error::codegen)?;
            Some(Assembler::Elf(Box::new(
                keel_asm::ObjectAssembler::with_features(
                    target,
                    keel_asm::TargetFeatures::default(),
                    features,
                )
                .map_err(Error::assemble)?,
            )))
        }
        Target::Aarch64LinuxGnu | Target::Wasm32UnknownUnknown => None,
    };
    let timed = timings.is_some();
    let mut encoding = std::time::Duration::ZERO;
    let mut emitted = false;
    let mut asm_labels = aarch64_asm::NumericLabels::default();
    let start = timed.then(std::time::Instant::now);
    let mut emission = keel_codegen::EmissionOptions::default();
    // As keel's own -O3 does. It also pairs loads and stores.
    emission.pressure_schedule = optimized_arm;
    // Orders blocks by how often they probably run, panics last.
    emission.place_blocks = optimized_arm;
    if panic_strategy == flux_mir::PanicStrategy::Unwind {
        emission.unwind_tables = keel_codegen::UnwindTables::All;
    }
    let lifecycle = lifecycle::Sections::prepare(module, target)?;
    let (darwin_sections, darwin_symbols) = if target == Target::Aarch64AppleDarwin {
        (
            darwin_names::Sections::prepare(module),
            darwin_names::Symbols::prepare(module),
        )
    } else {
        Default::default()
    };
    let mut sink = |chunk: Chunk| {
        if let Some(assembler) = &mut assembler {
            let start = timed.then(std::time::Instant::now);
            match chunk {
                Chunk::Encoded(chunk) => match assembler {
                    Assembler::Darwin(assembler) => assembler.push_encoded(*chunk),
                    Assembler::Elf(_) => unreachable!("only Darwin chunks are encoded apart"),
                },
                Chunk::Plain(mut chunk) => {
                    if target == Target::Aarch64AppleDarwin {
                        for item in &mut chunk.items {
                            if let keel_asm_ir::Item::Text(text) = item {
                                if let std::borrow::Cow::Owned(rewritten) = asm_labels.rewrite(text)
                                {
                                    *text = rewritten;
                                }
                                if let std::borrow::Cow::Owned(rewritten) =
                                    aarch64_asm::compatible_source(text)
                                {
                                    *text = rewritten;
                                }
                            }
                        }
                    }
                    lifecycle.rewrite(&mut chunk);
                    match assembler {
                        Assembler::Darwin(assembler) => {
                            leb::resolve(&mut chunk);
                            assembler.push(chunk);
                        }
                        Assembler::Elf(assembler) => assembler.push(chunk),
                    }
                }
            }
            emitted = true;
            if let Some(start) = start {
                encoding += start.elapsed();
            }
        }
    };
    // The AArch64 emitter has no module assembly hook. Append these
    // fragments directly, after optimization has accounted for their symbols.
    let darwin_assembly = if target == Target::Aarch64AppleDarwin {
        std::mem::take(&mut module.assembly)
    } else {
        Vec::new()
    };
    if !darwin_assembly.is_empty() {
        sink(Chunk::Plain(keel_asm_ir::Program {
            items: darwin_assembly
                .iter()
                .cloned()
                .map(keel_asm_ir::Item::Text)
                .collect(),
        }));
    }
    let jobs = (workers::limit().get()).min(1 + module.functions.len() / FUNCTIONS_PER_WORKER);
    let parallel =
        jobs > 1 && matches!(target, Target::Aarch64AppleDarwin | Target::X86_64LinuxGnu);
    let result = if parallel {
        // Keep one slot for the coordinator, which assembles chunks in order.
        let workers = std::num::NonZeroUsize::new(jobs - 1).unwrap();
        // The budget bounds the finished chunks that wait for this thread.
        // On Darwin, workers encode their chunks once more wait than there
        // are workers, and the assembler keeps the encoded form anyway. No
        // bound is needed there, and a small one makes every worker wait
        // behind each large function.
        let budget = if target == Target::Aarch64AppleDarwin {
            module.functions.len()
        } else {
            jobs.saturating_mul(2)
        };
        let budget = std::num::NonZeroUsize::new(budget).unwrap();
        let options = keel_codegen::parallel::Options {
            target,
            pipeline: keel_codegen::parallel::Pipeline {
                selector: &keel_codegen::SelectionTier::Full,
                allocator,
            },
            emission,
            pools: None,
            workers,
            budget,
        };
        // With many workers this thread falls behind, and workers then
        // encode the Darwin chunks that hold no assembly text. Text stays in
        // order on this thread: numeric labels carry state from one chunk to
        // the next. With fewer workers this thread keeps up, and encoding on
        // a worker only takes time from code generation.
        let encode_on_workers =
            target == Target::Aarch64AppleDarwin && jobs >= ENCODING_WORKER_JOBS;
        let features = darwin_features();
        let lifecycle = &lifecycle;
        let encode = move |mut chunk: keel_asm_ir::Program| {
            let text = |item: &keel_asm_ir::Item| matches!(item, keel_asm_ir::Item::Text(_));
            if target != Target::Aarch64AppleDarwin || chunk.items.iter().any(text) {
                return Chunk::Plain(chunk);
            }
            lifecycle.rewrite(&mut chunk);
            leb::resolve(&mut chunk);
            Chunk::Encoded(Box::new(keel_asm::EncodedProgram::encode(chunk, features)))
        };
        if !encode_on_workers {
            std::thread::scope(|scope| {
                keel_codegen::parallel::program_chunks(
                    module,
                    options,
                    &|job| {
                        scope.spawn(move || job.run());
                    },
                    &mut |chunk| sink(Chunk::Plain(chunk)),
                )
            })
        } else {
            std::thread::scope(|scope| {
                keel_codegen::parallel::program_chunks_mapped(
                    module,
                    options,
                    &|job| {
                        scope.spawn(move || job.run());
                    },
                    None,
                    &encode,
                    &mut |chunk| {
                        sink(match chunk {
                            keel_codegen::parallel::Chunk::Program(chunk) => Chunk::Plain(chunk),
                            keel_codegen::parallel::Chunk::Mapped(chunk) => chunk,
                        })
                    },
                )
            })
        }
    } else {
        keel_codegen::Request::new(target, pipeline)
            .emission(emission)
            .program_chunks(module, &mut |chunk| sink(Chunk::Plain(chunk)))
    };
    darwin_symbols.restore(module);
    darwin_sections.restore(module);
    lifecycle.restore(module);
    if target == Target::Aarch64AppleDarwin {
        module.assembly = darwin_assembly;
    }
    if let (Some(timings), Some(start)) = (timings.as_deref_mut(), start) {
        // Encoding happens inside the codegen callback. Keep the two scopes exclusive.
        timings.codegen = Some(start.elapsed().saturating_sub(encoding));
        timings.assemble = emitted.then_some(encoding);
    }
    result.map_err(Error::codegen)?;
    if asm_labels.has_preprocessed_numeric_labels() {
        return Err(Error::message(
            Stage::Assemble,
            "numeric labels with assembly preprocessing are not supported yet",
        ));
    }
    let start = timed.then(std::time::Instant::now);
    let result = match assembler {
        Some(Assembler::Darwin(assembler)) => assembler
            .finish_assembly()
            .and_then(|mut assembly| {
                darwin_sections.restore_assembly(&mut assembly);
                darwin_symbols.restore_assembly(&mut assembly);
                darwin_names::hide_constant_names(&mut assembly);
                assembly.to_macho()
            })
            .map_err(Error::assemble),
        Some(Assembler::Elf(assembler)) => assembler.finish().map_err(Error::assemble),
        None => Err(Error::message(
            Stage::Codegen,
            match target {
                Target::Aarch64LinuxGnu => "code generation for AArch64 Linux is not supported yet",
                Target::Wasm32UnknownUnknown => {
                    "code generation for WebAssembly is not supported yet"
                }
                _ => unreachable!("supported object targets have an assembler"),
            },
        )),
    };
    if let (Some(timings), Some(start)) = (timings, start) {
        timings.assemble = Some(encoding + start.elapsed());
    }
    result
}

/// Links `object` against the C library into an executable at `output`.
/// Returns the linker's warnings.
pub fn link_executable(object: &[u8], target: Target, output: &Path) -> Result<Vec<String>, Error> {
    link_executable_with_libraries(object, target, output, &NativeLink::default())
}

/// Links an object and the native libraries collected from the source graph
/// and its build scripts. Object-only callers may use [`link_executable`].
pub fn link_executable_with_libraries(
    object: &[u8],
    target: Target,
    output: &Path,
    native: &NativeLink,
) -> Result<Vec<String>, Error> {
    let input = ObjectInput {
        name: "flux.o",
        bytes: object,
    };
    link_objects(&[input], target, output, native)
}

/// Resolves native-library and platform inputs for executable freshness checks.
///
/// Repeating this resolution detects changes in search-path precedence. Dynamic
/// interfaces include their resolved exports and weak exports in `context`, so
/// transitive SDK reexports remain tracked without a second interface parser.
///
/// # Errors
///
/// Returns the same SDK, runtime-file and native-library resolution failures as
/// executable linking. A freshness caller can treat these failures as a miss.
pub fn native_link_inputs(target: Target, native: &NativeLink) -> Result<NativeLinkInputs, Error> {
    match target {
        Target::Aarch64AppleDarwin => Ok(native::darwin(native)?.inputs()),
        Target::X86_64LinuxGnu => linux::inputs(native),
        Target::Aarch64LinuxGnu => Err(Error::message(
            Stage::Link,
            "linking for AArch64 Linux is not supported yet",
        )),
        Target::Wasm32UnknownUnknown => Err(Error::message(
            Stage::Link,
            "linking for WebAssembly is not supported yet",
        )),
    }
}

/// Resolves the native inputs for an already selected macOS SDK.
pub fn macos_link_inputs(native: &NativeLink, sdk: &Path) -> Result<NativeLinkInputs, Error> {
    Ok(native::darwin_at(native, sdk.to_owned())?.inputs())
}

/// A macOS SDK and libraries resolved for one executable link.
pub struct ResolvedMacosLink(native::DarwinLibraries);

impl ResolvedMacosLink {
    /// Loads the native libraries and SDK files used by the link.
    pub fn resolve(native: &NativeLink) -> Result<Self, Error> {
        native::darwin(native).map(Self)
    }

    /// Loads the link inputs for an already validated SDK selection.
    pub fn resolve_in_sdk(native: &NativeLink, sdk: PathBuf) -> Result<Self, Error> {
        native::darwin_at(native, sdk).map(Self)
    }

    /// The SDK these inputs came from.
    pub fn sdk(&self) -> &Path {
        &self.0.sdk
    }

    /// Uses the loaded files for a link with the same
    /// [`file_selection`](NativeLink::file_selection) and its own settings.
    #[must_use]
    pub fn for_link(mut self, native: &NativeLink) -> Self {
        self.0.fold_identical = native.fold_identical;
        self.0.strip_symbols = native.strip_symbols;
        self
    }

    /// Describes the loaded inputs, including the resolved exports and archives.
    pub fn inputs(&self) -> NativeLinkInputs {
        self.0.inputs()
    }

    /// Links against these same inputs and atomically installs the executable.
    pub fn write(self, objects: &[ObjectInput<'_>], output: &Path) -> Result<Vec<String>, Error> {
        if std::env::var_os("FLUX_EXPERIMENT_STREAM_NATIVE_LINK").is_some() {
            return self.0.link_signed(objects, output);
        }
        let executable = self.0.link(objects)?;
        keel_link::write_signed(&executable, output)
            .map_err(|message| Error::message(Stage::Write, message))?;
        Ok(executable.warnings)
    }
}

/// One native object supplied to the executable link.
#[derive(Debug, Clone, Copy)]
pub struct ObjectInput<'a> {
    /// A diagnostic label, such as the owning crate's object member name.
    pub name: &'a str,
    /// Relocatable native object bytes extracted from a validated artifact.
    pub bytes: &'a [u8],
}

/// Links native objects and requested native libraries into a native executable.
///
/// The caller supplies the executable object and each dependency object exactly
/// once. Inputs are object bytes, not `.flib` archives; artifact resolution and
/// dependency deduplication happen before this call. Returns linker warnings.
/// Supports native arm64 macOS and x86-64 Linux executable linking.
///
/// # Errors
///
/// Reports unsupported targets, SDK or native-library lookup failures, invalid
/// objects, unresolved or duplicate symbols, and output-writing failures.
pub fn link_objects(
    objects: &[ObjectInput<'_>],
    target: Target,
    output: &Path,
    native: &NativeLink,
) -> Result<Vec<String>, Error> {
    link_objects_with_inputs(objects, target, output, native).map(|(warnings, _)| warnings)
}

/// Builds an in-memory Darwin image whose imports identify live candidate symbols.
///
/// The probe resolves candidate imports against a temporary weak interface.
/// Its image stays in memory. A regular link must validate the real objects.
/// # Errors
/// Reports failures loading native inputs or probing the link.
pub fn probe_specialization_imports(
    objects: &[ObjectInput<'_>],
    native: &NativeLink,
    candidate_library: &str,
    candidates: &std::collections::HashSet<String>,
) -> Result<Vec<u8>, Error> {
    let mut resolved = native::darwin(native)?;
    // Only the image's imports matter, and neither step changes them.
    resolved.fold_identical = false;
    resolved.strip_symbols = false;
    let mut symbols = keel_link::SymbolSet::default();
    for name in candidates {
        symbols.insert(name);
    }
    resolved.dylibs.push(keel_link::Dylib {
        install_name: candidate_library.to_owned(),
        weak_exports: symbols.clone(),
        exports: symbols,
    });
    resolved.link(objects).map(|executable| executable.bytes)
}

/// Links an executable and reports the native inputs actually consumed.
///
/// The returned context includes digests of the retained archive/runtime bytes
/// passed to the linker, not a later filesystem read. Freshness callers can
/// compare it with pre-link and post-link inspections to reject input races.
///
/// # Errors
///
/// Returns the same linking and output-writing errors as [`link_objects`].
pub fn link_objects_with_inputs(
    objects: &[ObjectInput<'_>],
    target: Target,
    output: &Path,
    native: &NativeLink,
) -> Result<(Vec<String>, NativeLinkInputs), Error> {
    match target {
        Target::Aarch64AppleDarwin => {
            let resolved = ResolvedMacosLink::resolve(native)?;
            let consumed = resolved.inputs();
            Ok((resolved.write(objects, output)?, consumed))
        }
        Target::X86_64LinuxGnu => linux::link(objects, output, native),
        Target::Aarch64LinuxGnu => Err(Error::message(
            Stage::Link,
            "linking for AArch64 Linux is not supported yet",
        )),
        Target::Wasm32UnknownUnknown => Err(Error::message(
            Stage::Link,
            "linking for WebAssembly is not supported yet",
        )),
    }
}

/// The version of the macOS SDK at `sdk`, from its `SDKSettings.json`,
/// encoded as the build-version load command wants it: `xxxx.yy.zz` as
/// `0xXXXXYYZZ`.
fn sdk_version(sdk: &Path) -> Option<u32> {
    let settings = std::fs::read_to_string(sdk.join("SDKSettings.json")).ok()?;
    let after = &settings[settings.find("\"Version\"")? + "\"Version\"".len()..];
    let value = after
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .strip_prefix('"')?;
    parse_version(&value[..value.find('"')?])
}

/// `27.0` or `15.4.1` as `0xXXXXYYZZ`.
fn parse_version(text: &str) -> Option<u32> {
    let mut parts = text.split('.').map(|part| part.parse::<u32>().ok());
    let major = parts.next()??;
    let minor = parts.next().unwrap_or(Some(0))?;
    let patch = parts.next().unwrap_or(Some(0))?;
    (parts.next().is_none() && major <= 0xffff && minor <= 0xff && patch <= 0xff)
        .then_some(major << 16 | minor << 8 | patch)
}

/// The SDK that `xcrun` selected for the running package request.
type SelectedSdk = std::sync::Arc<std::sync::OnceLock<Option<PathBuf>>>;
static SELECTED_SDK: std::sync::Mutex<Option<SelectedSdk>> = std::sync::Mutex::new(None);

/// Keeps one SDK selection until it is dropped.
///
/// Every link in the scope uses the same SDK. Records of those links name the
/// SDK's path, so a selection that changes meanwhile makes them stale in the
/// next scope.
pub struct SdkScope(SelectedSdk);

impl SdkScope {
    /// Starts a scope, which replaces the selection of an earlier one.
    #[must_use]
    pub fn enter() -> Self {
        let selected = SelectedSdk::default();
        *selected_sdk() = Some(selected.clone());
        Self(selected)
    }
}

impl Drop for SdkScope {
    fn drop(&mut self) {
        let mut current = selected_sdk();
        if current
            .as_ref()
            .is_some_and(|current| std::sync::Arc::ptr_eq(current, &self.0))
        {
            *current = None;
        }
    }
}

fn selected_sdk() -> std::sync::MutexGuard<'static, Option<SelectedSdk>> {
    SELECTED_SDK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Gives the current [`SdkScope`] the SDK that `xcrun` would report, unless it
/// has asked already.
pub fn select_macos_sdk(sdk: &Path) {
    if let Some(selected) = &*selected_sdk() {
        let _ = selected.set(Some(sdk.to_owned()));
    }
}

/// The macOS SDK: `$SDKROOT`, or what `xcrun` reports.
///
/// An [`SdkScope`] asks `xcrun` once.
pub fn macos_sdk() -> Result<PathBuf, Error> {
    if let Some(root) = std::env::var_os("SDKROOT").filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(root));
    }
    let selected = selected_sdk().clone();
    if let Some(selected) = selected
        && let Some(sdk) = selected.get_or_init(|| query_macos_sdk().ok())
    {
        return Ok(sdk.clone());
    }
    query_macos_sdk()
}

fn query_macos_sdk() -> Result<PathBuf, Error> {
    let output = std::process::Command::new("xcrun")
        .args(["--sdk", "macosx", "--show-sdk-path"])
        .output()
        .map_err(|error| Error::io(Stage::Sdk, "cannot find the macOS SDK (set SDKROOT)", error))?;
    if !output.status.success() {
        return Err(Error::message(
            Stage::Sdk,
            "cannot find the macOS SDK; set SDKROOT",
        ));
    }
    Ok(PathBuf::from(
        String::from_utf8_lossy(&output.stdout).trim(),
    ))
}

#[cfg(test)]
mod tests {
    use super::parse_version;

    #[test]
    fn an_sdk_scope_replaces_and_ends_the_selection() {
        let selected = || super::selected_sdk().clone();
        let first = super::SdkScope::enter();
        first.0.set(Some("/first.sdk".into())).unwrap();
        if std::env::var_os("SDKROOT").is_none_or(|root| root.is_empty()) {
            assert_eq!(
                super::macos_sdk().unwrap(),
                std::path::Path::new("/first.sdk")
            );
        }
        let second = super::SdkScope::enter();
        assert!(selected().is_some_and(|current| current.get().is_none()));
        // An ended scope leaves the one that replaced it alone.
        drop(first);
        assert!(selected().is_some());
        drop(second);
        assert!(selected().is_none());
    }

    #[test]
    fn sdk_versions_encode_as_nibbles() {
        assert_eq!(parse_version("27.0"), Some(0x001b_0000));
        assert_eq!(parse_version("15.4.1"), Some(0x000f_0401));
        assert_eq!(parse_version("14"), Some(0x000e_0000));
        assert_eq!(parse_version("14.x"), None);
        assert_eq!(parse_version("1.2.3.4"), None);
        assert_eq!(parse_version("1.256"), None);
        assert_eq!(parse_version(""), None);
    }
}
