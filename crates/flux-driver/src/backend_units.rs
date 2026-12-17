//! Compiles one binary as several cached units under the native graph's worker budget.

use std::num::NonZeroUsize;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};

use serde::{Deserialize, Serialize};

use flux_metadata::flib;
use flux_metadata::flib::ArchiveIndex;

mod store;

const VARIABLE: &str = "FLUX_BACKEND_UNITS";
const VALUES_VARIABLE: &str = "FLUX_BACKEND_UNIT_VALUES";
const SUMMARIES_VARIABLE: &str = "FLUX_LOWERING_SUMMARIES";

/// What a build does with the lowering summaries of a whole program.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SummaryMode {
    /// Lower every instance and keep no summaries.
    Off,
    /// Lower the instances that changed and the definitions of the units
    /// that compile.
    On,
    /// As [`SummaryMode::On`], then lower every other definition too and
    /// check it against its summary.
    Verify,
}

impl SummaryMode {
    pub(crate) fn requested() -> Result<Self, String> {
        match std::env::var(SUMMARIES_VARIABLE).as_deref() {
            Err(std::env::VarError::NotPresent) | Ok("1") => Ok(Self::On),
            Ok("0") => Ok(Self::Off),
            Ok("verify") => Ok(Self::Verify),
            _ => Err(format!("{SUMMARIES_VARIABLE} must be `0`, `1` or `verify`")),
        }
    }
}

/// Lowers the definitions of a program that have only a summary and that
/// the lists name: those that the units about to compile hold, and those
/// they declare.
pub(crate) type LowerSummarized<'a> = dyn Fn(&mut flux_codegen::LoweredCrate, Option<(&[usize], &[usize])>) -> Result<bool, String>
    + 'a;

/// How a whole program that keeps lowering summaries completes its module
/// and stores this build's summaries.
pub(crate) struct Summarized<'a> {
    /// Lowers the definitions that have only a summary and that the lists
    /// name, as [`flux_codegen::lower_summarized`] does. Returns whether
    /// each one matched its summary.
    pub(crate) lower: &'a LowerSummarized<'a>,
    /// Lowers the program again, keeping and using no summaries.
    pub(crate) relower: &'a dyn Fn() -> Result<flux_codegen::LoweredCrate, String>,
    /// Where the next build reads this build's summaries.
    pub(crate) store: &'a Path,
}

/// The file that keeps the lowering summaries of the program at `output`.
pub(crate) fn summaries_file(output: &Path) -> PathBuf {
    output.with_extension("lowering-summaries")
}

/// The fewest instances a whole program compiled as `units` needs for its
/// build to keep lowering summaries: as many as make it compile in units.
pub(crate) fn summarized_instances(units: NonZeroUsize) -> Result<usize, String> {
    Ok(match (units.get(), requested()?) {
        (1, _) => usize::MAX,
        (_, Some(_)) => 0,
        (_, None) => Program::Whole { lto: false }.min_functions(false),
    })
}

/// What an edit leaves to compile. More units than this are a new program.
const FEW_UNITS: usize = 8;

/// The lowering summaries that a program's last build stored, read on a
/// thread of their own while the program's front end runs.
pub(crate) struct StoredSummaries {
    file: PathBuf,
    reader: Mutex<Option<std::thread::JoinHandle<Option<flux_codegen::StoredSummaries>>>>,
}

impl StoredSummaries {
    pub(crate) fn read_ahead(output: &Path) -> Self {
        let file = summaries_file(output);
        let path = file.clone();
        let workers = crate::backend_workers::limit().get();
        // Without a thread, `take` reads the file.
        let reader = std::thread::Builder::new()
            .name("lowering summaries".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || crate::backend_workers::with_limit(workers, || read_summaries(&path)));
        Self {
            file,
            reader: Mutex::new(reader.ok()),
        }
    }

    pub(crate) fn take(&self) -> Option<flux_codegen::StoredSummaries> {
        let reader = (self.reader.lock().unwrap_or_else(|e| e.into_inner())).take();
        match reader {
            Some(reader) => reader.join().ok()?,
            None => read_summaries(&self.file),
        }
    }
}

fn read_summaries(file: &Path) -> Option<flux_codegen::StoredSummaries> {
    flux_codegen::StoredSummaries::decode(&std::fs::read(file).ok()?)
}

/// Threads that update the caches of programs this process built.
static CACHE_WRITERS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());

fn add_cache_writer(writer: std::thread::JoinHandle<()>) {
    let mut writers = CACHE_WRITERS.lock().unwrap_or_else(|e| e.into_inner());
    writers.push(writer);
}

/// Waits until the caches of every program built so far are up to date.
pub(crate) fn finish_caches() {
    let writers = std::mem::take(&mut *CACHE_WRITERS.lock().unwrap_or_else(|e| e.into_inner()));
    for writer in writers {
        // A build without stored summaries lowers every instance again, and
        // unused units only take space.
        let _ = writer.join();
    }
}

/// What [`compile_program`] compiles, which decides when it splits and what
/// each unit copies.
#[derive(Clone, Copy)]
pub(crate) enum Program {
    /// A whole program, dependencies included, lowered as one module.
    /// With the profile's `lto`, its units copy larger functions.
    Whole { lto: bool },
    /// An executable's own object, linked with its dependencies' objects.
    Executable,
    /// A library's object.
    Library,
    /// Dependency specializations, with reusable debug units across graph revisions.
    DependencySpecializations,
    /// Instances that only immutable packages determine. They are compiled
    /// once for a dependency graph, so nothing would reuse a unit of them.
    RegistryInstances,
}

