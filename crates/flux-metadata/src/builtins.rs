//! Explicitly staged, compiler-owned built-in metadata for fresh CLI processes.

use flux_syntax::PanicStrategy;
use std::cell::Cell;
use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use flux_hir::flib::{Decode, Decoder, Encode, Encoder};

use crate::flib::digest;
use flux_hir::{ItemTree, SourceDb};
use flux_mir::FileMir;
use flux_ty::Signatures;
use flux_ty::flib::DecodedSignatureRows;

use crate::flib::executable::{CheckMethod, CheckedIdentity, ExecutableIdentity};
use crate::flib::{Archive, ArchiveIndex, write_atomic};

const MAGIC: &[u8; 8] = b"FLUXSUIT";
const VERSION: u32 = 25;
const NAME: &str = "flux-builtins.flib";
const UNWIND_NAME: &str = "flux-builtins-unwind.flib";
static ABORT: OnceLock<Option<PreparedSuite>> = OnceLock::new();
static UNWIND: OnceLock<Option<PreparedSuite>> = OnceLock::new();
static SELECTION: Mutex<()> = Mutex::new(());
std::thread_local! { static STRATEGY: Cell<PanicStrategy> = const { Cell::new(PanicStrategy::Abort) }; }
fn slot(strategy: PanicStrategy) -> &'static OnceLock<Option<PreparedSuite>> {
    match strategy {
        PanicStrategy::Abort => &ABORT,
        PanicStrategy::Unwind => &UNWIND,
    }
}
fn suite_name(strategy: PanicStrategy) -> &'static str {
    match strategy {
        PanicStrategy::Abort => NAME,
        PanicStrategy::Unwind => UNWIND_NAME,
    }
}
pub fn selected_strategy() -> PanicStrategy {
    STRATEGY.with(Cell::get)
}
pub struct StrategyGuard(PanicStrategy);
impl Drop for StrategyGuard {
    fn drop(&mut self) {
        STRATEGY.with(|current| current.set(self.0));
    }
}
/// Nested host builds select their own MIR/object variant and restore the caller.
/// In-process callers which never selected a suite continue to use sources.
pub fn strategy_scope(strategy: PanicStrategy) -> Result<StrategyGuard, String> {
    if ABORT.get().is_some() || UNWIND.get().is_some() {
        select_for_strategy(strategy)?;
    }
    let previous = STRATEGY.with(|current| current.replace(strategy));
    Ok(StrategyGuard(previous))
}

/// Establishes the built-in context for code that will use semantic tables.
pub fn compilation_scope(strategy: PanicStrategy) -> Result<StrategyGuard, String> {
    if ABORT.get().is_some() || UNWIND.get().is_some() {
        initialize_for_strategy(strategy)?;
    }
    strategy_scope(strategy)
}

/// One trusted, interleaved `core`, `alloc` and `std` prefix.
#[derive(Debug)]
pub struct BuiltinSuite {
    pub compiler: [u8; 32],
    pub db: SourceDb,
    /// The rows that each built-in crate owns, in crate order.
    pub indices: Arc<[flux_hir::flib::CrateIndices]>,
    pub items: Arc<ItemTree>,
    pub sigs: Signatures,
    pub mir: Arc<FileMir>,
    pub object: Option<Vec<u8>>,
    pub optimized: bool,
}

/// The suite explicitly selected by the CLI. In-process callers stay in source mode.
pub fn active() -> Option<&'static Arc<BuiltinSuite>> {
    selected().and_then(|suite| suite.decoded.get()?.as_ref().ok())
}

fn selected() -> Option<&'static PreparedSuite> {
    slot(selected_strategy()).get().and_then(Option::as_ref)
}

pub fn has_staged_libraries() -> bool {
    selected().is_some()
}

pub fn needs_activation() -> bool {
    selected().is_some_and(|suite| suite.decoded.get().is_none())
}

pub fn activate_selected() -> Result<(), String> {
    selected().map_or(Ok(()), PreparedSuite::activate)
}

/// Runs work against the checked interface before the suite's MIR is ready.
/// A cached activation leaves the work to the caller.
pub fn activate_selected_while(work: Overlap<'_>) -> Result<(), String> {
    selected().map_or(Ok(()), |suite| suite.activate_with(Some(work)))
}

pub fn object_hash(optimized: bool) -> Option<&'static [u8]> {
    selected()?.object_hash(optimized)
}

/// Whether code generation takes the suite's functions with the small ones
/// inlined. Functions of a native object must run there, since it keeps the
/// statics they name to itself.
pub fn inlines_functions(optimized: bool) -> bool {
    !optimized && object_hash(optimized).is_none()
}

/// The selected suite's native object for a program tier, read without
/// decoding the suite when it is not active yet.
pub fn link_object(optimized: bool) -> Option<std::borrow::Cow<'static, [u8]>> {
    if let Some(suite) = active() {
        return suite
            .use_object(optimized)
            .then_some(suite.object.as_deref())
            .flatten()
            .map(std::borrow::Cow::Borrowed);
    }
    selected()?.object_hash(optimized)?;
    let suite = selected()?;
    let mut archive = suite.archive.lock().unwrap_or_else(|e| e.into_inner());
    let archive = archive.as_mut()?;
    let bytes = archive.bytes().ok()?;
    Some(std::borrow::Cow::Owned(
        archive.index.object(&bytes)?.to_vec(),
    ))
}

pub fn payload_checksum() -> Option<[u8; 32]> {
    selected().map(|suite| suite.payload_checksum)
}

