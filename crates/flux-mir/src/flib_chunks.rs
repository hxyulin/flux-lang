//! Independently decodable groups of imported function records.

use super::storage::{DeferredBytes, DeferredSpan};
use super::{decode_function_body, decode_map_key, encode_stripped_body};
use crate::{Body, FileMir};
use flux_hir::flib::{Decode, Decoder, Encode, EncodedRecordGroup, Encoder, Error, IdMap};
use flux_hir::{Function, FunctionId, ItemTree};
use flux_ty::{Signatures, Ty};
use rustc_hash::FxHashSet;
use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

const MIN_ROWS_PER_WORKER: usize = 512;
// Managed consumers benefit from skipping groups even when eager decoding
// would be too small to split across workers.
pub(crate) const MIN_INDEXED_FUNCTIONS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GroupSize {
    Standard,
    Small,
}

impl GroupSize {
    pub(super) fn for_encoding() -> Self {
        if std::env::var_os("FLUX_EXPERIMENT_SMALL_MIR_CHUNKS").is_some() {
            Self::Small
        } else {
            Self::Standard
        }
    }

    fn rows(self) -> usize {
        match self {
            Self::Standard => 64,
            Self::Small => 16,
        }
    }

    pub(super) fn header(self) -> u32 {
        match self {
            Self::Standard => u32::MAX - 1,
            Self::Small => u32::MAX - 2,
        }
    }

    pub(super) fn from_header(header: u32) -> Option<Self> {
        [Self::Standard, Self::Small]
            .into_iter()
            .find(|size| size.header() == header)
    }
}

/// Positions of the function groups in a successfully encoded MIR section.
pub struct EncodedFunctionGroups {
    size: GroupSize,
    functions: Vec<FunctionId>,
    groups: Vec<EncodedRecordGroup>,
    reused: usize,
    pub(super) tail: Option<EncodedTail>,
    pub(super) reused_tail: bool,
}

pub(super) enum EncodedTail {
    Serial(EncodedRecordGroup),
    Indexed {
        closures: super::closures::EncodedGroups,
        constants: EncodedRecordGroup,
    },
}

impl EncodedFunctionGroups {
    pub fn group_counts(&self) -> (usize, usize) {
        (self.reused, self.groups.len())
    }

    /// Whether constant records were copied from the previous MIR section.
    pub fn reused_tail(&self) -> bool {
        self.reused_tail
    }

    /// Reports the reused and total number of independently encoded closure groups.
    pub fn closure_group_counts(&self) -> Option<(usize, usize)> {
        match self.tail.as_ref()? {
            EncodedTail::Indexed { closures, .. } => Some(closures.counts()),
            EncodedTail::Serial(_) => None,
        }
    }
}

/// A prior encoding with the same item mappings and MIR bodies, except for
/// the listed functions. Functions whose source ranges moved must be listed.
pub struct FunctionGroupReuse<'a> {
    pub bytes: &'a [u8],
    pub groups: &'a EncodedFunctionGroups,
    pub changed: &'a BTreeSet<FunctionId>,
    /// If present, the constants and discriminants match. Only closures
    /// owned by these functions can have changed.
    pub changed_closures: Option<&'a BTreeSet<FunctionId>>,
}

pub(super) struct GroupRecording<'a> {
    pub previous: Option<FunctionGroupReuse<'a>>,
    pub encoded: Option<EncodedFunctionGroups>,
}

