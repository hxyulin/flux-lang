//! Reuses the native requirements of separately compiled dependencies.

use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use flux_codegen::{
    Compilation, LoweredCrate, NativeDefinitions, ObjectOptimization, ObjectOptions, OutputKind,
    Target,
};
use flux_hir::{Hir, ItemTree};
use flux_mir::imported::ImportedMir;
use object::{Object, ObjectSymbol};

use crate::build::Timings;
use flux_metadata::flib;
use flux_metadata::flib::executable::Stamp;

/// The dependency graph key, the digest of all that follows it, the key of
/// the registry part and the lengths of the units and of the registry part's
/// objects. The packed units follow, then those objects, and then the lines of
/// [`Registry::followed`]. The last two are empty without a registry part.
pub(crate) const HEADER_LEN: usize = 112;
const DIGEST: Range<usize> = 32..64;
const REGISTRY_KEY: Range<usize> = 64..96;
const UNITS_LEN: Range<usize> = 96..104;
const REGISTRY_LEN: Range<usize> = 104..HEADER_LEN;
const MAX_RETAINED_DEMAND_BYTES: u64 = 96 * 1024 * 1024;
struct RetainedDemand {
    // Only a read of a settled file can bind a stamp to these bytes.
    verified: Option<Stamp>,
    payload: Arc<Payload>,
}

static RETAINED_DEMAND: Mutex<Option<RetainedDemand>> = Mutex::new(None);

/// A caller-only rebuild can replace the executable freshness record.
/// Keep the last dependency lowering's provenance separately. This confers
/// no authority to reuse the caller's objects.
struct Lowering {
    graph: [u8; 32],
    inputs: [u8; 32],
    payload: [u8; 32],
    selection: Selection,
}

#[derive(Clone)]
pub(super) struct Selection {
    /// Live roots from the probe that actually selected this payload.
    pub(super) roots: [u8; 32],
    /// Caller relocation graph and native inputs of a successful direct link.
    pub(super) direct: Option<([u8; 32], crate::native_link::Snapshot)>,
}