/// Native rebuilds can share the suite's immutable path numbering even when
/// a new dependency interface invalidates the rest of the graph.
pub fn native_ordinals() -> Option<&'static flux_codegen::DefinitionOrdinalPrefix> {
    if !crate::env::daemon_serving()
        || std::env::var_os("FLUX_EXPERIMENT_NATIVE_ORDINALS").is_none()
    {
        return None;
    }
    let suite = active()?;
    Some(
        selected()?
            .ordinals
            .get_or_init(|| flux_codegen::DefinitionOrdinalPrefix::new(Arc::clone(&suite.items))),
    )
}

/// Selects one source or suite path before any compilation starts.
pub fn initialize() -> Result<(), String> {
    initialize_for_strategy(selected_strategy())
}

pub fn initialize_for_strategy(strategy: PanicStrategy) -> Result<(), String> {
    select_for_strategy(strategy)?;
    if let Some(suite) = slot(strategy).get().and_then(Option::as_ref) {
        suite.activate()?;
    }
    Ok(())
}

/// Selects and validates the archive framing and identity before freshness checks.
pub fn select_for_strategy(strategy: PanicStrategy) -> Result<(), String> {
    let active = slot(strategy);
    if active.get().is_some() {
        return Ok(());
    }
    let _selection = SELECTION.lock().unwrap_or_else(|error| error.into_inner());
    if active.get().is_some() {
        return Ok(());
    }
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let path = executable.with_file_name(suite_name(strategy));
    let trace = std::env::var_os("FLUX_BUILTINS_TRACE").is_some();
    let selected = if ABORT.get().is_some_and(Option::is_none)
        || UNWIND.get().is_some_and(Option::is_none)
        || std::env::var_os("FLUX_BUILTINS_SOURCE").is_some()
    {
        if trace {
            eprintln!("flux builtins: source (forced)");
        }
        None
    } else {
        let start = Instant::now();
        match prepare(&path, &executable)? {
            Some(suite) => {
                if suite.options.strategy != strategy {
                    return Err(invalid(&path, "built-in panic strategy mismatch"));
                }
                crate::flib::checked_compiler_identity(suite.compiler.hash)?;
                if !suite.cached {
                    suite.activate()?;
                }
                flux_hir::Core::forbid_source_loading();
                if trace {
                    eprintln!(
                        "flux builtins: suite {} identity={:?} select={:.3}ms",
                        path.display(),
                        suite.compiler.method,
                        start.elapsed().as_secs_f64() * 1000.0
                    );
                }
                Some(suite)
            }
            None => {
                if trace {
                    eprintln!("flux builtins: source (suite missing or compiler changed)");
                } else if path.exists() && std::io::stderr().is_terminal() {
                    // Only interactive runs get the note: piped stderr, which
                    // tests compare, is unchanged in the slower source mode.
                    eprintln!(
                        "note: {} was staged by a different compiler; using library \
                         sources instead. Run `fluxc build-builtins` to restage it.",
                        path.display()
                    );
                }
                None
            }
        }
    };
    if selected.is_none() {
        // Source HIR caches cannot be mixed with source-forbidden staged caches
        // later in this process. Keep nested host builds in source mode too.
        if ABORT.get().and_then(Option::as_ref).is_some()
            || UNWIND.get().and_then(Option::as_ref).is_some()
        {
            return Err(format!(
                "{}: missing strategy-compatible builtins; stage this variant before mixing host and target builds",
                path.display()
            ));
        }
    }
    active
        .set(selected)
        .map_err(|_| "built-in mode was selected twice".to_owned())
}

/// Takes this process's compiler identity from the stamp of a staged suite,
/// without selecting the suite. Returns whether the identity is known, so
/// that a caller can leave out work for which Flux would hash the compiler.
pub fn identify_compiler() -> bool {
    if crate::flib::compiler_is_identified() {
        return true;
    }
    let Ok(executable) = std::env::current_exe() else {
        return false;
    };
    let Ok(metadata) = std::fs::metadata(&executable) else {
        return false;
    };
    [PanicStrategy::Unwind, PanicStrategy::Abort]
        .iter()
        .filter_map(|&strategy| read_stamp(&executable.with_file_name(suite_name(strategy))))
        .filter_map(|stamp| stamp.executable)
        .find(|seen| seen.matches_metadata(&metadata))
        .is_some_and(|seen| crate::flib::checked_compiler_identity(seen.hash()).is_ok())
}

fn invalid(path: &Path, message: impl std::fmt::Display) -> String {
    format!(
        "{}: {message}; run `flux build-builtins` again",
        path.display()
    )
}

fn measured<T>(phase: &str, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let start = std::env::var_os("FLUX_BUILTINS_TRACE")
        .is_some()
        .then(Instant::now);
    let result = f();
    if let Some(start) = start {
        eprintln!(
            "flux builtins: phase={phase} elapsed={:.3}ms",
            start.elapsed().as_secs_f64() * 1000.0
        );
    }
    result
}

struct PreparedSuite {
    path: PathBuf,
    compiler: CheckedIdentity,
    options: SuiteOptions,
    payload_checksum: [u8; 32],
    cached: bool,
    archive: Mutex<Option<SuiteArchive>>,
    decoded: OnceLock<Result<Arc<BuiltinSuite>, String>>,
    ordinals: OnceLock<flux_codegen::DefinitionOrdinalPrefix>,
}

struct SuiteArchive {
    contents: SuiteContents,
    index: ArchiveIndex,
    stamp: Option<SuiteStamp>,
}