/// Debug libraries can keep units while their published interface is unchanged.
pub(crate) fn reuse_library_units(options: flux_codegen::ObjectOptions) -> bool {
    matches!(
        options.optimization,
        flux_codegen::ObjectOptimization::Tier(flux_codegen::OptimizationTier::None)
            | flux_codegen::ObjectOptimization::CompactDebug
    ) && std::env::var_os("FLUX_EXPERIMENT_LIBRARY_UNITS").is_some()
}

impl Program {
    /// Smaller programs compile quickly as one module. An executable's own
    /// object is rebuilt after every edit, so splitting it pays off sooner,
    /// and so does splitting what the optimizer spends most of its time on.
    fn min_functions(self, full: bool) -> usize {
        match self {
            Program::Whole { .. } if !full => 4096,
            Program::Whole { .. } => 512,
            Program::Executable
            | Program::Library
            | Program::DependencySpecializations
            | Program::RegistryInstances => 1024,
        }
    }

    /// How many units it splits into once it is large enough. Like rustc's
    /// 16 codegen units, this trades some speed for build time: on 25 arm64
    /// benchmark kernels, units brought a clean build from 5.8 s to 3.3 s
    /// and an edit rebuild from 0.8 s to 0.4 s, and the kernels ran 4%
    /// slower with 7% more code. Each unit repeats the copies it needs, so
    /// more units cost more backend time: an executable of 8,300 functions
    /// compiled in 0.25 s as 16 units and in 0.5 s as 64. An edit of an
    /// optimized whole program waits for the one unit that holds `main`, so
    /// smaller units pay off there: with 128 rather than 64, programs of 900
    /// and 15,600 functions built in 56 rather than 94 ms and in 245 rather
    /// than 290 ms after an edit, and their clean builds took as long. A
    /// profile's `codegen-units` bounds the count, and `codegen-units = 1`
    /// compiles each crate as one module.
    pub(crate) fn units(
        self,
        profile: Option<NonZeroUsize>,
        full: bool,
    ) -> Result<NonZeroUsize, String> {
        let default = match self {
            Program::Whole { .. } if full => 128,
            Program::Whole { .. } => 64,
            Program::Executable
            | Program::Library
            | Program::DependencySpecializations
            | Program::RegistryInstances => 16,
        };
        let default = NonZeroUsize::new(default).expect("nonzero");
        Ok(requested()?.unwrap_or_else(|| profile.map_or(default, |units| units.min(default))))
    }

    /// The most IR values a unit holds before it splits further. An
    /// optimized whole program keeps each generic instance with its users,
    /// so that they can inline it, and a few modules then fill units many
    /// times the size of the others.
    ///
    /// Building `fluxc` with 64 units, one unit held 24,000 of its 288,000
    /// functions and took 3.7 s alone, the whole rebuild after an edit in
    /// its modules, and 8.4 s of the 8.8 s that a clean build's units took.
    ///
    /// A smaller limit rebuilds less after an edit and makes the executable
    /// larger: each unit copies the constants it reads and keeps its own
    /// symbols. Without a limit, a build of `fluxc` after an edit in
    /// `flux-cli` took 5.0 s and the executable was 67.3 MB. A limit of
    /// 300,000 made that 3.4 s and 70.7 MB, in 100 units instead of 65.
    /// This limit makes it 3.7 s and 68.8 MB, in 77 units.
    fn unit_values(self, full: bool) -> Result<Option<usize>, String> {
        Ok(match self {
            Program::Whole { .. } if full => Some(requested_values()?.unwrap_or(600_000)),
            _ => None,
        })
    }

    /// Copies let units inline what a single module would. Faster builds
    /// inline too little to repay their size.
    ///
    /// On 25 arm64 benchmark kernels, an executable whose units copied
    /// functions of up to 96 instructions, 8 calls deep, ran 4 to 5% slower
    /// than one module, and calls through trait objects 1.6x slower: the
    /// iterator layers around them were not copied. Copying generic and
    /// `#[inline]` functions at any size and depth ran within 1% of one module
    /// with 8% more code. In a whole program as large as `fluxc`, the same
    /// copies made it 13% faster but 64% larger and doubled backend time.
    /// There the speed comes from the size limit: 48, 64 and 96 instructions
    /// rather than 32 made `fluxc` 6.5, 9 and 11.5% faster and 11, 15 and 33%
    /// larger.
    ///
    /// Smaller whole programs repay more copies, and long chains of them
    /// most: 64 instructions and 8 calls deep, the same kernels ran 14%
    /// slower than 96 instructions and 64 calls deep, which made them 7%
    /// larger. Generic functions of any size added nothing to that. With 144
    /// instructions they ran another 1% faster and were 8% larger, but
    /// small packages took 9% longer to build and 15% longer after an edit.
    /// Only a profile with `lto` asks for that trade. Limits of 192, 256 and
    /// 384 made the kernels larger and no faster.
    ///
    /// The unit of `main` held 1,801 of the 6,948 functions of a program that
    /// uses `toml`. When such a unit gives its instances away, a build after
    /// an edit of `main` took 165 instead of 386 ms, and the kernels ran
    /// within 1%. In `fluxc`, the units that then depend on one module are
    /// more: an edit in `flux-cli` took 4.3 instead of 3.1 s.
    fn copies(self, full: bool, functions: usize) -> flux_codegen::InlineCopies {
        let (instructions, templates, depth, spread) = match self {
            Program::Whole { .. } if !full => (0, false, 8, true),
            _ if !full => (0, false, 64, true),
            Program::Whole { .. } if functions >= LARGE_PROGRAM_FUNCTIONS => (64, false, 8, false),
            Program::Whole { lto } => (if lto { 144 } else { 96 }, false, 64, true),
            Program::Executable
            | Program::Library
            | Program::DependencySpecializations
            | Program::RegistryInstances => (96, true, 64, false),
        };
        flux_codegen::InlineCopies {
            instructions,
            templates,
            depth,
            spread,
        }
    }
}