// A caller can drop an edge to a helper without changing its import list.
// That can change which archive members supply a live weak definition.
// Bind each relocation to the function that owns it. Argument setup may
// change instruction counts, so identify functions by symbol order.
pub(super) fn caller_link_graph(objects: &[Vec<u8>]) -> Option<[u8; 32]> {
    use object::macho::*;
    use object::read::macho::{MachHeader, MachOFile64};
    use object::{LittleEndian, ObjectSection, SymbolIndex};

    let mut digest = blake3::Hasher::new();
    for bytes in objects {
        let file = MachOFile64::<LittleEndian>::parse(bytes.as_slice()).ok()?;
        let endian = file.endian();
        digest.update(&file.macho_header().flags(endian).to_le_bytes());
        let text = file.section_by_name("__text")?;
        let mut starts = Vec::new();
        for symbol in file.symbols() {
            let raw = symbol.macho_symbol();
            let name = symbol.name_bytes().ok()?;
            let desc = raw.n_desc.get(endian);
            // A weak import can resolve to zero even on a successful link.
            if symbol.is_undefined() && (symbol.is_weak() || symbol.address() != 0) {
                return None;
            }
            digest.update(&(name.len() as u64).to_le_bytes());
            digest.update(name);
            digest.update(&[raw.n_type, raw.n_sect]);
            digest.update(&desc.to_le_bytes());
            if symbol.section_index() == Some(text.index()) {
                if desc & N_ALT_ENTRY != 0 || name.starts_with(b"L") || name.starts_with(b"ltmp") {
                    return None;
                }
                starts.push((symbol.address(), symbol.index().0));
            } else if let Some(index) = symbol.section_index() {
                let section = file.section_by_index(index).ok()?;
                digest.update(
                    &symbol
                        .address()
                        .checked_sub(section.address())?
                        .to_le_bytes(),
                );
            }
        }
        digest.update(&u64::MAX.to_le_bytes());
        starts.sort_unstable();
        let end = text.address().checked_add(text.size())?;
        let owner = |address| {
            if address >= end {
                return None;
            }
            let after = starts.partition_point(|&(start, _)| start <= address);
            Some(starts[after.checked_sub(1)?].1 as u64)
        };
        digest.update(&(starts.len() as u64).to_le_bytes());
        for &(start, symbol) in &starts {
            if owner(start)? != symbol as u64 {
                return None;
            }
            digest.update(&(symbol as u64).to_le_bytes());
        }
        // The linker keeps every function spanned by an unwind record.
        // Its byte range can grow while the covered symbols stay the same.
        let last_owner =
            |start: u64, length: u64| owner(start.checked_add(length.checked_sub(1)?)?);
        digest.update(&(file.sections().count() as u64).to_le_bytes());
        for section in file.sections() {
            let data = section.data().ok()?;
            let name = section.name().ok()?;
            digest.update(&section.macho_section().sectname);
            digest.update(&section.macho_section().segname);
            digest.update(&section.macho_section().flags.get(endian).to_le_bytes());
            if !matches!(name, "__text" | "__compact_unwind" | "__eh_frame") {
                digest.update(&section.size().to_le_bytes());
                digest.update(data);
            }
            let relocations = section.macho_relocations().ok()?;
            digest.update(&(relocations.len() as u64).to_le_bytes());
            for relocation in relocations {
                if relocation.r_scattered(endian, CPU_TYPE_ARM64) {
                    return None;
                }
                let info = relocation.info(endian);
                let at = info.r_address as usize;
                digest.update(&relocation.r_word1.get(endian).to_le_bytes());
                if name == "__compact_unwind" {
                    // Accept only the compiler's local function records.
                    if info.r_extern
                        || info.r_symbolnum as usize != text.index().0
                        || !at.is_multiple_of(32)
                        || info.r_type != ARM64_RELOC_UNSIGNED
                        || info.r_length != 3
                    {
                        return None;
                    }
                    let start = u64::from_le_bytes(data.get(at..at + 8)?.try_into().ok()?);
                    let len = u32::from_le_bytes(data.get(at + 8..at + 12)?.try_into().ok()?);
                    digest.update(&owner(start)?.to_le_bytes());
                    digest.update(&last_owner(start, u64::from(len))?.to_le_bytes());
                    continue;
                }
                if !info.r_extern {
                    return None;
                }
                if section.index() == text.index() {
                    digest.update(&owner(text.address().checked_add(at as u64)?)?.to_le_bytes());
                    digest.update(data.get(at..at + (1 << info.r_length))?);
                } else {
                    digest.update(&info.r_address.to_le_bytes());
                    if name == "__eh_frame" {
                        // The compiler emits a subtractor pair for the FDE's
                        // start address, followed by an eight-byte length.
                        let target = file
                            .symbol_by_index(SymbolIndex(info.r_symbolnum as usize))
                            .ok()?;
                        if info.r_type == ARM64_RELOC_UNSIGNED
                            && target.section_index() == Some(text.index())
                        {
                            let len =
                                u64::from_le_bytes(data.get(at + 8..at + 16)?.try_into().ok()?);
                            digest.update(&last_owner(target.address(), len)?.to_le_bytes());
                        } else if info.r_type != ARM64_RELOC_SUBTRACTOR
                            || target.section_index() != Some(section.index())
                        {
                            return None;
                        }
                    }
                }
            }
        }
    }
    Some(digest.finalize().into())
}

static LAST_LOWERING: Mutex<Option<Lowering>> = Mutex::new(None);

pub(super) fn clear_cache() {
    *RETAINED_DEMAND
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = None;
    *LAST_LOWERING
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = None;
}

fn remember(payload: &Arc<Payload>, verified: Option<Stamp>) {
    let previous = RETAINED_DEMAND
        .lock()
        .expect("specialization cache poisoned")
        .replace(RetainedDemand {
            verified,
            payload: payload.clone(),
        });
    drop(previous);
}

fn cache_path(output: &Path) -> PathBuf {
    let mut path = output.as_os_str().to_owned();
    path.push(".dependency-specializations");
    PathBuf::from(path)
}

/// Finds the units of the last build in a kept object, if it made `count`.
pub(crate) fn unit_ranges(path: &Path, count: usize) -> Option<Vec<Range<usize>>> {
    let mut file = File::open(path).ok()?;
    let mut header = [0; HEADER_LEN];
    file.read_exact(&mut header).ok()?;
    let end = HEADER_LEN.checked_add(length(&header, UNITS_LEN)?)?;
    flib::ArchiveIndex::unit_ranges(&mut file, HEADER_LEN..end, count)
}