enum SuiteContents {
    Read(Arc<Vec<u8>>),
    /// The suite matched its stamp, and nothing has needed its tables yet.
    Unread {
        file: std::fs::File,
        identity: ExecutableIdentity,
    },
}

impl SuiteArchive {
    /// The archive's bytes. A deferred read must still see the stamped file.
    fn bytes(&mut self) -> Result<Arc<Vec<u8>>, String> {
        let bytes = match &mut self.contents {
            SuiteContents::Read(bytes) => return Ok(Arc::clone(bytes)),
            SuiteContents::Unread { file, identity } => {
                let length = file.metadata().map_err(|e| e.to_string())?.len();
                let length = usize::try_from(length).map_err(|e| e.to_string())?;
                let bytes = ArchiveIndex::read_member(file, &(0..length))
                    .map_err(|error| error.to_string())?;
                let metadata = file.metadata().map_err(|e| e.to_string())?;
                if !identity.matches_metadata(&metadata) {
                    return Err("built-in suite changed while the compiler was running".into());
                }
                Arc::new(bytes)
            }
        };
        self.contents = SuiteContents::Read(Arc::clone(&bytes));
        Ok(bytes)
    }
}

impl PreparedSuite {
    fn object_hash(&self, optimized: bool) -> Option<&[u8]> {
        (self.options.optimized == optimized
            && std::env::var_os("FLUX_BUILTINS_MIR_ONLY").is_none())
        .then_some(self.options.object_hash.as_deref())
        .flatten()
    }

    fn decode(
        &self,
        checks: BodyChecks,
        work: Option<Overlap<'_>>,
    ) -> Result<BuiltinSuite, String> {
        let mut archive = self
            .archive
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .ok_or("built-in archive was already consumed")?;
        let bytes =
            measured("deferred-read", || archive.bytes()).map_err(|e| invalid(&self.path, e))?;
        let (_, payload, _) =
            envelope(archive.index.metadata(&bytes)).map_err(|e| invalid(&self.path, e))?;
        let object = archive.index.object(&bytes).map(<[u8]>::to_vec);
        // A process that compiles once keeps the whole archive instead of
        // copying its MIR records. The daemon keeps only the records.
        let shared =
            (checks == BodyChecks::Staged && object.is_none() && !crate::env::daemon_serving())
                .then_some(&bytes);
        let mut suite = decode_payload_with(payload, object, checks, work, shared)
            .map_err(|e| invalid(&self.path, e))?;
        suite.compiler = self.compiler.hash;
        if let Some(stamp) = archive.stamp {
            let _ = write_stamp_record(&self.path, &stamp.suite, stamp.executable);
        }
        Ok(suite)
    }

    fn activate(&self) -> Result<(), String> {
        self.activate_with(None)
    }

    fn activate_with(&self, work: Option<Overlap<'_>>) -> Result<(), String> {
        self.decoded
            .get_or_init(|| self.decode(BodyChecks::Staged, work).map(Arc::new))
            .as_ref()
            .map(|_| ())
            .map_err(Clone::clone)
    }
}

/// Loads matching metadata with every function body decoded, or returns source
/// fallback for a missing/stale suite.
pub fn load(path: &Path, executable: &Path) -> Result<Option<(BuiltinSuite, CheckMethod)>, String> {
    prepare(path, executable)?
        .map(|suite| {
            suite
                .decode(BodyChecks::Structure, None)
                .map(|decoded| (decoded, suite.compiler.method))
        })
        .transpose()
}

fn prepare(path: &Path, executable: &Path) -> Result<Option<PreparedSuite>, String> {
    let start = Instant::now();
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(invalid(path, e)),
    };
    let metadata = file.metadata().map_err(|e| invalid(path, e))?;
    let stamp = read_stamp(path);
    if let Some(stamp) = &stamp
        && stamp.suite.matches_metadata(&metadata)
        && let Some(suite) = prepare_stamped(path, executable, file, stamp)?
    {
        if std::env::var_os("FLUX_BUILTINS_TRACE").is_some() {
            eprintln!(
                "flux builtins: phase=stamped-framing elapsed={:.3}ms checksum=Stat",
                start.elapsed().as_secs_f64() * 1000.0
            );
        }
        return Ok(Some(suite));
    }
    let mut file = std::fs::File::open(path).map_err(|e| invalid(path, e))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|e| invalid(path, e))?;
    let metadata = file.metadata().map_err(|e| invalid(path, e))?;
    let index = ArchiveIndex::decode(&bytes).map_err(|e| invalid(path, e))?;
    if std::env::var_os("FLUX_BUILTINS_TRACE").is_some() {
        eprintln!(
            "flux builtins: phase=read-and-framing elapsed={:.3}ms",
            start.elapsed().as_secs_f64() * 1000.0
        );
    }
    let (identity, payload, checksum) =
        envelope(index.metadata(&bytes)).map_err(|e| invalid(path, e))?;
    let (checked, current) = measured("identity", || {
        check_executable(&identity, stamp.as_ref(), executable)
    })
    .map_err(|e| invalid(path, e))?;
    let cached = stamp
        .as_ref()
        .is_some_and(|stamp| stamp.suite.matches_metadata(&metadata));
    if checked.hash != identity.hash() {
        // A stale suite: remember this executable's hash too, so later runs
        // fall back to source mode without hashing it again.
        if let (Some(stamp), Some(current)) = (stamp.filter(|_| cached), current) {
            let _ = write_stamp_record(path, &stamp.suite, Some(current));
        }
        return Ok(None);
    }
    measured("checksum", || {
        if std::env::var_os("FLUX_BUILTINS_TRACE").is_some() {
            eprintln!(
                "flux builtins: checksum={}",
                if cached { "Stat" } else { "Hash" }
            );
        }
        if !cached && checksum.as_slice() != digest(payload) {
            return Err("built-in suite checksum mismatch".into());
        }
        Ok(())
    })
    .map_err(|e| invalid(path, e))?;
    let options = read_payload_options(&mut Decoder::new(payload), index.object(&bytes))
        .map_err(|e| invalid(path, e))?;
    // Only an archive already checked by this compiler can defer decoding.
    // Record a newly verified archive after semantic validation succeeds.
    let pending_stamp = if cached {
        if let Some(current) = current
            && let Some(stamp) = stamp
        {
            let _ = write_stamp_record(path, &stamp.suite, Some(current));
        }
        None
    } else {
        Some(SuiteStamp {
            suite: ExecutableIdentity::from_metadata(&metadata, digest(&bytes)),
            executable: current,
        })
    };
    Ok(Some(PreparedSuite {
        path: path.to_owned(),
        compiler: checked,
        options,
        payload_checksum: checksum
            .try_into()
            .map_err(|_| invalid(path, "invalid suite checksum length"))?,
        cached,
        archive: Mutex::new(Some(SuiteArchive {
            contents: SuiteContents::Read(Arc::new(bytes)),
            index,
            stamp: pending_stamp,
        })),
        decoded: OnceLock::new(),
        ordinals: OnceLock::new(),
    }))
}