/// From this size on, a whole program's units copy less. `fluxc` has 288,000
/// functions, and the benchmark programs have 5,000 to 16,000.
const LARGE_PROGRAM_FUNCTIONS: usize = 100_000;

/// The units of a fast build, which are opt-in. The number participates in
/// executable freshness.
pub(crate) fn count(enabled: bool) -> Result<NonZeroUsize, String> {
    let requested = if enabled { requested()? } else { None };
    Ok(requested.unwrap_or(NonZeroUsize::MIN))
}

pub(crate) fn small_jit_executable_units(options: crate::BuildOptions) -> bool {
    options.jit
        && !options.optimized()
        && options.codegen_units.is_none()
        && std::env::var_os(VARIABLE).is_none()
        && std::env::var_os("FLUX_EXPERIMENT_SMALL_EXECUTABLE_UNITS").is_some()
}

pub(crate) fn executable_units(
    lowered: &flux_codegen::LoweredCrate,
    options: crate::BuildOptions,
) -> Result<NonZeroUsize, String> {
    if small_jit_executable_units(options) && (512..2048).contains(&lowered.module.functions.len())
    {
        // A small module has enough work for parallel emission, but the
        // default sixteen partitions spend more time assembling objects.
        return Ok(NonZeroUsize::new(4).expect("nonzero"));
    }
    let program = Program::Executable;
    let units = program.units(options.codegen_units, options.release())?;
    // Even a small executable can link a large set of dependency objects.
    // Keep its editable unit separate so the daemon can reuse the other
    // objects after pruning unreachable builtins from the executable.
    let split_root = lowered.has_native_roots()
        && crate::artifact_cache::native_root_enabled()
        && crate::session::daemon_serving();
    Ok(
        if split_root || splits(lowered, program, units, options.release())? {
            units
        } else {
            NonZeroUsize::MIN
        },
    )
}

fn requested_values() -> Result<Option<usize>, String> {
    std::env::var_os(VALUES_VARIABLE)
        .map(|value| {
            value
                .to_str()
                .and_then(|value| value.parse().ok())
                .filter(|&limit: &usize| limit > 0)
                .ok_or_else(|| format!("{VALUES_VARIABLE} must be a positive number"))
        })
        .transpose()
}

fn requested() -> Result<Option<NonZeroUsize>, String> {
    std::env::var_os(VARIABLE)
        .map(|value| {
            value
                .to_str()
                .and_then(|value| value.parse().ok())
                .filter(|&count: &NonZeroUsize| count.get() <= 256)
                .ok_or_else(|| format!("{VARIABLE} must be between 1 and 256"))
        })
        .transpose()
}

pub(crate) fn compile(
    module: flux_codegen::Module,
    count: NonZeroUsize,
    target: flux_codegen::Target,
    output: &Path,
    panic_strategy: flux_syntax::PanicStrategy,
) -> Result<Vec<Vec<u8>>, String> {
    let modules = flux_codegen::split_fast_module(module, count).map_err(|e| e.to_string())?;
    let units = modules.len();
    let jobs = flux_codegen::workers::limit().get().min(units).max(1);
    let cache = if std::env::var_os("FLUX_BACKEND_CACHE").as_deref()
        == Some(std::ffi::OsStr::new("1"))
        && std::env::var_os("FLUX_KEEL_PROFILE").is_none()
    {
        let directory = output.with_extension("backend-units");
        std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
        Some((directory, flux_metadata::flib::compiler_identity()?))
    } else {
        None
    };
    eprintln!("backend units: {units}, workers: {jobs}");
    let mut pending: Vec<_> = modules.into_iter().enumerate().collect();
    pending.reverse();
    let pending = Mutex::new(pending);
    let results = Mutex::new(Vec::with_capacity(units));
    std::thread::scope(|scope| -> Result<(), String> {
        let mut workers = Vec::new();
        for _ in 0..jobs {
            let pending = &pending;
            let results = &results;
            let cache = &cache;
            workers.push(
                std::thread::Builder::new()
                    .stack_size(8 * 1024 * 1024)
                    .spawn_scoped(scope, move || {
                        loop {
                            let next = pending.lock().expect("backend queue lock poisoned").pop();
                            let Some((index, mut module)) = next else {
                                break;
                            };
                            let entry = cache
                                .as_ref()
                                .filter(|_| {
                                    module.assembly.is_empty()
                                        && module.files.is_empty()
                                        && module.debug_types.is_empty()
                                        && module.debug_globals.is_empty()
                                        && module.debug_language.is_none()
                                })
                                .map(|(directory, compiler)| {
                                    Entry::new(
                                        directory,
                                        index,
                                        compiler,
                                        target,
                                        &module,
                                        panic_strategy,
                                    )
                                });
                            let cached = entry
                                .as_ref()
                                .and_then(|entry| entry.read(None))
                                .map(|(bytes, _)| bytes);
                            let hit = cached.is_some();
                            let result = if let Some(bytes) = cached {
                                Ok(bytes)
                            } else {
                                flux_codegen::compile_object_with_options(
                                    &mut module,
                                    target,
                                    flux_codegen::ObjectOptions {
                                        optimization: flux_codegen::ObjectOptimization::FastBuild,
                                        panic_strategy,
                                    },
                                )
                            };
                            if !hit && let (Some(entry), Ok(bytes)) = (&entry, &result) {
                                let _ = entry.record(bytes);
                            }
                            results
                                .lock()
                                .expect("backend results lock poisoned")
                                .push((index, result, hit));
                        }
                    })
                    .map_err(|e| format!("cannot start backend worker: {e}"))?,
            );
        }
        for worker in workers {
            worker.join().expect("backend worker panicked");
        }
        Ok(())
    })?;
    let mut results = results.into_inner().expect("backend results lock poisoned");
    results.sort_unstable_by_key(|(index, _, _)| *index);
    if cache.is_some() {
        let hits = results.iter().filter(|(_, _, hit)| *hit).count();
        eprintln!("backend units reused: {hits}/{units}");
    }
    results
        .into_iter()
        .map(|(_, result, _)| result.map_err(|e| e.to_string()))
        .collect()
}