fn length(entry: &[u8], field: Range<usize>) -> Option<usize> {
    let length = u64::from_le_bytes(entry.get(field)?.try_into().ok()?);
    usize::try_from(length).ok()
}

pub(super) fn demand_path(output: &Path) -> PathBuf {
    let mut path = output.as_os_str().to_owned();
    path.push(".demand");
    PathBuf::from(path)
}

/// Defers specialization work to an executable with its own cache entry.
/// The executable validates the entry against its resolved dependency graph.
pub fn defer_to_executable(library: &Path, output: &Path) -> bool {
    cache_path(&demand_path(output)).is_file() && !cache_path(library).is_file()
}

pub(super) struct Cache {
    key: [u8; 32],
    object: Option<Specializations>,
}

/// The part of a kept object that only immutable packages determine. An edit
/// of a package in the workspace leaves it as it is.
pub(super) struct Registry {
    key: [u8; 32],
    /// Packed, as in the kept object.
    objects: Vec<u8>,
    /// The definitions in the packages' own objects whose references led to
    /// this part, one in each line. It has all that they need, so a build that
    /// keeps the part does not follow them again.
    followed: String,
    /// What the part defines, and what it followed.
    settled: HashSet<String>,
}

impl Registry {
    /// The key for the published hashes of the immutable packages.
    pub(super) fn key(checksums: &[u8], options: crate::BuildOptions) -> Option<[u8; 32]> {
        let mut checksums = checksums.to_vec();
        checksums.extend_from_slice(b"flux-registry-part-v2");
        Cache::key(&checksums, options)
    }

    pub(super) fn read(output: &Path, key: [u8; 32]) -> Option<Self> {
        let mut file = File::open(cache_path(output)).ok()?;
        let mut entry = vec![0; HEADER_LEN];
        file.read_exact(&mut entry).ok()?;
        if entry[REGISTRY_KEY] != key {
            return None;
        }
        file.read_to_end(&mut entry).ok()?;
        if !has_valid_digest(&entry) {
            return None;
        }
        let [_, objects, followed] = regions(&entry)?;
        Self::new(
            key,
            objects.to_vec(),
            std::str::from_utf8(followed).ok()?.to_owned(),
        )
    }

    fn new(key: [u8; 32], objects: Vec<u8>, followed: String) -> Option<Self> {
        let mut settled = followed.lines().map(str::to_owned).collect();
        add_symbols(&objects, &mut settled)?;
        Some(Self {
            key,
            objects,
            followed,
            settled,
        })
    }

    /// The definitions that need no more instances while the part is kept.
    pub(super) fn settled(&self) -> &HashSet<String> {
        &self.settled
    }

    /// Compiles the instances that `module` defines. The lowering also
    /// followed the definitions in `followed`.
    pub(super) fn compile(
        key: [u8; 32],
        (mut module, followed): (LoweredCrate, &[String]),
        output: &Path,
        policy: (Target, ObjectOptions, std::num::NonZeroUsize),
        timings: &mut Timings,
    ) -> Option<Self> {
        let objects = timings
            .time("registry instance backend", || {
                crate::backend_units::compile_program(
                    &mut module,
                    policy.2,
                    crate::backend_units::Program::RegistryInstances,
                    "registry-specializations",
                    policy.0,
                    &cache_path(output),
                    policy.1,
                    false,
                    None,
                )
            })
            .ok()?;
        Self::new(key, flib::pack_objects(objects).ok()?, followed.join("\n"))
    }
}

fn has_valid_digest(entry: &[u8]) -> bool {
    entry
        .get(DIGEST.end..)
        .is_some_and(|rest| entry[DIGEST] == *blake3::hash(rest).as_bytes())
}

/// Adds the functions that packed objects define for the linker.
fn add_symbols(packed: &[u8], symbols: &mut HashSet<String>) -> Option<()> {
    for bytes in flib::unpack_objects(packed).ok()? {
        let object = object::File::parse(bytes).ok()?;
        if object.format() != object::BinaryFormat::MachO
            || object.architecture() != object::Architecture::Aarch64
            || object.kind() != object::ObjectKind::Relocatable
        {
            return None;
        }
        symbols.extend(
            object
                .symbols()
                .filter(|symbol| {
                    symbol.is_definition()
                        && !symbol.is_local()
                        && symbol.kind() == object::SymbolKind::Text
                })
                .filter_map(|symbol| symbol.name().ok()?.strip_prefix('_').map(str::to_owned)),
        );
    }
    Some(())
}