/// Selects a suite that matches its stamp from its header, options and
/// checksum alone. `None` leaves the decision to the whole archive: a changed
/// compiler, an unusual header, or an object, whose hash every load checks.
fn prepare_stamped(
    path: &Path,
    executable: &Path,
    mut file: std::fs::File,
    stamp: &SuiteStamp,
) -> Result<Option<PreparedSuite>, String> {
    let length = file.metadata().map_err(|e| invalid(path, e))?.len();
    let index = ArchiveIndex::read_file_framing(&mut file, length).map_err(|e| invalid(path, e))?;
    if index.has_object() {
        return Ok(None);
    }
    let Some(header) = read_header(&mut file, &index.metadata_range()) else {
        return Ok(None);
    };
    let compiler = stat_executable(&header.identity, Some(stamp), executable)
        .map_err(|e| invalid(path, e))?
        .filter(|compiler| compiler.hash == header.identity.hash());
    let Some(compiler) = compiler else {
        return Ok(None);
    };
    let options = read_payload_options(&mut Decoder::new(&header.payload_start), None)
        .map_err(|e| invalid(path, e))?;
    Ok(Some(PreparedSuite {
        path: path.to_owned(),
        compiler,
        options,
        payload_checksum: header.checksum,
        cached: true,
        archive: Mutex::new(Some(SuiteArchive {
            contents: SuiteContents::Unread {
                file,
                identity: stamp.suite.clone(),
            },
            index,
            stamp: None,
        })),
        decoded: OnceLock::new(),
        ordinals: OnceLock::new(),
    }))
}

/// The parts of a suite's metadata that surround its tables.
struct SuiteHeader {
    identity: ExecutableIdentity,
    /// The beginning of the payload, which holds the suite's options.
    payload_start: Vec<u8>,
    checksum: [u8; 32],
}

fn read_header(file: &mut std::fs::File, metadata: &std::ops::Range<usize>) -> Option<SuiteHeader> {
    const PREFIX: usize = 4096;
    let end = metadata.end.min(metadata.start.checked_add(PREFIX)?);
    let prefix = ArchiveIndex::read_member(file, &(metadata.start..end)).ok()?;
    let mut d = Decoder::new(&prefix);
    if d.read(8).ok()? != MAGIC || u32::decode(&mut d).ok()? != VERSION {
        return None;
    }
    let identity = ExecutableIdentity::decode(&mut d).ok()?;
    let length = usize::try_from(u64::decode(&mut d).ok()?).ok()?;
    let start = prefix.len() - d.remaining();
    let tail = metadata.start.checked_add(start)?.checked_add(length)?;
    if tail > metadata.end || metadata.end - tail > PREFIX {
        return None;
    }
    let tail = ArchiveIndex::read_member(file, &(tail..metadata.end)).ok()?;
    let mut d = Decoder::new(&tail);
    let checksum = Vec::<u8>::decode(&mut d).ok()?.try_into().ok()?;
    d.finish().ok()?;
    Some(SuiteHeader {
        identity,
        payload_start: prefix[start..].to_vec(),
        checksum,
    })
}

/// The `.flib.stamp` record: the suite file's stat fields and hash, and the
/// stat fields and hash of the executable that last loaded it.
/// The suite header records the executable's stat fields at staging, but those
/// change when the executable is copied, linked or has its metadata changed.
struct SuiteStamp {
    suite: ExecutableIdentity,
    executable: Option<ExecutableIdentity>,
}

fn read_stamp(path: &Path) -> Option<SuiteStamp> {
    let bytes = std::fs::read(path.with_extension("flib.stamp")).ok()?;
    let mut d = Decoder::new(&bytes);
    let suite = ExecutableIdentity::decode(&mut d).ok()?;
    // Stamps written before the executable field existed end here.
    let executable = if d.remaining() == 0 {
        None
    } else {
        Option::<ExecutableIdentity>::decode(&mut d).ok()?
    };
    d.finish().ok()?;
    Some(SuiteStamp { suite, executable })
}