/// A [`compile_program`] salt for an object identified by `hash`.
pub(crate) fn salt(hash: &[u8; 32]) -> String {
    hash[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Whether [`compile_program`] splits `lowered` rather than compiling one module.
pub(crate) fn splits(
    lowered: &flux_codegen::LoweredCrate,
    program: Program,
    count: NonZeroUsize,
    full: bool,
) -> Result<bool, String> {
    Ok(count.get() > 1
        && (lowered.module.functions.len() >= program.min_functions(full)
            || requested()?.is_some()))
}

/// Compiles a program as `count` units once it is large enough, and reuses
/// the objects of units that did not change since the last build of `output`.
/// `salt` must differ between the objects linked into one program; see
/// [`flux_codegen::Partition::new`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_program(
    lowered: &mut flux_codegen::LoweredCrate,
    count: NonZeroUsize,
    kind: Program,
    salt: &str,
    target: flux_codegen::Target,
    output: &Path,
    options: flux_codegen::ObjectOptions,
    timings: bool,
    summarized: Option<Summarized<'_>>,
) -> Result<Vec<Vec<u8>>, String> {
    compile_program_files(
        lowered, count, kind, salt, target, output, options, timings, summarized,
    )
    .map(|(objects, _, _)| objects)
}

/// A cached object file and the blake3 hash of its contents.
pub(crate) type ObjectFile = (PathBuf, [u8; 32]);

/// Objects, their cache files, and whether the final unit isolates the entry.
pub(crate) type ObjectsWithFiles = (Vec<Vec<u8>>, Option<Vec<ObjectFile>>, bool);

/// Like [`compile_program`], and also names the cache file of each object
/// when every unit is cached on disk.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_program_files(
    lowered: &mut flux_codegen::LoweredCrate,
    count: NonZeroUsize,
    kind: Program,
    salt: &str,
    target: flux_codegen::Target,
    output: &Path,
    options: flux_codegen::ObjectOptions,
    timings: bool,
    summarized: Option<Summarized<'_>>,
) -> Result<ObjectsWithFiles, String> {
    let full = matches!(
        options.optimization,
        flux_codegen::ObjectOptimization::Tier(flux_codegen::OptimizationTier::Full)
    );
    let start = std::time::Instant::now();
    let functions = lowered.module.functions.len();
    let copies = kind.copies(full, functions);
    let split = match kind {
        // `executable_units` has already applied the executable policy.
        Program::Executable => count.get() > 1,
        Program::Whole { .. }
        | Program::Library
        | Program::DependencySpecializations
        | Program::RegistryInstances => splits(lowered, kind, count, full)?,
    };
    let cached = match kind {
        Program::Library => reuse_library_units(options),
        Program::DependencySpecializations => !full,
        Program::RegistryInstances => false,
        Program::Executable | Program::Whole { .. } => true,
    };
    let edit = lowered.take_partition_edit();
    let isolate = match kind {
        Program::Library => std::env::var_os("FLUX_EXPERIMENT_ISOLATE_EDITED_FUNCTION").is_some(),
        Program::Executable => std::env::var_os("FLUX_EXPERIMENT_ISOLATE_NATIVE_EDIT").is_some(),
        Program::Whole { .. } | Program::DependencySpecializations | Program::RegistryInstances => {
            false
        }
    };
    let unit_values = kind.unit_values(full)?;
    let plan = || {
        let reused = edit.and_then(|edit| {
            // Every import of the edited unit becomes an export of the stable
            // library. Even one unrelated function can pull in dead code that
            // has no compiled specializations in a demand-linked executable.
            let isolate_at = isolate.then(|| {
                if matches!(kind, Program::Executable)
                    && lowered.has_native_roots()
                    && crate::artifact_cache::native_root_enabled()
                {
                    2
                } else {
                    128
                }
            });
            flux_codegen::Partition::after_edit(
                &lowered.module,
                &lowered.call_hints,
                count,
                copies,
                salt,
                edit,
                isolate_at,
            )
        });
        if let Some(program) = reused {
            if timings {
                eprintln!("reused the backend unit placement");
            }
            let keys = if cached { program.keys() } else { Vec::new() };
            return Some((program, keys));
        }
        let program = if isolate
            && matches!(kind, Program::Executable)
            && let Some(program) =
                flux_codegen::Partition::with_separate_edit(lowered, count, copies, salt)
        {
            if timings {
                eprintln!("isolated the checked function on the first native rebuild");
            }
            Some(program)
        } else if isolate
            && matches!(kind, Program::Executable)
            && functions >= kind.min_functions(full)
            && count.get() > 2
        {
            flux_codegen::Partition::with_separate_entry(lowered, count, copies, salt)
        } else if matches!(kind, Program::Whole { .. }) {
            flux_codegen::Partition::of_program(lowered, count, copies, salt, unit_values)
        } else {
            flux_codegen::Partition::new(&lowered.module, &lowered.call_hints, count, copies, salt)
        }?;
        let keys = if cached { program.keys() } else { Vec::new() };
        Some((program, keys))
    };
    let planned = split.then(|| {
        let workers = flux_codegen::workers::limit().get();
        if matches!(kind, Program::Library)
            && cached
            && functions >= kind.min_functions(full)
            && std::env::var_os("FLUX_EXPERIMENT_PARALLEL_UNIT_PLAN").is_some()
        {
            // Publishing metadata returns the library's helper slots. While
            // its dependents are idle, borrow them back for partition planning.
            // Give the scheduler time to process the publication before
            // asking for the first slot.
            let helpers: Vec<_> = (workers..count.get().min(6))
                .map_while(|worker| {
                    let wait = if worker == workers { 1 } else { 0 };
                    flux_codegen::workers::borrow(std::time::Duration::from_millis(wait))
                })
                .collect();
            if timings {
                eprintln!("partition planning borrowed {} workers", helpers.len());
            }
            flux_codegen::workers::with_limit(workers + helpers.len(), plan)
        } else if matches!(kind, Program::Whole { .. }) {
            // Smaller executables of the build may be done by now.
            flux_codegen::workers::with_idle_slots(std::time::Duration::ZERO, plan)
        } else {
            plan()
        }
    });
    let Some((program, keys)) = planned.flatten() else {
        // One module needs every definition, lowered as without summaries.
        if lowered.keeps_summaries() {
            let complete = match &summarized {
                Some(summarized) => (summarized.lower)(lowered, None)?,
                None => lowered.summarized() == 0,
            };
            if !complete {
                let relower = summarized.ok_or("a summarized program needs its lowering")?;
                *lowered = (relower.relower)()?;
            }
        }
        return flux_codegen::compile_lowered_object(lowered, target, options, None)
            .map(|object| (vec![object], None, false))
            .map_err(|e| e.to_string());
    };
    // Specializations already have a single published archive. Keep the
    // unit keys and digests beside it so a graph edit can reuse just the
    // unchanged members without storing a second copy of every object.
    let packed = matches!(kind, Program::DependencySpecializations);
    let directory = output.with_extension(if packed {
        "specializations.backend-units"
    } else {
        "backend-units"
    });
    let ranges = if packed && cached {
        crate::flib_build::specialization_object::unit_ranges(output, program.len())
    } else {
        None
    };
    // Other executables of the package can use the units of a whole program.
    let store = matches!(kind, Program::Whole { .. })
        .then(|| store::Store::open(output).map_err(|e| e.to_string()))
        .transpose()?;
    if cached && store.is_none() {
        std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    }
    let compiler = flux_metadata::flib::compiler_identity()?;
    let entries: Vec<Option<Entry>> = (0..program.len())
        .map(|unit| {
            let mut hash = blake3::Hasher::new();
            hash.update(b"flux-program-unit-v1");
            hash.update(&compiler);
            hash.update(target.triple().as_bytes());
            hash.update(format!("{options:?}").as_bytes());
            hash.update(keys.get(unit)?);
            let mut entry = Entry::at(&directory, unit, *hash.finalize().as_bytes());
            if packed {
                entry.object = UnitObject::Member {
                    archive: output.to_owned(),
                    range: ranges.as_ref().map(|ranges| ranges[unit].clone()),
                };
            } else if store.is_some() {
                entry.object = UnitObject::Stored;
            }
            Some(entry)
        })
        .collect();
    let planned = start.elapsed();
    let workers = flux_codegen::workers::limit().get();
    let read_entry = |entry: &Option<Entry>| entry.as_ref()?.read(store.as_ref());
    let read: Vec<Option<(Vec<u8>, [u8; 32])>> = if !cached || workers <= 1 || entries.len() <= 1 {
        entries.iter().map(read_entry).collect()
    } else {
        let reader_count = workers.min(entries.len());
        std::thread::scope(|scope| {
            let mut chunks = entries.chunks(entries.len().div_ceil(reader_count).max(1));
            let first = chunks.next().unwrap_or(&[]);
            let readers: Vec<_> = chunks
                .map(|chunk| scope.spawn(move || chunk.iter().map(read_entry).collect::<Vec<_>>()))
                .collect();
            let mut out: Vec<_> = first.iter().map(read_entry).collect();
            for reader in readers {
                out.extend(reader.join().expect("backend cache reader panicked"));
            }
            out
        })
    };
    let read_elapsed = start.elapsed().saturating_sub(planned);
    let (mut objects, mut files): (Vec<_>, Vec<_>) = read
        .into_iter()
        .map(|read| read.map_or((None, None), |(bytes, hash)| (Some(bytes), Some(hash))))
        .unzip();
    let mut missing: Vec<(usize, usize)> = (0..objects.len())
        .filter(|&unit| objects[unit].is_none())
        .map(|unit| (program.weight(unit), unit))
        .collect();
    // The largest unit decides when the build ends, so it starts first and
    // gets threads in proportion to its size.
    missing.sort_unstable_by_key(|&(weight, _)| std::cmp::Reverse(weight));
    enum Units<'a> {
        Borrowed(flux_codegen::Partition<'a>),
        Owned(flux_codegen::OwnedPartition),
    }
    // A rebuild after an edit compiles a few units; name them and their sizes.
    let counts: Vec<(usize, usize)> = if timings && missing.len() <= FEW_UNITS {
        (0..program.len())
            .map(|unit| program.function_counts(unit))
            .collect()
    } else {
        Vec::new()
    };
    let isolated = program.isolates_entry_of(lowered);
    let record = lowered.summarize(&program);
    // The units this program promised to compile, and those that another
    // program compiles.
    let mut claims: Vec<Mutex<Option<store::Pending>>> =
        (0..objects.len()).map(|_| Mutex::new(None)).collect();
    let mut awaited = Vec::new();
    let move_definitions = match kind {
        Program::DependencySpecializations | Program::RegistryInstances => true,
        Program::Library => !lowered.can_retain_library_code(),
        Program::Executable => std::env::var_os("FLUX_EXPERIMENT_MOVE_EXECUTABLE_UNITS").is_some(),
        // Nothing reads a whole program's module after its units compile.
        Program::Whole { .. } => true,
    };
    let units = if move_definitions
        && (matches!(kind, Program::Whole { .. })
            || matches!(
                options.optimization,
                flux_codegen::ObjectOptimization::Tier(flux_codegen::OptimizationTier::None)
                    | flux_codegen::ObjectOptimization::CompactDebug
            )) {
        let begin = std::time::Instant::now();
        let plan = program.into_plan();
        if lowered.summarized() > 0 {
            let summarized = summarized
                .as_ref()
                .ok_or("a summarized program needs its lowering")?;
            let mode = SummaryMode::requested()?;
            let symbols = lowered.module.functions.len() + lowered.module.data.len();
            let (held, declared) = match mode {
                SummaryMode::Verify => ((0..symbols).collect(), Vec::new()),
                _ => plan.definitions_read_by(missing.iter().map(|&(_, unit)| unit)),
            };
            let absent = lowered.summarized();
            if !(summarized.lower)(lowered, Some((&held, &declared)))? {
                if timings || mode == SummaryMode::Verify {
                    eprintln!("lowering summaries are out of date; lowering every instance");
                }
                // The plan and the keys describe the summaries, not the
                // program. Plan again from a module that has every body.
                let _ = std::fs::remove_file(summarized.store);
                *lowered = (summarized.relower)()?;
                return compile_program_files(
                    lowered, count, kind, salt, target, output, options, timings, None,
                );
            }
            if timings {
                eprintln!(
                    "lowered {} of {absent} summarized definitions: {:.2?}",
                    absent - lowered.summarized(),
                    begin.elapsed()
                );
            }
        }
        if let (Some(record), Some(summarized)) = (record, &summarized) {
            let file = summarized.store.to_owned();
            let store = Box::new(move |bytes: Vec<u8>| {
                // The file is disposable: without it, or with one for other
                // inputs, the next build lowers every instance.
                let _ = flib::write_cache(&file, &bytes);
            });
            if let Some(writer) = record.keep(store) {
                add_cache_writer(writer);
            }
        }
        // Executables that compile at the same time divide the units they
        // share. Nothing after this point makes a new plan, so a program
        // breaks its promises only when its build fails.
        if let Some(store) = &store {
            missing.retain(|&(_, unit)| {
                let Some(entry) = &entries[unit] else {
                    return true;
                };
                match store.claim(entry.key) {
                    store::Claim::Compile(pending) => {
                        claims[unit] = Mutex::new(Some(pending));
                        true
                    }
                    store::Claim::Wait(waiting) => {
                        awaited.push((unit, waiting));
                        false
                    }
                }
            });
        }
        let module = lowered.take_module_for_units();
        let units = plan.move_modules(module, missing.iter().map(|&(_, unit)| unit));
        if timings {
            eprintln!("backend unit ownership transfer: {:.2?}", begin.elapsed());
        }
        Units::Owned(units)
    } else {
        Units::Borrowed(program)
    };
    let total: usize = missing.iter().map(|&(weight, _)| weight).sum();
    // An edit leaves a few units. They are done soon, so a program that
    // compiles beside others takes the slots that those leave idle.
    let idle: Vec<_> = if matches!(kind, Program::Whole { .. }) && missing.len() <= FEW_UNITS {
        (workers..missing.len() * flux_codegen::workers::MOST_THREADS)
            .map_while(|_| flux_codegen::workers::borrow(std::time::Duration::ZERO))
            .collect()
    } else {
        Vec::new()
    };
    let capacity = workers + idle.len();
    let jobs = capacity.min(missing.len()).max(1);
    let threads = Threads::new(capacity);
    let share = |weight: usize| {
        let share = (weight * capacity).div_ceil(total.max(1)).max(1);
        if jobs < missing.len() {
            share..=share
        } else {
            // All units start at once: the largest leaves a thread for each
            // of the others, and those take what is left.
            1..=share.min(capacity + 1 - jobs)
        }
    };
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(missing.len()));
    let compile = |unit: usize| {
        let begin = timings.then(std::time::Instant::now);
        let mut module = match &units {
            Units::Borrowed(program) => program.module(unit),
            Units::Owned(program) => program.take_module(unit),
        };
        let result = flux_codegen::compile_unit(&mut module, &lowered.call_hints, target, options);
        if let (Some(begin), Some(&(owned, copied))) = (begin, counts.get(unit)) {
            eprintln!(
                "backend unit {unit}: {owned} functions, {copied} copied, {:.2?}",
                begin.elapsed()
            );
        }
        let claim = claims[unit].lock().expect("claim lock poisoned").take();
        let file = match (&result, &entries[unit], claim) {
            (Ok(object), _, Some(claim)) => {
                claim.finish(object);
                None
            }
            (Ok(object), Some(entry), None) => entry.record(object),
            _ => None,
        };
        results
            .lock()
            .expect("backend results lock poisoned")
            .push((unit, result, file));
    };
    let claim = || missing.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    // A library whose dependents are still compiling keeps one slot, but the
    // crate graph may leave others idle. Helpers borrow those one unit at a
    // time and return them as soon as the graph needs them.
    let helpers = missing
        .len()
        .saturating_sub(jobs)
        .min(flux_codegen::workers::pool_capacity().saturating_sub(1));
    std::thread::scope(|scope| -> Result<(), String> {
        for _ in 0..jobs {
            let work = || {
                while let Some(&(weight, unit)) = claim() {
                    threads.run(share(weight), || compile(unit));
                }
            };
            std::thread::Builder::new()
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, work)
                .map_err(|e| format!("cannot start backend worker: {e}"))?;
        }
        for _ in 0..helpers {
            let help = || {
                while next.load(std::sync::atomic::Ordering::Relaxed) < missing.len() {
                    let Some(_slot) =
                        flux_codegen::workers::borrow(std::time::Duration::from_millis(20))
                    else {
                        continue;
                    };
                    let Some(&(_, unit)) = claim() else { break };
                    flux_codegen::workers::with_limit(1, || compile(unit));
                }
            };
            std::thread::Builder::new()
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, help)
                .map_err(|e| format!("cannot start backend helper: {e}"))?;
        }
        Ok(())
    })?;
    drop(idle);
    for (unit, result, file) in results.into_inner().expect("backend results lock poisoned") {
        objects[unit] = Some(result.map_err(|e| e.to_string())?);
        files[unit] = file;
    }
    // Every unit this program promised is done, so programs that wait for
    // each other's units cannot wait for ever. Others compile meanwhile.
    if !awaited.is_empty() {
        let begin = std::time::Instant::now();
        let waited = awaited.len();
        flux_codegen::workers::lend(workers, || {
            for (unit, waiting) in awaited {
                let object = waiting.object().ok_or(
                    "another executable of this build could not compile a unit that both use",
                )?;
                objects[unit] = Some(object);
            }
            Ok::<_, String>(())
        })?;
        if timings {
            eprintln!(
                "waited {:.2?} for {waited} units of other executables",
                begin.elapsed()
            );
        }
    }
    if let Some(store) = &store {
        let keys: Vec<_> = entries.iter().flatten().map(|entry| entry.key).collect();
        store.keep(&keys);
    }
    // Units with the same content, such as none, have one key.
    let key = |unit: usize| Some(entries[unit].as_ref()?.key);
    let compiled: std::collections::HashSet<_> =
        missing.iter().map(|&(_, unit)| key(unit)).collect();
    let reused = (0..objects.len())
        .filter(|&unit| !compiled.contains(&key(unit)))
        .count();
    if timings || reused != 0 {
        eprintln!(
            "backend units reused: {reused}/{}, {functions} functions, planned in {planned:.2?}, total {:.2?}",
            objects.len(),
            start.elapsed()
        );
    }
    if timings {
        eprintln!("backend unit cache reads: {read_elapsed:.2?}");
    }
    let files = entries
        .iter()
        .zip(files)
        .map(|(entry, hash)| match &entry.as_ref()?.object {
            UnitObject::File(path) => Some((path.clone(), hash?)),
            UnitObject::Member { .. } | UnitObject::Stored => None,
        })
        .collect();
    match units {
        Units::Borrowed(program) => lowered.retain_partition(program.into_plan()),
        // The functions that units copied take a while to free.
        Units::Owned(program) => flux_codegen::release(program),
    }
    Ok((objects.into_iter().flatten().collect(), files, isolated))
}