impl Cache {
    pub(super) fn open(
        output: &Path,
        checksums: &[u8],
        prepared: Option<Specializations>,
        options: crate::BuildOptions,
        retain: bool,
    ) -> Option<Self> {
        let key = Self::key(checksums, options)?;
        let object = prepared
            .filter(|object| object.payload.entry[..32] == key)
            .or_else(|| read_specializations(&cache_path(output), key, retain));
        Some(Self { key, object })
    }

    /// A cache whose object is to be built.
    pub(super) fn empty(checksums: &[u8], options: crate::BuildOptions) -> Option<Self> {
        let key = Self::key(checksums, options)?;
        Some(Self { key, object: None })
    }

    pub(super) fn key(checksums: &[u8], options: crate::BuildOptions) -> Option<[u8; 32]> {
        if checksums.is_empty() {
            return None;
        }
        let mut hash = blake3::Hasher::new();
        hash.update(if options.optimized() {
            b"flux-dependency-specializations-darwin-arm64-release-abort-v2"
        } else if options.compact_debug() {
            b"flux-dependency-specializations-darwin-arm64-compact-debug-abort-v1"
        } else {
            b"flux-dependency-specializations-darwin-arm64-debug-abort-v1"
        });
        if !options.optimized() {
            let units = crate::backend_units::Program::Library
                .units(options.codegen_units, options.release())
                .ok()?;
            hash.update(&units.get().to_le_bytes());
        }
        hash.update(&flib::compiler_identity().ok()?);
        let builtins = flux_metadata::builtins::object_hash(options.optimized());
        hash.update(&[u8::from(builtins.is_some())]);
        if let Some(object_hash) = builtins {
            hash.update(object_hash);
        }
        hash.update(checksums);
        Some(*hash.finalize().as_bytes())
    }

    /// Checks whether this graph has a demand-cache entry before retaining it.
    /// The caller still opens and verifies the object before using it.
    pub(super) fn matches_demand(
        output: &Path,
        checksums: &[u8],
        options: crate::BuildOptions,
    ) -> bool {
        Self::key(&Self::demand_checksums(checksums), options).is_some_and(|key| {
            let mut header = [0; 32];
            std::fs::File::open(cache_path(&demand_path(output)))
                .and_then(|mut file| file.read_exact(&mut header))
                .is_ok()
                && header == key
        })
    }

    fn demand_checksums(checksums: &[u8]) -> Vec<u8> {
        let mut checksums = checksums.to_vec();
        checksums.extend_from_slice(b"flux-specialization-demand-v1");
        checksums
    }

    pub(super) fn open_demand(
        output: &Path,
        checksums: &[u8],
        options: crate::BuildOptions,
        retain: bool,
    ) -> Option<Self> {
        let mut cache = Self::for_demand(checksums, options)?;
        cache.object = read_specializations(&cache_path(&demand_path(output)), cache.key, retain);
        Some(cache)
    }

    pub(super) fn for_demand(checksums: &[u8], options: crate::BuildOptions) -> Option<Self> {
        let key = Self::key(&Self::demand_checksums(checksums), options)?;
        Some(Self { key, object: None })
    }

    /// Reads the verified payload of a compatible earlier invocation. The
    /// new entry and any native link using it need the current exact graph.
    pub(super) fn reuse_demand(
        &self,
        output: &Path,
        previous: &crate::artifact_cache::DemandSpecializationProof,
    ) -> Option<Specializations> {
        self.retag(output, previous.graph, previous.payload)
    }

    pub(super) fn reuse_lowering(
        &self,
        output: &Path,
        previous: Self,
        inputs: [u8; 32],
    ) -> Option<(Specializations, Selection)> {
        let (payload, selection) = {
            let last = LAST_LOWERING.lock().expect("specialization cache poisoned");
            let last = last.as_ref()?;
            if last.graph != previous.key || last.inputs != inputs {
                return None;
            }
            (last.payload, last.selection.clone())
        };
        Some((self.retag(output, previous.key, payload)?, selection))
    }