fn write_stamp_record(
    path: &Path,
    suite: &ExecutableIdentity,
    executable: Option<ExecutableIdentity>,
) -> Result<(), String> {
    let mut record = Encoder::new();
    suite.encode(&mut record).map_err(|e| e.to_string())?;
    executable.encode(&mut record).map_err(|e| e.to_string())?;
    write_atomic(&path.with_extension("flib.stamp"), &record.into_bytes())
        .map_err(|e| invalid(path, e))
}

/// Identifies the running executable for comparison with the suite header.
/// Matching stat fields, from the header or from the stamp, skip the hash;
/// otherwise the executable is hashed and its new identity returned as well.
fn check_executable(
    identity: &ExecutableIdentity,
    stamp: Option<&SuiteStamp>,
    executable: &Path,
) -> Result<(CheckedIdentity, Option<ExecutableIdentity>), String> {
    if let Some(checked) = stat_executable(identity, stamp, executable)? {
        return Ok((checked, None));
    }
    let current = ExecutableIdentity::capture(executable)?;
    let checked = CheckedIdentity {
        hash: current.hash(),
        method: CheckMethod::Hash,
    };
    Ok((checked, Some(current)))
}

/// The executable's identity if its stat fields match the header or the stamp.
fn stat_executable(
    identity: &ExecutableIdentity,
    stamp: Option<&SuiteStamp>,
    executable: &Path,
) -> Result<Option<CheckedIdentity>, String> {
    let metadata = std::fs::metadata(executable)
        .map_err(|e| format!("cannot stat {}: {e}", executable.display()))?;
    let seen = stamp
        .and_then(|stamp| stamp.executable.as_ref())
        .filter(|seen| seen.matches_metadata(&metadata));
    let known = seen.or(identity.matches_metadata(&metadata).then_some(identity));
    Ok(known.map(|known| CheckedIdentity {
        hash: known.hash(),
        method: CheckMethod::Stat,
    }))
}

fn envelope(
    metadata: &[u8],
) -> Result<(ExecutableIdentity, &[u8], Vec<u8>), flux_hir::flib::Error> {
    let mut header = Decoder::new(metadata);
    if header.read(8)? != MAGIC || u32::decode(&mut header)? != VERSION {
        return Err(flux_hir::flib::Error::new(
            "unsupported built-in suite header",
        ));
    }
    let identity = ExecutableIdentity::decode(&mut header)?;
    let length = usize::try_from(u64::decode(&mut header)?)
        .map_err(|_| flux_hir::flib::Error::new("built-in suite is too large"))?;
    if length > 512 * 1024 * 1024 {
        return Err(flux_hir::flib::Error::new("built-in suite is too large"));
    }
    let payload = header.read(length)?;
    let checksum = Vec::<u8>::decode(&mut header)?;
    header.finish()?;
    Ok((identity, payload, checksum))
}

fn already_staged(
    path: &Path,
    executable: &Path,
    native: bool,
    optimized: bool,
    strategy: PanicStrategy,
) -> Option<Vec<u8>> {
    let check = (|| -> Result<Option<Vec<u8>>, String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let archive = Archive::decode(&bytes).map_err(|e| e.to_string())?;
        if archive.object.is_some() != native {
            return Ok(None);
        }
        let (identity, payload, checksum) =
            envelope(&archive.metadata).map_err(|e| e.to_string())?;
        let current = identity.check(executable)?;
        if current.hash != identity.hash() || checksum.as_slice() != digest(payload) {
            return Ok(None);
        }
        let mut d = Decoder::new(payload);
        let target = String::decode(&mut d).map_err(|e| e.to_string())?;
        let flags = u8::decode(&mut d).map_err(|e| e.to_string())?;
        let tier = flags & 1 != 0;
        if flags & !3 != 0 || (flags & 2 != 0) != (strategy == PanicStrategy::Unwind) {
            return Ok(None);
        }
        let object_hash = Option::<Vec<u8>>::decode(&mut d).map_err(|e| e.to_string())?;
        if flux_codegen::Target::host().is_none_or(|h| h.triple() != target)
            || (native && tier != optimized)
        {
            return Ok(None);
        }
        let valid = match (&archive.object, object_hash) {
            (Some(bytes), Some(hash)) => hash.as_slice() == digest(bytes),
            (None, None) => true,
            _ => false,
        };
        if !valid {
            return Ok(None);
        }
        // Restaging can refresh the validation stamp. Check the semantic payload
        // before letting subsequent package builds defer its decode.
        decode_payload(payload, archive.object, BodyChecks::Structure)?;
        Ok(Some(bytes))
    })();
    check.ok().flatten()
}

fn write_stamp(path: &Path, bytes: &[u8], executable: &Path) -> Result<(), String> {
    let stamp = ExecutableIdentity::capture(path)?;
    if stamp.hash() != digest(bytes) {
        return Err(invalid(
            path,
            "built-in suite changed while recording its stat fields",
        ));
    }
    write_stamp_record(path, &stamp, ExecutableIdentity::capture(executable).ok())
}

struct SuiteOptions {
    optimized: bool,
    strategy: PanicStrategy,
    object_hash: Option<Vec<u8>>,
}