/// The threads of one build, divided among the units compiling at the moment.
struct Threads {
    count: usize,
    idle: Mutex<usize>,
    released: Condvar,
}

impl Threads {
    fn new(count: usize) -> Self {
        Self {
            count,
            idle: Mutex::new(count),
            released: Condvar::new(),
        }
    }

    /// Waits until as many threads as the start of `share` are idle, and runs
    /// `work` with at most as many as its end.
    fn run<T>(&self, share: RangeInclusive<usize>, work: impl FnOnce() -> T) -> T {
        struct Release<'a>(&'a Threads, usize);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                *self.0.idle.lock().expect("thread count lock poisoned") += self.1;
                self.0.released.notify_all();
            }
        }
        let least = (*share.start()).min(self.count);
        let idle = self.idle.lock().expect("thread count lock poisoned");
        let mut idle = self
            .released
            .wait_while(idle, |idle| *idle < least)
            .expect("thread count lock poisoned");
        let share = (*share.end()).min(*idle);
        *idle -= share;
        drop(idle);
        let _release = Release(self, share);
        flux_codegen::workers::with_limit(share, work)
    }
}

#[derive(Serialize, Deserialize)]
struct Record {
    key: [u8; 32],
    object: [u8; 32],
}

enum UnitObject {
    File(PathBuf),
    Member {
        archive: PathBuf,
        range: Option<std::ops::Range<usize>>,
    },
    /// In the store of the output directory, under the unit's key.
    Stored,
}