    fn retag(&self, output: &Path, graph: [u8; 32], payload: [u8; 32]) -> Option<Specializations> {
        let retain = crate::artifact_cache::early_root_split();
        let mut object = read_specializations(&cache_path(&demand_path(output)), graph, retain)?;
        if object.revisions().1 != payload {
            return None;
        }
        if retain {
            // Transfer the verified buffer out of the one-entry cache. No
            // other owner may observe the replacement graph key.
            RETAINED_DEMAND
                .lock()
                .expect("specialization cache poisoned")
                .take_if(|last| Arc::ptr_eq(&last.payload, &object.payload));
        }
        Arc::get_mut(&mut object.payload)?.entry[..32].copy_from_slice(&self.key);
        object.publish = true;
        Some(object)
    }

    pub(super) fn take_object(&mut self) -> Option<Specializations> {
        self.object.take()
    }

    pub(super) fn into_object(self) -> Option<Specializations> {
        self.object
    }

    pub(super) fn needs_build(&self) -> bool {
        self.object.is_none()
    }

    pub(super) fn prepare(
        self,
        dependencies: Option<(ItemTree, &flux_ty::flib::LoadedTypes, &mut ImportedMir)>,
        native: &HashSet<String>,
        output: &Path,
        compilation: Compilation<'_>,
        policy: (Target, ObjectOptions, std::num::NonZeroUsize),
        timings: &mut Timings,
    ) -> Option<Specializations> {
        if let Some(object) = self.object {
            return Some(object);
        }
        let module = lower_dependencies(
            dependencies?,
            native,
            None,
            compilation,
            policy.1.optimization,
            timings,
        )?;
        self.compile_lowered(module, None, output, policy, timings)
    }

    pub(super) fn compile_lowered(
        &self,
        mut module: LoweredCrate,
        registry: Option<&Registry>,
        output: &Path,
        policy: (Target, ObjectOptions, std::num::NonZeroUsize),
        timings: &mut Timings,
    ) -> Option<Specializations> {
        // Only one specialization group is linked into the executable.
        // Distinguish it from the root ("0") and libraries (hex salts)
        // without invalidating every debug unit when a dependency changes.
        let salt = if matches!(
            policy.1.optimization,
            ObjectOptimization::Tier(flux_codegen::OptimizationTier::Full)
        ) {
            crate::backend_units::salt(&self.key)
        } else {
            "specializations".to_owned()
        };
        let objects = timings
            .time("dependency specialization backend", || {
                crate::backend_units::compile_program(
                    &mut module,
                    policy.2,
                    crate::backend_units::Program::DependencySpecializations,
                    &salt,
                    policy.0,
                    &cache_path(output),
                    policy.1,
                    false,
                    None,
                )
            })
            .ok()?;
        let mut entry = flib::pack_objects_after(&[0; HEADER_LEN], objects).ok()?;
        let units = (entry.len() - HEADER_LEN) as u64;
        entry[..32].copy_from_slice(&self.key);
        entry[UNITS_LEN].copy_from_slice(&units.to_le_bytes());
        if let Some(registry) = registry {
            let length = registry.objects.len() as u64;
            entry[REGISTRY_KEY].copy_from_slice(&registry.key);
            entry[REGISTRY_LEN].copy_from_slice(&length.to_le_bytes());
            entry.extend_from_slice(&registry.objects);
            entry.extend_from_slice(registry.followed.as_bytes());
        }
        let digest = blake3::hash(&entry[DIGEST.end..]);
        entry[DIGEST].copy_from_slice(digest.as_bytes());
        Specializations::new(entry, true)
    }
}

/// A dependency graph that instances are lowered from.
pub(super) struct Graph<'a> {
    hir: Hir,
    typed: flux_ty::TypedFile,
    imported: &'a mut ImportedMir,
}