pub(super) fn encode(
    bodies: &[(FunctionId, &Body)],
    size: GroupSize,
    e: &mut Encoder,
    recording: Option<&mut GroupRecording<'_>>,
) -> Result<(), Error> {
    let ids = || bodies.iter().map(|&(id, _)| id);
    let Some(recording) = recording else {
        let group = |index: usize| {
            let start = index * size.rows();
            &bodies[start..bodies.len().min(start + size.rows())]
        };
        return e.independent_groups(
            bodies.len().div_ceil(size.rows()),
            flux_hir::workers::limit().get(),
            |index, e| group(index)[0].0.encode(e),
            |index, record| encode_rows(group(index), record),
        );
    };
    let previous = recording.previous.as_ref().filter(|previous| {
        previous.groups.size == size && ids().eq(previous.groups.functions.iter().copied())
    });
    let mut groups = Vec::new();
    let mut reused = 0;
    for (index, group) in bodies.chunks(size.rows()).enumerate() {
        group[0].0.encode(e)?;
        if let Some(previous) =
            previous.filter(|previous| group.iter().all(|(id, _)| !previous.changed.contains(id)))
        {
            groups.push(e.copy_record_group(previous.bytes, &previous.groups.groups[index])?);
            reused += 1;
        } else {
            groups.push(e.record_group(|record| encode_rows(group, record))?);
        }
    }
    recording.encoded = Some(EncodedFunctionGroups {
        size,
        functions: ids().collect(),
        groups,
        reused,
        tail: None,
        reused_tail: false,
    });
    Ok(())
}

fn encode_rows(group: &[(FunctionId, &Body)], record: &mut Encoder) -> Result<(), Error> {
    for &(id, body) in group {
        id.encode(record)?;
        encode_stripped_body(body, record)?;
    }
    Ok(())
}

struct Chunk<'a> {
    first: FunctionId,
    count: usize,
    bytes: &'a [u8],
}

type FunctionRows = Vec<(FunctionId, Body)>;

/// The checked bytes and item order of a package-managed dependency.
pub struct DeferredFunctionSource<'a> {
    pub bytes: DeferredBytes,
    pub section_end: usize,
    pub functions: &'a [u32],
    pub defer_closures: bool,
}

#[derive(Default, Debug)]
pub struct DeferredFunctions {
    archives: Vec<Arc<DeferredArchive>>,
    locations: rustc_hash::FxHashMap<FunctionId, (usize, usize)>,
    pub(crate) closures: super::closures::DeferredClosures,
    pub(crate) validation: Option<Arc<crate::imported::ValidationContext>>,
    pub(crate) builtin_prefix: Option<super::BuiltinPrefix>,
    /// This file's own functions, if it is a staged built-in suite.
    pub(crate) staged: Option<Arc<super::StagedFunctions>>,
    /// The same functions with the small ones inlined into them, for code
    /// generation without optimization.
    pub(crate) staged_inlined: Option<Arc<super::StagedFunctions>>,
}

#[derive(Debug)]
struct DeferredArchive {
    bytes: DeferredBytes,
    ids: IdMap,
    budget: flux_hir::flib::AllocationBudget,
    group_size: usize,
    functions: Vec<FunctionId>,
    chunks: Vec<DeferredChunk>,
}

#[derive(Debug, Clone)]
struct DeferredChunk {
    payload: DeferredSpan,
    result: OnceLock<Result<FunctionRows, Error>>,
}

impl DeferredFunctions {
    pub(crate) fn fork_imports(
        &self,
        budget: &mut impl FnMut(&flux_hir::flib::AllocationBudget) -> flux_hir::flib::AllocationBudget,
    ) -> Self {
        Self {
            archives: self
                .archives
                .iter()
                .map(|archive| {
                    Arc::new(DeferredArchive {
                        bytes: archive.bytes.clone(),
                        ids: archive.ids.clone(),
                        budget: budget(&archive.budget),
                        group_size: archive.group_size,
                        functions: archive.functions.clone(),
                        chunks: archive.chunks.clone(),
                    })
                })
                .collect(),
            locations: self.locations.clone(),
            closures: self.closures.fork_imports(budget),
            ..Self::default()
        }
    }

    /// Shares lazy bodies with another consumer of the same imported IDs.
    pub(crate) fn share_checked(&self) -> Self {
        Self {
            archives: self.archives.clone(),
            locations: self.locations.clone(),
            closures: self.closures.clone(),
            validation: self.validation.clone(),
            builtin_prefix: self.builtin_prefix.clone(),
            staged: self.staged.clone(),
            staged_inlined: self.staged_inlined.clone(),
        }
    }

    /// The number of decoded and indexed chunks in this compilation.
    pub fn chunk_counts(&self) -> (usize, usize) {
        self.archives
            .iter()
            .flat_map(|archive| &archive.chunks)
            .fold((0, 0), |(decoded, total), chunk| {
                (
                    decoded + usize::from(chunk.result.get().is_some()),
                    total + 1,
                )
            })
    }