fn read_payload_options(
    d: &mut Decoder<'_>,
    object: Option<&[u8]>,
) -> Result<SuiteOptions, String> {
    let target = String::decode(d).map_err(|e| e.to_string())?;
    if flux_codegen::Target::host().is_none_or(|host| host.triple() != target) {
        return Err("built-in suite target mismatch".into());
    }
    let flags = u8::decode(d).map_err(|e| e.to_string())?;
    if flags & !3 != 0 {
        return Err("invalid built-in configuration flags".into());
    }
    let optimized = flags & 1 != 0;
    let strategy = if flags & 2 != 0 {
        PanicStrategy::Unwind
    } else {
        PanicStrategy::Abort
    };
    let object_hash = Option::<Vec<u8>>::decode(d).map_err(|e| e.to_string())?;
    match (object, object_hash.as_deref()) {
        (Some(bytes), Some(hash)) if hash == digest(bytes) => {}
        (None, None) => {}
        _ => return Err("built-in object checksum mismatch".into()),
    }
    Ok(SuiteOptions {
        optimized,
        strategy,
        object_hash,
    })
}

fn decode_payload(
    payload: &[u8],
    object: Option<Vec<u8>>,
    checks: BodyChecks,
) -> Result<BuiltinSuite, String> {
    decode_payload_with(payload, object, checks, None, None)
}

/// How a load treats the suite's function bodies.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BodyChecks {
    /// Decodes and type checks them all, before staging.
    Types,
    /// Decodes them all and checks their structure.
    Structure,
    /// Decodes each one when a compilation first needs it.
    Staged,
}

/// Decodes independent parts on the threads this job may use. The results are
/// in part order, and the first part that fails gives the error.
fn decode_parts<T: Send>(
    count: usize,
    decode: impl Fn(usize) -> Result<T, String> + Sync,
) -> Result<Vec<T>, String> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        loop {
            let part = next.fetch_add(1, Ordering::Relaxed);
            if part >= count {
                return done;
            }
            done.push((part, decode(part)));
        }
    };
    let workers = flux_codegen::workers::limit().get().min(count);
    let mut done = std::thread::scope(|scope| {
        let helpers: Vec<_> = (1..workers)
            .map_while(|_| {
                std::thread::Builder::new()
                    .stack_size(8 * 1024 * 1024)
                    .spawn_scoped(scope, work)
                    .ok()
            })
            .collect();
        let mut done = work();
        for helper in helpers {
            done.extend(helper.join().expect("built-in decoder panicked"));
        }
        done
    });
    done.sort_unstable_by_key(|(part, _)| *part);
    done.into_iter().map(|(_, result)| result).collect()
}

type WithInterface<'a> =
    dyn FnMut(&SourceDb, &ItemTree, &Signatures, &[flux_hir::flib::CrateIndices]) + 'a;

/// What a caller does while the suite is still being decoded.
pub struct Overlap<'a> {
    /// Gets the suite's layout before its rows are decoded, and returns at once.
    pub layout: &'a mut dyn FnMut(SuiteLayout),
    /// Runs when the interface is complete and the MIR is not.
    pub interface: &'a mut WithInterface<'a>,
}

/// Everything that decoding another crate's rows needs to know about the suite.
pub struct SuiteLayout {
    pub db: SourceDb,
    pub items: flux_hir::flib::ItemArchiveLayout,
    /// The rows that each built-in crate owns, in crate order.
    pub indices: Arc<[flux_hir::flib::CrateIndices]>,
}

fn decode_payload_with(
    payload: &[u8],
    object: Option<Vec<u8>>,
    checks: BodyChecks,
    work: Option<Overlap<'_>>,
    archive: Option<&Arc<Vec<u8>>>,
) -> Result<BuiltinSuite, String> {
    let mut d = Decoder::new(payload);
    if checks != BodyChecks::Types {
        d.skip_staged_mir_typing();
    }
    let SuiteOptions {
        optimized,
        strategy,
        ..
    } = read_payload_options(&mut d, object.as_deref())?;
    let hir = d.blob().map_err(|e| e.to_string())?;
    let signatures = d.blob().map_err(|e| e.to_string())?;
    let budget = d.share_allocation_budget();
    let mut hir = Decoder::new(hir).with_allocation_budget(budget.clone());
    let sources = measured("sources-and-names", || {
        let sources = flux_hir::flib::read_builtin_sources(&mut hir).map_err(|e| e.to_string())?;
        hir.finish().map_err(|e| e.to_string())?;
        Ok(sources)
    })?;
    d.ids = hir.ids.clone();
    let mut types = Decoder::with_ids(signatures, d.ids.clone());
    let types_parts = DecodedSignatureRows::parts(&mut types).map_err(|e| e.to_string())?;
    types.finish().map_err(|e| e.to_string())?;
    let mut work = work;
    if let Some(work) = &mut work {
        (work.layout)(SuiteLayout {
            db: sources.db().fork(),
            items: sources.layout(),
            indices: sources.indices().clone(),
        });
    }
    let indices = sources.indices().clone();
    enum Rows {
        Items(flux_hir::flib::BuiltinRows),
        Types(DecodedSignatureRows),
    }
    let (mut item_rows, mut type_rows) = (Vec::new(), Vec::new());
    let rows = measured("items-and-signatures", || {
        decode_parts(sources.parts() + types_parts.len(), |part| {
            match part.checked_sub(sources.parts()) {
                None => sources.read_part(part).map(Rows::Items),
                Some(part) => {
                    let mut types = Decoder::with_ids(types_parts[part], hir.ids.clone())
                        .with_allocation_budget(budget.clone());
                    DecodedSignatureRows::decode_part(&mut types).map(Rows::Types)
                }
            }
            .map_err(|e| e.to_string())
        })
    })?;
    for rows in rows {
        match rows {
            Rows::Items(rows) => item_rows.push(rows),
            Rows::Types(rows) => type_rows.push(rows),
        }
    }
    // The signatures join on their own; only their indexes need the items.
    let type_rows = Mutex::new(type_rows);
    let join = || {
        let rows = std::mem::take(&mut *type_rows.lock().unwrap_or_else(|e| e.into_inner()));
        measured("join-signatures", || Ok(DecodedSignatureRows::join(rows)))
    };
    let (assembled, joined) = std::thread::scope(|scope| {
        let helper = (flux_codegen::workers::limit().get() > 1)
            .then(|| std::thread::Builder::new().spawn_scoped(scope, join).ok())
            .flatten();
        let assembled = measured("join-items", || {
            sources.assemble(item_rows).map_err(|e| e.to_string())
        });
        let joined = match helper {
            Some(helper) => helper.join().expect("built-in signature join panicked"),
            None => join(),
        };
        (assembled, joined)
    });
    let (db, items) = assembled?;
    let mut sigs = measured("index-signatures", || Ok(joined?.finish(&items)))?;
    sigs.freeze();
    let decode_mir = |d: &mut Decoder<'_>| {
        let mut mir = empty_mir();
        mir.panic_strategy = strategy;
        measured("mir-and-values", || {
            mir.decode_builtin_suite(d, &items, &sigs, checks == BodyChecks::Staged, archive)
                .map_err(|e| e.to_string())
        })?;
        Ok::<_, String>(mir)
    };
    let parallel = work.and_then(|work| {
        std::thread::scope(|scope| {
            let worker = std::thread::Builder::new()
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, || decode_mir(&mut d))
                .ok()?;
            (work.interface)(&db, &items, &sigs, &indices);
            Some(worker.join().expect("built-in MIR worker panicked"))
        })
    });
    let mir = parallel.unwrap_or_else(|| decode_mir(&mut d))?;
    d.finish().map_err(|e| e.to_string())?;
    Ok(BuiltinSuite {
        compiler: [0; 32],
        db,
        indices,
        items: Arc::new(items),
        sigs,
        mir: Arc::new(mir),
        object,
        optimized,
    })
}