impl<'a> Graph<'a> {
    pub(super) fn new(
        (items, loaded, imported): (ItemTree, &flux_ty::flib::LoadedTypes, &'a mut ImportedMir),
        crate_hashes: &[(flux_hir::CrateId, [u8; 32])],
    ) -> Option<Self> {
        let hir = Hir::from_checked_items(items);
        let mut sigs = loaded.signatures().clone();
        sigs.type_ids = sigs.type_ids.fork();
        let identities = crate::flib_build::crate_identities(&hir.items, crate_hashes).ok()?;
        sigs.type_ids.set_crate_hashes(&identities);
        let typed = flux_ty::TypedFile {
            sigs,
            bodies: Default::default(),
            consts: Default::default(),
            diagnostics: Vec::new(),
            warnings: Vec::new(),
        };
        Some(Self {
            hir,
            typed,
            imported,
        })
    }

    /// Lowers `instances`, or what the objects of the graph require, with
    /// everything they reach that `definitions` lack.
    pub(super) fn lower(
        &mut self,
        instances: Option<&[flux_ty::Instance]>,
        definitions: NativeDefinitions<'_>,
        compilation: Compilation<'_>,
        optimization: ObjectOptimization,
        timings: &mut Timings,
    ) -> Option<LoweredCrate> {
        let inlined = optimization.is_debug() && !compilation.builtin_object;
        let phase = match instances {
            None => "dependency specialization lowering",
            Some(_) => "registry instance lowering",
        };
        let (hir, typed) = (&self.hir, &self.typed);
        timings.time_lowering_phase(phase, |parts| {
            (self.imported).with_codegen_inputs(inlined, |mir, required_instances| {
                let required_instances = instances.unwrap_or(required_instances);
                if required_instances.is_empty() {
                    return None;
                }
                flux_ty::Ty::with_substitution_cache(|| {
                    flux_codegen::lower_native_object(
                        hir,
                        typed,
                        mir,
                        Compilation {
                            kind: OutputKind::DependencySpecializations,
                            required_functions: &[],
                            required_instances,
                            ..compilation
                        },
                        definitions,
                        optimization,
                        Some(parts),
                    )
                    .ok()
                })
            })
        })
    }
}

pub(super) fn lower_dependencies(
    graph: (ItemTree, &flux_ty::flib::LoadedTypes, &mut ImportedMir),
    native: &HashSet<String>,
    roots: Option<&HashSet<String>>,
    compilation: Compilation<'_>,
    optimization: ObjectOptimization,
    timings: &mut Timings,
) -> Option<LoweredCrate> {
    Graph::new(graph, compilation.crate_hashes)?.lower(
        None,
        NativeDefinitions {
            dependencies: native,
            specializations: None,
            specialization_roots: roots,
            shared: flux_codegen::SharedDefinitions::Compile,
            edited: None,
            visit_native: false,
        },
        compilation,
        optimization,
        timings,
    )
}

fn read_specializations(path: &Path, key: [u8; 32], retain: bool) -> Option<Specializations> {
    let mut file = File::open(path).ok()?;
    let metadata = retain
        .then(|| file.metadata().ok())
        .flatten()
        .filter(|entry| entry.is_file() && entry.len() <= MAX_RETAINED_DEMAND_BYTES);
    let stamp = metadata.as_ref().map(Stamp::of).filter(Stamp::settled);
    // A changed graph can still reuse this payload under its old key.
    // Reject a mismatched header before evicting the retained buffer.
    let mut entry = vec![0; key.len()];
    file.read_exact(&mut entry).ok()?;
    if entry != key {
        return None;
    }
    if let Some(metadata) = metadata {
        let mut last = RETAINED_DEMAND
            .lock()
            .expect("specialization cache poisoned");
        if let Some(previous) = last.as_ref()
            && previous.payload.entry[..32] == key
            && previous.payload.entry.len() as u64 == metadata.len()
        {
            if previous.verified.is_some() && previous.verified == stamp {
                return Some(Specializations {
                    payload: previous.payload.clone(),
                    publish: false,
                });
            }
            if previous.verified.is_none() {
                // The daemon already parsed this object when it linked it.
                // Check every byte against the open file until its stamp settles.
                let payload = previous.payload.clone();
                drop(last);
                let mut buffer = vec![0; (64 * 1024).min(payload.entry.len())];
                for chunk in payload.entry[key.len()..].chunks(buffer.len()) {
                    let bytes = &mut buffer[..chunk.len()];
                    file.read_exact(bytes).ok()?;
                    if bytes != chunk {
                        return None;
                    }
                }
                if Stamp::of(&file.metadata().ok()?) != Stamp::of(&metadata) {
                    return None;
                }
                if stamp.is_some() {
                    remember(&payload, stamp);
                }
                return Some(Specializations {
                    payload,
                    publish: false,
                });
            }
        }
        let previous = last.take();
        drop(last);
        drop(previous);
    }
    file.read_to_end(&mut entry).ok()?;
    if !has_valid_digest(&entry) {
        return None;
    }
    let object = Specializations::new(entry, false)?;
    if let Some(stamp) = stamp
        && file
            .metadata()
            .is_ok_and(|entry| Stamp::of(&entry) == stamp)
    {
        remember(&object.payload, Some(stamp));
    }
    Some(object)
}

/// Reads the object that the last link of `output` used, whose digest the
/// executable's record has.
pub(super) fn read_linked(output: &Path, payload: [u8; 32]) -> Option<Specializations> {
    let path = cache_path(output);
    let mut key = [0; 32];
    File::open(&path).ok()?.read_exact(&mut key).ok()?;
    read_specializations(&path, key, crate::session::daemon_serving())
        .filter(|object| object.revisions().1 == payload)
}

/// What follows the header of an entry: the packed units, the packed objects
/// of the registry part, and the names that it followed.
fn regions(entry: &[u8]) -> Option<[&[u8]; 3]> {
    let (units, rest) = entry
        .get(HEADER_LEN..)?
        .split_at_checked(length(entry, UNITS_LEN)?)?;
    let (registry, followed) = rest.split_at_checked(length(entry, REGISTRY_LEN)?)?;
    Some([units, registry, followed])
}

/// The packed objects of an entry.
fn parts(entry: &[u8]) -> Option<impl Iterator<Item = &[u8]>> {
    let [units, registry, _] = regions(entry)?;
    Some(std::iter::once(units).chain((!registry.is_empty()).then_some(registry)))
}

struct Payload {
    entry: Vec<u8>,
    symbols: HashSet<String>,
}

pub struct Specializations {
    payload: Arc<Payload>,
    publish: bool,
}

impl Specializations {
    fn new(entry: Vec<u8>, publish: bool) -> Option<Self> {
        let mut symbols = HashSet::new();
        for part in parts(&entry)? {
            add_symbols(part, &mut symbols)?;
        }
        (!symbols.is_empty()).then_some(Self {
            payload: Arc::new(Payload { entry, symbols }),
            publish,
        })
    }