    /// Whether a single imported crate's function table stayed entirely lazy.
    /// Decoding indexes the whole table or eagerly loads it. Declarations
    /// without a body have no location, so use the first indexed definition.
    pub fn archive_unread(&self, functions: &[u32]) -> bool {
        let Some(&(archive, _)) = functions
            .iter()
            .find_map(|&id| self.locations.get(&FunctionId::from_raw(id)))
        else {
            return false;
        };
        self.archives[archive]
            .chunks
            .iter()
            .all(|chunk| chunk.result.get().is_none())
    }

    /// Selects one function from each unmaterialized group in a caller's
    /// work queue. Decoding the representative also prepares its neighbors.
    pub fn queued_groups(
        &self,
        functions: impl Iterator<Item = FunctionId>,
        limit: usize,
    ) -> Vec<FunctionId> {
        let mut seen = FxHashSet::default();
        functions
            .filter(|id| {
                let Some(&(archive, ordinal)) = self.locations.get(id) else {
                    return false;
                };
                let records = &self.archives[archive];
                let group = ordinal / records.group_size;
                records.chunks[group].result.get().is_none() && seen.insert((archive, group))
            })
            .take(limit)
            .collect()
    }

    pub(crate) fn contains(&self, id: FunctionId) -> bool {
        self.locations.contains_key(&id)
    }

    pub(super) fn functions(&self) -> impl Iterator<Item = FunctionId> + '_ {
        self.locations.keys().copied()
    }

    /// Adds the archives of a newly decoded table, which names no suite.
    pub(super) fn append(&mut self, other: Self) {
        let offset = self.archives.len();
        self.archives.extend(other.archives);
        self.locations.extend(
            (other.locations.into_iter())
                .map(|(id, (archive, ordinal))| (id, (archive + offset, ordinal))),
        );
        self.closures.extend(&other.closures);
    }

    pub(crate) fn error(&self) -> Option<&Error> {
        self.archives
            .iter()
            .flat_map(|archive| &archive.chunks)
            .find_map(|chunk| chunk.result.get()?.as_ref().err())
    }

    pub(crate) fn cached(&self, id: FunctionId) -> Option<&Body> {
        let &(archive, ordinal) = self.locations.get(&id)?;
        let archive = &self.archives[archive];
        let chunk = &archive.chunks[ordinal / archive.group_size];
        let rows = chunk.result.get()?.as_ref().ok()?;
        Some(&rows[ordinal % archive.group_size].1)
    }

    pub(crate) fn get<'a>(
        &'a self,
        mir: &FileMir,
        items: &ItemTree,
        sigs: &Signatures,
        id: FunctionId,
    ) -> Result<Option<&'a Body>, Error> {
        let Some(&(archive, ordinal)) = self.locations.get(&id) else {
            return Ok(None);
        };
        let archive = &self.archives[archive];
        let size = archive.group_size;
        let group = ordinal / size;
        let chunk = &archive.chunks[group];
        let start = group * size;
        let expected = &archive.functions[start..(start + size).min(archive.functions.len())];
        let rows = chunk
            .result
            .get_or_init(|| {
                let (items, sigs) = self
                    .validation
                    .as_ref()
                    .map_or((items, sigs), |context| (&*context.items, &*context.sigs));
                let mut ids = archive.ids.clone();
                let mut rows = Vec::with_capacity(expected.len());
                let cx = Context {
                    items,
                    sigs,
                    budget: archive.budget.clone(),
                    check_types: true,
                };
                let _fields = flux_solve::remember_field_types(sigs);
                let _queries = flux_solve::remember_solver_queries(items, sigs);
                let mut closure_types = Vec::new();
                let bytes = archive.bytes.read(&chunk.payload)?;
                cx.decode(
                    &[Chunk {
                        first: expected[0],
                        count: expected.len(),
                        bytes: &bytes,
                    }],
                    &mut ids,
                    &mut FxHashSet::default(),
                    |id, body| {
                        if id != expected[rows.len()] {
                            return Err(Error::new("MIR chunk does not match its function index"));
                        }
                        if mir.panic_strategy == crate::PanicStrategy::Abort && body.has_unwind() {
                            return Err(Error::new("exceptional MIR requires panic=unwind"));
                        }
                        closure_types.extend(body.locals.values().map(|local| local.ty));
                        rows.push((id, body));
                        Ok(())
                    },
                )?;
                mir.validate_imported_closure_types(&ids, closure_types)?;
                Ok(rows)
            })
            .as_ref()
            .map_err(Clone::clone)?;
        Ok(Some(&rows[ordinal % size].1))
    }
}