/// An empty destination for decoded MIR or source-program imports.
pub fn empty_mir() -> FileMir {
    FileMir {
        panic_strategy: selected_strategy(),
        deferred_functions: Default::default(),
        bodies: Default::default(),
        closures: Default::default(),
        consts: Default::default(),
        const_values: Default::default(),
        discriminants: Default::default(),
        diagnostics: Vec::new(),
        warnings: Vec::new(),
        bugs: Vec::new(),
    }
}

/// The same compiler-owned crate identities used by ordinary source compilation.
pub fn crate_hashes(items: &ItemTree, compiler: [u8; 32]) -> Vec<(flux_hir::CrateId, [u8; 32])> {
    items
        .crates
        .iter()
        .enumerate()
        .filter(|(_, c)| c.root.into_raw() < items.core.modules)
        .map(|(index, c)| {
            let mut bytes = compiler.to_vec();
            bytes.extend_from_slice(c.name.as_str().as_bytes());
            (flux_hir::CrateId(index as u32), digest(&bytes))
        })
        .collect()
}

/// Eagerly checks and stages the compiler-owned suite beside this executable.
pub fn stage(native_object: bool, optimized: bool) -> Result<PathBuf, String> {
    stage_with_strategy(native_object, optimized, PanicStrategy::Abort)
}