struct Entry {
    metadata: PathBuf,
    object: UnitObject,
    key: [u8; 32],
}

impl Entry {
    fn new(
        directory: &Path,
        index: usize,
        compiler: &[u8; 32],
        target: flux_codegen::Target,
        module: &flux_codegen::Module,
        panic_strategy: flux_syntax::PanicStrategy,
    ) -> Self {
        struct HashText(blake3::Hasher);
        impl std::fmt::Write for HashText {
            fn write_str(&mut self, text: &str) -> std::fmt::Result {
                self.0.update(text.as_bytes());
                Ok(())
            }
        }
        use std::fmt::Write;
        let mut hash = HashText(blake3::Hasher::new());
        hash.0.update(b"flux-fast-unit-v1");
        hash.0.update(compiler);
        hash.0.update(target.triple().as_bytes());
        hash.0.update(panic_strategy.as_str().as_bytes());
        write!(&mut hash, "{module}").expect("hash text writes cannot fail");
        // Target admission checks inspect unused indirect signatures too.
        // Module's text format prints only signatures referenced by the body.
        for function in &module.functions {
            write!(
                &mut hash,
                "function-signatures {}:{}",
                function.name.len(),
                function.name
            )
            .expect("hash text writes cannot fail");
            for (_, signature) in function.signatures() {
                writeln!(&mut hash, "{signature:?}").expect("hash text writes cannot fail");
            }
        }
        Self::at(directory, index, *hash.0.finalize().as_bytes())
    }