    pub(super) fn symbols(&self) -> &HashSet<String> {
        &self.payload.symbols
    }

    /// All objects, with the headers of their archives, and the names of
    /// the definitions that led to them.
    pub(super) fn bytes(&self) -> &[u8] {
        &self.payload.entry[HEADER_LEN..]
    }

    pub(super) fn objects(&self) -> Vec<&[u8]> {
        // `new` unpacked the same bytes.
        parts(&self.payload.entry)
            .into_iter()
            .flatten()
            .flat_map(|part| flib::unpack_objects(part).unwrap_or_default())
            .collect()
    }

    pub(super) fn remember_lowering(&self, inputs: [u8; 32], selection: Selection) {
        let (graph, payload) = self.revisions();
        *LAST_LOWERING.lock().expect("specialization cache poisoned") = Some(Lowering {
            graph,
            inputs,
            payload,
            selection,
        });
    }

    /// The validated dependency graph and specialization payload identities.
    pub(super) fn revisions(&self) -> ([u8; 32], [u8; 32]) {
        let graph = self.payload.entry[..32]
            .try_into()
            .expect("dependency graph key");
        let payload = self.payload.entry[DIGEST]
            .try_into()
            .expect("specializations digest");
        (graph, payload)
    }

    pub(super) fn reused(&self) -> bool {
        !self.publish
    }

    pub(super) fn publish_demand(&mut self, output: &Path, timings: &mut Timings) {
        if self.publish
            && crate::artifact_cache::early_root_split()
            && self.payload.entry.len() as u64 <= MAX_RETAINED_DEMAND_BYTES
        {
            remember(&self.payload, None);
        }
        self.publish(&demand_path(output), timings);
    }

    /// Removes the kept object, so that the next build makes a new one.
    pub(super) fn discard(&mut self, output: &Path) {
        let _ = std::fs::remove_file(cache_path(output));
        self.publish = false;
    }

    pub(super) fn publish(&mut self, output: &Path, timings: &mut Timings) {
        if self.publish {
            timings.time("dependency specialization cache write", || {
                // A linked executable remains usable if its disposable cache
                // cannot be written.
                let _ = flib::write_cache(&cache_path(output), &self.payload.entry);
            });
            self.publish = false;
        }
    }
}