pub fn stage_with_strategy(
    native_object: bool,
    optimized: bool,
    strategy: PanicStrategy,
) -> Result<PathBuf, String> {
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let path = executable.with_file_name(suite_name(strategy));
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // Linux current_exe resolves symlinks. A local target directory may itself
    // point to a build cache, so compare its canonical path as well.
    let local_output = ["target", "out"].iter().any(|name| {
        repository
            .join(name)
            .canonicalize()
            .is_ok_and(|root| path.starts_with(root))
    });
    if !local_output
        && !path
            .components()
            .any(|part| part.as_os_str() == "target" || part.as_os_str() == "out")
    {
        return Err("build-builtins requires an executable under target/ or out/".into());
    }
    if let Some(bytes) = already_staged(&path, &executable, native_object, optimized, strategy) {
        // Restaging an unchanged suite repairs its stamp, so the next load
        // takes the stat path for both the suite and the executable.
        let suite = std::fs::metadata(&path).map_err(|e| invalid(&path, e))?;
        let current = std::fs::metadata(&executable).map_err(|e| invalid(&path, e))?;
        let fresh = read_stamp(&path).is_some_and(|stamp| {
            stamp.suite.matches_metadata(&suite)
                && stamp
                    .executable
                    .is_some_and(|seen| seen.matches_metadata(&current))
        });
        if !fresh {
            write_stamp(&path, &bytes, &executable)?;
        }
        return Ok(path);
    }
    let identity = ExecutableIdentity::capture(&executable)?;
    crate::flib::checked_compiler_identity(identity.hash())?;
    let db = SourceDb::new();
    let hir = flux_hir::Core::get().hir();
    let functions: Vec<_> = hir
        .items
        .functions
        .iter()
        .filter(|(_, f)| f.has_body)
        .map(|(id, _)| id)
        .collect();
    let typed = flux_ty::check_file_all(hir);
    if !typed.diagnostics.is_empty()
        || !hir.diagnostics.is_empty()
        || !db.syntax_errors().is_empty()
    {
        crate::diagnostics::report_all(&db, &mut typed.diagnostics.clone());
        crate::diagnostics::report_all(&db, &mut hir.diagnostics.clone());
        return Err("built-in suite contains source or type diagnostics".into());
    }
    let mut mir =
        flux_mir::build_file_with_roots_and_panic_strategy(hir, &typed, &functions, strategy);
    if !mir.diagnostics.is_empty() || !mir.bugs.is_empty() {
        crate::diagnostics::report_all(&db, &mut mir.diagnostics);
        return Err(format!(
            "built-in suite contains MIR diagnostics: {:?} {:?}",
            mir.diagnostics, mir.bugs
        ));
    }
    let (inlined, _) = flux_mir::inline::inline_library(&hir.items, &typed.sigs, &mir);
    let target = flux_codegen::Target::host().ok_or("unsupported built-in target")?;
    let hashes = crate_hashes(&hir.items, identity.hash());
    let object = if native_object {
        let mut module = flux_codegen::lower_crate(
            hir,
            &typed,
            &mir,
            flux_codegen::Compilation {
                kind: flux_codegen::OutputKind::BuiltinSuite,
                crate_hashes: &hashes,
                imported: &[],
                required_functions: &[],
                required_instances: &[],
                builtin_object: false,
                defer_shared: false,
            },
        )
        .map_err(|e| format!("cannot lower built-in object: {e:?}"))?;
        Some(
            flux_codegen::compile_object_with_panic_strategy(
                &mut module,
                target,
                if optimized {
                    flux_codegen::OptimizationTier::Full
                } else {
                    flux_codegen::OptimizationTier::None
                },
                strategy,
            )
            .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let mut e = Encoder::new();
    target.triple().encode(&mut e).map_err(|e| e.to_string())?;
    (u8::from(optimized) | (u8::from(strategy == PanicStrategy::Unwind) << 1))
        .encode(&mut e)
        .map_err(|e| e.to_string())?;
    object
        .as_ref()
        .map(|bytes| digest(bytes).to_vec())
        .encode(&mut e)
        .map_err(|e| e.to_string())?;
    let mut items = hir.items.clone();
    items.builtin_ordinals = Some(Arc::new(flux_ty_ir::type_identity::builtin_ordinals(
        &items,
    )?));
    e.independent_records(|e| flux_hir::flib::write_builtin_suite(&items, &db, e))
        .map_err(|e| e.to_string())?;
    e.independent_records(|e| typed.sigs.encode_flib_parts(&hir.items, e))
        .map_err(|e| e.to_string())?;
    mir.encode_builtin_suite(&inlined, &mut e, &hir.items, &typed.sigs)
        .map_err(|e| e.to_string())?;
    let payload = e.into_bytes();
    // Loading skips MIR type checks, so check the exact bytes here, once.
    decode_payload(&payload, object.clone(), BodyChecks::Types)
        .map_err(|e| format!("staged built-in suite does not load: {e}"))?;
    let mut header = Encoder::new();
    header.write(MAGIC);
    VERSION.encode(&mut header).map_err(|e| e.to_string())?;
    identity.encode(&mut header).map_err(|e| e.to_string())?;
    (payload.len() as u64)
        .encode(&mut header)
        .map_err(|e| e.to_string())?;
    header.write(&payload);
    digest(&payload)
        .as_slice()
        .encode(&mut header)
        .map_err(|e| e.to_string())?;
    let bytes = Archive {
        metadata: header.into_bytes(),
        object,
    }
    .encode()
    .map_err(|e| e.to_string())?;
    write_atomic(&path, &bytes).map_err(|e| invalid(&path, e))?;
    write_stamp(&path, &bytes, &executable)?;
    Ok(path)
}

impl BuiltinSuite {
    /// Creates one compilation's providers without parsing or inferring built-ins.
    pub fn providers(
        &self,
    ) -> Result<(flux_ty::flib::LoadedTypes, flux_mir::imported::ImportedMir), String> {
        let hashes = crate_hashes(&self.items, self.compiler);
        let loaded = flux_ty::flib::LoadedTypes::with_builtin_prefix(
            &self.items,
            self.sigs.fork_for_extension(),
            &hashes,
        )
        .map_err(|e| e.to_string())?;
        let imported = flux_mir::imported::ImportedMir::with_builtin_prefix(
            &self.items,
            empty_mir(),
            self.mir.clone(),
        )
        .map_err(|e| e.to_string())?;
        Ok((loaded, imported))
    }
    /// Uses a native suite object only for a matching program tier.
    pub fn use_object(&self, optimized: bool) -> bool {
        self.object.is_some()
            && self.optimized == optimized
            && std::env::var_os("FLUX_BUILTINS_MIR_ONLY").is_none()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_deferred_read_rejects_a_file_that_changed_after_its_stamp() {
        let path = std::env::temp_dir().join(format!("flux-suite-read-{}", std::process::id()));
        let archive = Archive {
            metadata: b"suite".to_vec(),
            object: None,
        }
        .encode()
        .unwrap();
        let open = || {
            std::fs::write(&path, &archive).unwrap();
            let file = std::fs::File::open(&path).unwrap();
            let identity =
                ExecutableIdentity::from_metadata(&file.metadata().unwrap(), digest(&archive));
            SuiteArchive {
                contents: SuiteContents::Unread { file, identity },
                index: ArchiveIndex::decode(&archive).unwrap(),
                stamp: None,
            }
        };
        let mut unchanged = open();
        assert_eq!(*unchanged.bytes().unwrap(), archive);
        std::fs::write(&path, b"replaced").unwrap();
        assert_eq!(*unchanged.bytes().unwrap(), archive, "read once");

        let mut changed = open();
        std::fs::write(&path, b"a longer replacement of the suite").unwrap();
        assert!(changed.bytes().is_err());
        std::fs::remove_file(&path).unwrap();
    }
}