    fn at(directory: &Path, index: usize, key: [u8; 32]) -> Self {
        Self {
            metadata: directory.join(format!("unit-{index}.json")),
            object: UnitObject::File(directory.join(format!("unit-{index}.o"))),
            key,
        }
    }

    /// The cached object and its hash, when its key matches.
    fn read(&self, store: Option<&store::Store>) -> Option<(Vec<u8>, [u8; 32])> {
        if let UnitObject::Stored = &self.object {
            return Some((store?.read(&self.key)?, self.key));
        }
        let record: Record = serde_json::from_slice(&std::fs::read(&self.metadata).ok()?).ok()?;
        if record.key != self.key {
            return None;
        }
        let bytes = match &self.object {
            UnitObject::File(path) => std::fs::read(path).ok()?,
            UnitObject::Member { archive, range } => {
                let range = range.as_ref()?;
                let mut file = std::fs::File::open(archive).ok()?;
                ArchiveIndex::read_member(&mut file, range).ok()?
            }
            UnitObject::Stored => return None,
        };
        (blake3::hash(&bytes).as_bytes() == &record.object).then_some((bytes, record.object))
    }

    /// Caches `bytes` and returns their hash, or `None` when writing failed.
    fn record(&self, bytes: &[u8]) -> Option<[u8; 32]> {
        let record = Record {
            key: self.key,
            object: *blake3::hash(bytes).as_bytes(),
        };
        // Both files are disposable. Readers verify the object digest and
        // rebuild the unit if either file is missing or out of date.
        let result = match &self.object {
            UnitObject::File(path) => flib::write_cache(path, bytes),
            UnitObject::Member { .. } => Ok(()),
            UnitObject::Stored => return None,
        }
        .and_then(|()| {
            let metadata =
                serde_json::to_vec(&record).expect("unit record contains only byte arrays");
            flib::write_cache(&self.metadata, &metadata)
        });
        match result {
            Ok(()) => Some(record.object),
            Err(error) => {
                eprintln!("warning: cannot cache backend unit: {error}");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specialization_units_reuse_only_matching_archive_members() {
        use crate::flib_build::specialization_object::HEADER_LEN;
        let scratch = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-unit-archive"));
        let archive = scratch.path().join("app.dependency-specializations");
        let objects = vec![b"odd".to_vec(), b"even".to_vec()];
        let mut packed = flib::pack_objects_after(&[0; HEADER_LEN], objects.clone()).unwrap();
        std::fs::write(&archive, &packed).unwrap();
        let ranges = |path: &Path| {
            let mut file = std::fs::File::open(path).unwrap();
            let length = file.metadata().unwrap().len() as usize;
            ArchiveIndex::unit_ranges(&mut file, HEADER_LEN..length, 2)
        };
        let units = ranges(&archive).unwrap();
        let unit = |index: usize, key| Entry {
            object: UnitObject::Member {
                archive: archive.clone(),
                range: Some(units[index].clone()),
            },
            ..Entry::at(scratch.path(), index, key)
        };
        for (index, object) in objects.iter().enumerate() {
            let entry = unit(index, [1; 32]);
            assert!(entry.read(None).is_none());
            entry.record(object).unwrap();
            assert!(!scratch.path().join(format!("unit-{index}.o")).exists());
            assert_eq!(entry.read(None).unwrap().0, *object);
            assert!(unit(index, [2; 32]).read(None).is_none());
        }

        // Pause publication between the record and archive writes. A reader
        // holding the old file must still see the old bytes after the rename.
        let mut old = std::fs::File::open(&archive).unwrap();
        let next = unit(0, [2; 32]);
        next.record(b"new").unwrap();
        assert!(next.read(None).is_none());
        packed[units[0].clone()].copy_from_slice(b"new");
        flib::write_cache(&archive, &packed).unwrap();
        assert_eq!(
            ArchiveIndex::read_member(&mut old, &units[0]).unwrap(),
            b"odd"
        );
        assert_eq!(next.read(None).unwrap().0, b"new");

        // The graph can change while individual units remain identical.
        packed[0] ^= 1;
        packed[units[0].start] ^= 1;
        std::fs::write(&archive, &packed).unwrap();
        assert!(next.read(None).is_none());
        assert_eq!(unit(1, [1; 32]).read(None).unwrap().0, objects[1]);

        std::fs::write(&archive, &packed[..packed.len() - 1]).unwrap();
        assert!(ranges(&archive).is_none());
        assert!(unit(1, [1; 32]).read(None).is_none());
        std::fs::remove_file(&archive).unwrap();
        assert!(unit(1, [1; 32]).read(None).is_none());
    }

    #[test]
    fn unprinted_signatures_participate_in_cache_identity() {
        let (_, _, hir) = flux_hir::lower_text("cache-key.rs", "fn main() {}");
        let typed = flux_mir::check_file(&hir);
        assert!(typed.diagnostics.is_empty());
        let mir = flux_mir::build_file(&hir, &typed);
        assert!(mir.diagnostics.is_empty());
        let mut module = flux_codegen::lower_module(&hir, &typed, &mir).unwrap();
        let target = flux_codegen::Target::X86_64LinuxGnu;
        let before = Entry::new(
            Path::new("cache"),
            0,
            &[0; 32],
            target,
            &module,
            flux_syntax::PanicStrategy::Abort,
        )
        .key;
        let printed = module.to_string();
        let mut signature = module.functions[0].sig.clone();
        signature.variadic = true;
        module.functions[0].import_signature(signature);
        assert_eq!(module.to_string(), printed);
        let after = Entry::new(
            Path::new("cache"),
            0,
            &[0; 32],
            target,
            &module,
            flux_syntax::PanicStrategy::Abort,
        )
        .key;
        assert_ne!(before, after);
    }
}