struct Context<'a> {
    items: &'a ItemTree,
    sigs: &'a Signatures,
    budget: flux_hir::flib::AllocationBudget,
    check_types: bool,
}

impl Context<'_> {
    fn decode(
        &self,
        chunks: &[Chunk<'_>],
        ids: &mut IdMap,
        validated_types: &mut FxHashSet<(Ty, u32)>,
        mut emit: impl FnMut(FunctionId, Body) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut previous = None;
        for chunk in chunks {
            let mut d = Decoder::with_ids(chunk.bytes, std::mem::take(ids))
                .with_allocation_budget(self.budget.clone());
            for index in 0..chunk.count {
                let id = decode_map_key::<Function>(&mut d)?;
                if (index == 0 && id != chunk.first)
                    || previous.is_some_and(|previous| previous >= id)
                {
                    return Err(Error::new("invalid MIR chunk function order"));
                }
                let body = decode_function_body(
                    &mut d,
                    self.items,
                    self.sigs,
                    id,
                    self.check_types,
                    validated_types,
                )?;
                emit(id, body)?;
                previous = Some(id);
            }
            d.finish()?;
            *ids = d.ids;
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn decode_into(
    mir: &mut FileMir,
    d: &mut Decoder<'_>,
    items: &ItemTree,
    sigs: &Signatures,
    count: usize,
    size: GroupSize,
    workers: usize,
    validated_types: &mut FxHashSet<(Ty, u32)>,
    source: Option<&DeferredFunctionSource<'_>>,
) -> Result<(), Error> {
    let group_size = size.rows();
    let mut chunks: Vec<Chunk<'_>> = Vec::with_capacity(count.div_ceil(group_size));
    let mut spans = Vec::new();
    for start in (0..count).step_by(group_size) {
        let first = decode_map_key::<Function>(d)?;
        if chunks.last().is_some_and(|chunk| chunk.first >= first) {
            return Err(Error::new("invalid MIR chunk index order"));
        }
        let size = u32::decode(d)? as usize;
        let remaining = d.remaining();
        let bytes = d.read(size)?;
        if let Some(source) = source {
            let start = source
                .section_end
                .checked_sub(remaining)
                .ok_or(Error::new("invalid MIR section bounds"))?;
            let end = start
                .checked_add(size)
                .filter(|&end| end <= source.bytes.len())
                .ok_or(Error::new("invalid MIR chunk bounds"))?;
            spans.push(source.bytes.span(start..end, bytes));
        }
        chunks.push(Chunk {
            first,
            count: (count - start).min(group_size),
            bytes,
        });
    }
    let cx = Context {
        items,
        sigs,
        budget: d.share_allocation_budget(),
        check_types: !d.mir_typing_staged(),
    };
    if let Some(source) = source {
        let functions: Vec<_> = source
            .functions
            .iter()
            .copied()
            .map(FunctionId::from_raw)
            .filter(|&id| items.functions.get(id).is_some_and(|def| def.has_body))
            .collect();
        if functions.len() == count
            && chunks
                .iter()
                .zip(functions.chunks(group_size))
                .all(|(chunk, expected)| chunk.first == expected[0])
        {
            let archive = mir.deferred_functions.archives.len();
            for (ordinal, &id) in functions.iter().enumerate() {
                if mir.bodies.contains(id)
                    || mir
                        .deferred_functions
                        .locations
                        .insert(id, (archive, ordinal))
                        .is_some()
                {
                    return Err(Error::new("duplicate imported MIR body"));
                }
            }
            mir.deferred_functions
                .archives
                .push(Arc::new(DeferredArchive {
                    bytes: source.bytes.clone(),
                    ids: d.ids.clone(),
                    budget: cx.budget,
                    group_size,
                    functions,
                    chunks: spans
                        .into_iter()
                        .map(|payload| DeferredChunk {
                            payload,
                            result: OnceLock::new(),
                        })
                        .collect(),
                }));
            return Ok(());
        }
    }
    let mut previous = None;
    let mut append = |id, body| {
        if previous.is_some_and(|previous| previous >= id) || mir.bodies.get(id).is_some() {
            return Err(Error::new("duplicate or unordered imported MIR body"));
        }
        mir.bodies.insert(id, body);
        previous = Some(id);
        Ok(())
    };
    let workers = workers.min(count / MIN_ROWS_PER_WORKER);
    if workers <= 1 {
        return cx.decode(&chunks, &mut d.ids, validated_types, append);
    }
    std::thread::scope(|scope| {
        let mut pending = Vec::new();
        let cx = &cx;
        let ids = &d.ids;
        for group in chunks.chunks(chunks.len().div_ceil(workers)) {
            let worker = std::thread::Builder::new()
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, move || {
                    let _fields = flux_solve::remember_field_types(sigs);
                    let _queries = flux_solve::remember_solver_queries(items, sigs);
                    let mut rows = FunctionRows::new();
                    let mut ids = ids.clone();
                    cx.decode(group, &mut ids, &mut FxHashSet::default(), |id, body| {
                        rows.push((id, body));
                        Ok(())
                    })?;
                    Ok::<_, Error>(rows)
                })
                .map_err(|_| Error::new("cannot start MIR import worker"))?;
            pending.push(worker);
        }
        let joined: Vec<_> = pending.into_iter().map(|worker| worker.join()).collect();
        for result in joined {
            for (id, body) in result.map_err(|_| Error::new("MIR import worker panicked"))?? {
                append(id, body)?;
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::imported::{FunctionSummary, ImportedFunctionSummaries, ImportedMir};
    use std::fmt::Write;

    #[test]
    fn indexed_function_rows_match_serial_metadata() {
        check_indexed_function_rows(2 * MIN_ROWS_PER_WORKER + 1, GroupSize::Standard);
    }

    #[test]
    fn indexed_function_rows_support_archives_below_parallel_cutoff() {
        check_indexed_function_rows(MIN_INDEXED_FUNCTIONS, GroupSize::Standard);
    }

    #[test]
    fn small_function_groups_match_serial_metadata() {
        check_indexed_function_rows(MIN_INDEXED_FUNCTIONS, GroupSize::Small);
    }

    #[test]
    fn reused_function_groups_match_a_full_encoding_after_moving_spans() {
        let rows = GroupSize::for_encoding().rows();
        let mut source = String::from(
            "fn main() { let multiplier = 2; let scale = |x: u32| x * multiplier; let _ = scale(3); }",
        );
        for index in 0..(2 * rows).max(MIN_INDEXED_FUNCTIONS) {
            writeln!(&mut source, "fn f_{index}(x: u32) -> u32 {{ x + {index} }}").unwrap();
        }
        let (_, _, hir) = flux_hir::lower_text("group-edit.rs", &source);
        let typed = crate::check_file(&hir);
        let mut mir = crate::build_file(&hir, &typed);
        let mut ids = IdMap::default();
        let functions: Vec<_> = mir
            .bodies
            .iter()
            .filter(|(id, _)| hir.is_program(*id))
            .map(|(id, _)| {
                ids.mark_owned(flux_hir::flib::IdKind::Function, id.into_raw());
                id
            })
            .collect();
        let mut old = Encoder::with_ids(ids.clone());
        let groups = mir
            .encode_crate_flib_reusing(&mut old, &hir.items, &typed.sigs, None)
            .unwrap()
            .unwrap();
        let total = functions.len().div_ceil(rows);
        assert_eq!(groups.group_counts(), (0, total));
        let old = old.into_bytes();

        let changed = BTreeSet::from([functions[rows]]);
        for function in &changed {
            mir.bodies
                .get_mut(*function)
                .unwrap()
                .relocate_source_ranges(&|range| {
                    Some(flux_syntax::TextRange::new(
                        range.start() + 1,
                        range.end() + 1,
                    ))
                })
                .unwrap();
        }
        let mut fresh = Encoder::with_ids(ids.clone());
        mir.encode_crate_flib(&mut fresh, true, &hir.items, &typed.sigs)
            .unwrap();
        let mut reused = Encoder::with_ids(ids.clone());
        let previous = |changed_closures| FunctionGroupReuse {
            bytes: &old,
            groups: &groups,
            changed: &changed,
            changed_closures,
        };
        let unchanged_closures = BTreeSet::new();
        let reused_groups = mir
            .encode_crate_flib_reusing(
                &mut reused,
                &hir.items,
                &typed.sigs,
                Some(previous(Some(&unchanged_closures))),
            )
            .unwrap()
            .unwrap();
        assert_eq!(reused_groups.group_counts(), (total - 1, total));
        assert!(reused_groups.reused_tail());
        let fresh = fresh.into_bytes();
        assert_ne!(fresh, old);
        assert_eq!(reused.into_bytes(), fresh);

        let (_, closure) = mir
            .closures
            .iter_mut()
            .find(|((id, _), _)| {
                matches!(id.owner, flux_ty::ClosureOwner::Function(id) if hir.is_program(id))
            })
            .expect("the fixture has an owned closure");
        closure
            .relocate_source_ranges(&|range| {
                Some(flux_syntax::TextRange::new(
                    range.start() + 1,
                    range.end() + 1,
                ))
            })
            .unwrap();
        let mut encoded = Encoder::with_ids(ids.clone());
        mir.encode_crate_flib(&mut encoded, true, &hir.items, &typed.sigs)
            .unwrap();
        let encoded = encoded.into_bytes();
        assert_ne!(encoded, fresh);
        let mut reused = Encoder::with_ids(ids);
        let groups = mir
            .encode_crate_flib_reusing(&mut reused, &hir.items, &typed.sigs, Some(previous(None)))
            .unwrap()
            .unwrap();
        assert!(!groups.reused_tail());
        assert_eq!(reused.into_bytes(), encoded);
    }

    fn check_indexed_function_rows(generated: usize, size: GroupSize) {
        let mut source = String::from(
            "trait Object { fn method(&self); } struct Unit; impl Object for Unit { fn method(&self) {} }\
             fn object(x: &Unit) -> &dyn Object { x }\
             fn main() {} fn leaf(x: u32) -> u32 { x } fn promoted() {} async fn future() -> u32 { 3 }",
        );
        for index in 0..generated {
            writeln!(
                &mut source,
                "fn body_{index}(x: u32) -> u32 {{ leaf(x) + {index} }}"
            )
            .unwrap();
        }
        let (_, _, hir) = flux_hir::lower_text("indexed-rows.rs", &source);
        let typed = crate::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let mut mir = crate::build_file(&hir, &typed);
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);

        let mut ids = IdMap::default();
        let mut functions = Vec::new();
        for (id, _) in mir.bodies.iter().filter(|(id, _)| hir.is_program(*id)) {
            ids.mark_owned(flux_hir::flib::IdKind::Function, id.into_raw());
            functions.push(id.into_raw());
        }
        let owned = |name| {
            functions
                .iter()
                .copied()
                .map(FunctionId::from_raw)
                .find(|&id| hir.items.functions[id].name.as_str() == name)
                .unwrap()
        };
        let signature = &typed.sigs.fns[owned("object")];
        let pointee = |ty: Ty| match ty.kind() {
            flux_ty::TyKind::Ref(_, pointee) => pointee,
            _ => panic!("the fixture uses references"),
        };
        let vtable = crate::eval::Value::DynPointer {
            pointer: Arc::new(crate::eval::Value::Aggregate(Default::default())),
            concrete: pointee(signature.params[0]),
            object: pointee(signature.ret),
            mutable: flux_ty::Mutability::Not,
        };
        mir.bodies.get_mut(owned("main")).unwrap().promoted.extend([
            crate::eval::Value::Function(flux_ty::Instance {
                function: owned("promoted"),
                args: &[],
            }),
            vtable,
        ]);
        let mut summary = Encoder::with_ids(ids.clone());
        FunctionSummary::collect(&mir, &hir.items, &functions)
            .unwrap()
            .encode(&mut summary)
            .unwrap();
        let summary = summary.into_bytes();
        let mut plain = Encoder::with_ids(ids.clone());
        mir.encode_flib(&mut plain).unwrap();
        let expected = plain.into_bytes();
        let mut indexed = Encoder::with_ids(ids.clone());
        mir.encode_flib_records(&mut indexed, Some(size), None, None)
            .unwrap();
        let bytes = indexed.into_bytes();
        let mut header = Decoder::new(&bytes);
        assert_eq!(u32::decode(&mut header), Ok(size.header()));
        let _ = crate::PanicStrategy::decode(&mut header).unwrap();
        let count = header.length().unwrap();
        assert_eq!(count, functions.len());
        let index_offset = bytes.len() - header.remaining();

        for workers in [1, 4] {
            let mut decoded = FileMir::default();
            let mut reader = Decoder::with_ids(&bytes, ids.clone());
            decoded
                .decode_flib_with_workers(&mut reader, &hir.items, &typed.sigs, workers)
                .unwrap();
            reader.finish().unwrap();
            let mut output = Encoder::with_ids(ids.clone());
            decoded.encode_flib(&mut output).unwrap();
            assert_eq!(output.into_bytes(), expected);

            let mut facts = Decoder::with_ids(&summary, ids.clone());
            let facts =
                FunctionSummary::decode(&mut facts, &hir.items, &decoded, &typed.sigs, &functions)
                    .unwrap();
            let mut summaries = ImportedFunctionSummaries::default();
            summaries.append(Some(facts), &functions);
            let eager = ImportedMir::new(decoded, hir.items.counts()).unwrap();
            let roots = eager.required_functions(&hir.items, &typed.sigs).functions;
            assert!(roots.contains(&owned("leaf")));
            assert!(roots.contains(&owned("promoted")));
            assert!(roots.contains(&owned("method")));
            let coroutines = eager.coroutine_owners(&hir.items);
            assert!(coroutines.contains(&flux_ty::ClosureOwner::Function(owned("future"))));
            let mut indexed = eager.with_function_summaries(summaries);
            indexed.pin_validation(Arc::new(hir.items.clone()), Arc::new(typed.sigs.clone()));
            assert_eq!(
                indexed
                    .required_functions(&hir.items, &typed.sigs)
                    .functions,
                roots
            );
            assert_eq!(indexed.coroutine_owners(&hir.items), coroutines);
        }

        let load_deferred = |bytes: Vec<u8>| {
            let bytes = Arc::new(bytes);
            let mut mir = FileMir::default();
            let mut reader = Decoder::with_ids(&bytes, ids.clone());
            mir.decode_flib_for_import(
                &mut reader,
                &hir.items,
                &typed.sigs,
                4,
                Some(DeferredFunctionSource {
                    bytes: bytes.clone().into(),
                    section_end: bytes.len(),
                    defer_closures: false,
                    functions: &functions,
                }),
            )
            .unwrap();
            reader.finish().unwrap();
            mir
        };
        let deferred = load_deferred(bytes.clone());
        assert!(!mir.deferred_functions.archive_unread(&functions));
        assert!(!deferred.deferred_functions.archive_unread(&[]));
        assert!(deferred.deferred_functions.archive_unread(&functions));
        assert_eq!(
            deferred.deferred_functions.chunk_counts(),
            (0, count.div_ceil(size.rows()))
        );
        let last = FunctionId::from_raw(*functions.last().unwrap());
        let first = FunctionId::from_raw(functions[0]);
        let queued = [last, last, first];
        assert_eq!(
            deferred
                .deferred_functions
                .queued_groups(queued.into_iter(), 1),
            [last]
        );
        assert_eq!(
            deferred
                .deferred_functions
                .queued_groups(queued.into_iter(), 2),
            [last, first]
        );
        let body = deferred
            .function_body(&hir.items, &typed.sigs, last)
            .unwrap()
            .unwrap();
        assert_eq!(body.owner, Some(last));
        assert_eq!(deferred.deferred_functions.chunk_counts().0, 1);
        assert!(!deferred.deferred_functions.archive_unread(&functions));
        assert_eq!(
            deferred
                .deferred_functions
                .queued_groups(queued.into_iter(), 2),
            [first]
        );
        let again = deferred
            .function_body(&hir.items, &typed.sigs, last)
            .unwrap()
            .unwrap();
        assert!(std::ptr::eq(body, again));
        assert_eq!(deferred.deferred_functions.chunk_counts().0, 1);

        let mut shared =
            ImportedMir::new(load_deferred(bytes.clone()), hir.items.counts()).unwrap();
        shared.pin_validation(Arc::new(hir.items.clone()), Arc::new(typed.sigs.clone()));
        // A shared archive validates its first access using its own graph,
        // independently of the tables supplied by a consumer.
        let body = shared
            .function(&ItemTree::default(), &Signatures::default(), last)
            .unwrap()
            .unwrap();
        assert_eq!(body.owner, Some(last));

        // Neither the facts nor the functions they require read a record.
        let deferred = load_deferred(bytes.clone());
        let mut facts = Decoder::with_ids(&summary, ids.clone());
        let facts =
            FunctionSummary::decode(&mut facts, &hir.items, &deferred, &typed.sigs, &functions)
                .unwrap();
        let mut summaries = ImportedFunctionSummaries::default();
        summaries.append(Some(facts), &functions);
        let mut unread = ImportedMir::new(deferred, hir.items.counts())
            .unwrap()
            .with_function_summaries(summaries);
        unread.pin_validation(Arc::new(hir.items.clone()), Arc::new(typed.sigs.clone()));
        let roots = unread.required_functions(&hir.items, &typed.sigs).functions;
        for name in ["leaf", "promoted", "method"] {
            assert!(roots.contains(&owned(name)), "{name}");
        }
        assert!(
            unread
                .coroutine_owners(&hir.items)
                .contains(&flux_ty::ClosureOwner::Function(owned("future")))
        );
        assert!(unread.mir().deferred_functions.archive_unread(&functions));

        // A pair whose second type has no vtable is not a trait object.
        let mut invalid = Encoder::with_ids(ids.clone());
        Vec::<FunctionId>::new().encode(&mut invalid).unwrap();
        vec![(Ty::UNIT, Ty::UNIT)].encode(&mut invalid).unwrap();
        Vec::<FunctionId>::new().encode(&mut invalid).unwrap();
        let invalid = invalid.into_bytes();
        let mut facts = Decoder::with_ids(&invalid, ids.clone());
        assert!(
            FunctionSummary::decode(
                &mut facts,
                &hir.items,
                unread.mir(),
                &typed.sigs,
                &functions
            )
            .is_err()
        );

        let mut damaged_payload = bytes.clone();
        let first = u32::from_le_bytes(bytes[index_offset..index_offset + 4].try_into().unwrap());
        damaged_payload[index_offset + 8..index_offset + 12]
            .copy_from_slice(&(first + 1).to_le_bytes());
        let deferred = load_deferred(damaged_payload);
        assert_eq!(deferred.deferred_functions.chunk_counts().0, 0);
        assert!(
            deferred
                .function_body(&hir.items, &typed.sigs, FunctionId::from_raw(first))
                .is_err()
        );
        assert_eq!(
            deferred.deferred_error(),
            Some(&Error::new("invalid MIR chunk function order"))
        );

        let mut corrupt = bytes;
        let key = u32::from_le_bytes(corrupt[index_offset..index_offset + 4].try_into().unwrap());
        corrupt[index_offset..index_offset + 4].copy_from_slice(&(key + 1).to_le_bytes());
        let mut reader = Decoder::with_ids(&corrupt, ids);
        let result =
            FileMir::default().decode_flib_with_workers(&mut reader, &hir.items, &typed.sigs, 4);
        assert_eq!(result, Err(Error::new("invalid MIR chunk function order")));
    }
}
