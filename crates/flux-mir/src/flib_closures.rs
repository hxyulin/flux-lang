//! Independently decoded closure MIR groups for large crate archives.

use super::storage::{DeferredBytes, DeferredSpan};
use super::{
    ClosureRow, DeferredFunctionSource, encode_stripped_body, validate_closure_body,
    validate_vtable,
};
use crate::imported::ValidationContext;
use crate::mono::{ValueReference, visit_value_references};
use crate::{Body, FileMir};
use flux_hir::flib::{
    AllocationBudget, Decode, Decoder, Encode, EncodedRecordGroup, Encoder, Error, IdKind, IdMap,
};
use flux_hir::{FunctionId, ItemTree};
use flux_ty::{ClosureId, ClosureKind, ClosureOwner, Signatures, Ty};
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

pub(super) const HEADER: u32 = u32::MAX;
pub(super) const INDEXED_HEADER: u32 = u32::MAX - 1;
pub(super) const MIN_INDEXED_CLOSURES: usize = 128;
// A consumer of one async function decodes the groups of its closures.
const GROUP_SIZE: usize = 32;

type Key = (ClosureId, ClosureKind);
pub(super) type ClosureRef<'a> = (&'a Key, &'a Body);

pub(super) struct EncodedGroups {
    indexed: bool,
    keys: Vec<Key>,
    groups: Vec<EncodedRecordGroup>,
    reused: usize,
}

impl EncodedGroups {
    pub(super) fn counts(&self) -> (usize, usize) {
        (self.reused, self.groups.len())
    }
}

pub(super) struct Reuse<'a> {
    pub bytes: &'a [u8],
    pub encoded: &'a EncodedGroups,
    pub changed: &'a BTreeSet<FunctionId>,
}

#[derive(Default)]
pub(super) struct Recording<'a> {
    pub previous: Option<Reuse<'a>>,
    pub encoded: Option<EncodedGroups>,
}

pub(super) fn encode(
    e: &mut Encoder,
    rows: &[ClosureRef<'_>],
    recording: Option<&mut Recording<'_>>,
    items: Option<&ItemTree>,
) -> Result<(), Error> {
    let indexed = items.is_some();
    (if indexed { INDEXED_HEADER } else { HEADER }).encode(e)?;
    rows.len().encode(e)?;
    let encode_group = |group: &[ClosureRef<'_>], record: &mut Encoder| {
        if let Some(items) = items {
            for (key, _) in group {
                key.encode(record)?;
            }
            Summary::collect(items, group.iter().copied()).encode(record)?;
        }
        for (key, body) in group {
            if !indexed {
                key.encode(record)?;
            }
            encode_stripped_body(body, record)?;
        }
        Ok(())
    };
    let Some(recording) = recording else {
        return e.independent_groups(
            rows.len().div_ceil(GROUP_SIZE),
            flux_hir::workers::limit().get(),
            |_, _| Ok(()),
            |index, record| {
                let start = index * GROUP_SIZE;
                encode_group(&rows[start..rows.len().min(start + GROUP_SIZE)], record)
            },
        );
    };
    let keys = || rows.iter().map(|&(key, _)| *key);
    let previous = recording.previous.as_ref().filter(|previous| {
        indexed == previous.encoded.indexed && keys().eq(previous.encoded.keys.iter().copied())
    });
    let mut groups = Vec::new();
    let mut reused = 0;
    for (index, group) in rows.chunks(GROUP_SIZE).enumerate() {
        if let Some(previous) = previous.filter(|previous| {
            group.iter().all(|(key, _)| {
                !matches!(key.0.owner, ClosureOwner::Function(owner) if previous.changed.contains(&owner))
            })
        }) {
            groups.push(e.copy_record_group(previous.bytes, &previous.encoded.groups[index])?);
            reused += 1;
        } else {
            groups.push(e.record_group(|record| encode_group(group, record))?);
        }
    }
    recording.encoded = Some(EncodedGroups {
        indexed,
        keys: keys().collect(),
        groups,
        reused,
    });
    Ok(())
}

pub(super) fn decode(
    mir: &mut FileMir,
    d: &mut Decoder<'_>,
    items: &ItemTree,
    sigs: &Signatures,
    workers: usize,
) -> Result<(), Error> {
    let count = d.length()?;
    if count < MIN_INDEXED_CLOSURES {
        return Err(Error::new("invalid indexed closure count"));
    }
    let groups = (0..count)
        .step_by(GROUP_SIZE)
        .map(|start| Ok((d.blob()?, (count - start).min(GROUP_SIZE))))
        .collect::<Result<Vec<_>, Error>>()?;
    let budget = d.share_allocation_budget();
    let check_types = !d.mir_typing_staged();
    let ids = &d.ids;
    let decode = |groups: &[(&[u8], usize)]| {
        let _fields = flux_solve::remember_field_types(sigs);
        let _queries = flux_solve::remember_solver_queries(items, sigs);
        let mut types = rustc_hash::FxHashSet::default();
        let mut rows = Vec::new();
        let result = (|| {
            for &(bytes, count) in groups {
                let mut part =
                    Decoder::with_ids(bytes, ids.clone()).with_allocation_budget(budget.clone());
                for _ in 0..count {
                    let key = <(flux_ty::ClosureId, flux_ty::ClosureKind)>::decode(&mut part)?;
                    let body = Body::decode(&mut part)?;
                    validate_closure_body(key, &body, ids, items, sigs, check_types, &mut types)?;
                    rows.push((key, body));
                }
                part.finish()?;
            }
            Ok(())
        })();
        (rows, result)
    };
    let mut append = |(rows, result): (Vec<ClosureRow>, Result<(), Error>)| {
        // Preserve an earlier duplicate-key error in the decoded prefix.
        for (key, body) in rows {
            if mir.closures.insert(key, body).is_some() {
                return Err(Error::new("duplicate imported closure"));
            }
        }
        result
    };
    let workers = workers.min(count / 256).max(1);
    let mut batches = groups.chunks(groups.len().div_ceil(workers));
    let first = batches.next().expect("nonempty indexed closure groups");
    std::thread::scope(|scope| {
        let mut helpers = Vec::new();
        for batch in batches {
            helpers.push(
                std::thread::Builder::new()
                    .stack_size(8 * 1024 * 1024)
                    .spawn_scoped(scope, move || decode(batch))
                    .map_err(|_| batch),
            );
        }
        append(decode(first))?;
        for worker in helpers {
            match worker {
                Ok(worker) => append(worker.join().expect("closure decoder panicked"))?,
                Err(batch) => append(decode(batch))?,
            }
        }
        Ok(())
    })
}

#[derive(Debug, PartialEq, Eq)]
struct Summary {
    callees: Vec<FunctionId>,
    coroutines: Vec<ClosureOwner>,
    /// The vtables of promoted values, as concrete and object types.
    vtables: Vec<(Ty, Ty)>,
}

fn owner_index(owner: ClosureOwner) -> (u8, u32) {
    match owner {
        ClosureOwner::Function(id) => (0, id.into_raw()),
        ClosureOwner::Const(id) => (1, id.into_raw()),
    }
}

impl Summary {
    fn collect<'a>(items: &ItemTree, rows: impl Iterator<Item = ClosureRef<'a>>) -> Self {
        let mut callees = FxHashSet::default();
        let mut coroutines = Vec::new();
        let mut vtables = Vec::new();
        for (key, body) in rows {
            callees.extend(body.callees());
            callees.extend(body.object_methods(items));
            if crate::auto_traits::constructs_coroutine(items, body) {
                coroutines.push(key.0.owner);
            }
            visit_value_references(&body.promoted, None, |reference| match reference {
                ValueReference::Function(instance) => {
                    callees.insert(instance.function);
                }
                ValueReference::Vtable(concrete, object) => {
                    if !vtables.contains(&(concrete, object)) {
                        vtables.push((concrete, object));
                    }
                }
            });
        }
        let mut callees: Vec<_> = callees.into_iter().collect();
        callees.sort_unstable();
        coroutines.sort_unstable_by_key(|&owner| owner_index(owner));
        coroutines.dedup();
        Self {
            callees,
            coroutines,
            vtables,
        }
    }

    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        self.callees.encode(e)?;
        self.coroutines.encode(e)?;
        // The bodies start with their own type table, so these types cannot
        // share the group's.
        e.independent_records(|e| self.vtables.encode(e))
    }

    fn decode(
        d: &mut Decoder<'_>,
        items: &ItemTree,
        sigs: &Signatures,
        keys: &[Key],
    ) -> Result<Self, Error> {
        let mut callees = Vec::<FunctionId>::decode(d)?;
        let mut coroutines = Vec::<ClosureOwner>::decode(d)?;
        let budget = d.share_allocation_budget();
        let mut types = Decoder::with_ids(d.blob()?, d.ids.clone()).with_allocation_budget(budget);
        let vtables = Vec::<(Ty, Ty)>::decode(&mut types)?;
        types.finish()?;
        if callees.iter().any(|&id| items.functions.get(id).is_none())
            || coroutines
                .iter()
                .any(|&owner| !keys.iter().any(|key| key.0.owner == owner))
        {
            return Err(Error::new("invalid imported closure summary"));
        }
        for &(concrete, object) in &vtables {
            validate_vtable(concrete, object, items, sigs)?;
        }
        callees.sort_unstable();
        coroutines.sort_unstable_by_key(|&owner| owner_index(owner));
        Ok(Self {
            callees,
            coroutines,
            vtables,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct DeferredClosures {
    archives: Vec<Arc<Archive>>,
    locations: FxHashMap<Key, (usize, usize, usize)>,
}

#[derive(Debug)]
struct Archive {
    bytes: DeferredBytes,
    ids: IdMap,
    budget: AllocationBudget,
    validation: OnceLock<Arc<ValidationContext>>,
    groups: Vec<Group>,
}

#[derive(Debug, Clone)]
struct Group {
    keys: Vec<Key>,
    summary: Arc<Summary>,
    payload: DeferredSpan,
    result: OnceLock<Result<Vec<Body>, Error>>,
}

impl DeferredClosures {
    pub(crate) fn counts(&self) -> (usize, usize) {
        let groups = self.archives.iter().flat_map(|archive| &archive.groups);
        groups.fold((0, 0), |(loaded, count), group| {
            (
                loaded + usize::from(group.result.get().is_some()),
                count + 1,
            )
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.archives.is_empty()
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = Key> + '_ {
        self.locations.keys().copied()
    }

    pub(crate) fn contains(&self, key: &Key) -> bool {
        self.locations.contains_key(key)
    }

    pub(crate) fn callees(&self) -> impl Iterator<Item = FunctionId> + '_ {
        self.archives
            .iter()
            .flat_map(|archive| &archive.groups)
            .flat_map(|group| group.summary.callees.iter().copied())
    }

    pub(crate) fn coroutines(&self) -> impl Iterator<Item = ClosureOwner> + '_ {
        self.archives
            .iter()
            .flat_map(|archive| &archive.groups)
            .flat_map(|group| group.summary.coroutines.iter().copied())
    }

    pub(crate) fn vtables(&self) -> impl Iterator<Item = (Ty, Ty)> + '_ {
        self.archives
            .iter()
            .flat_map(|archive| &archive.groups)
            .flat_map(|group| group.summary.vtables.iter().copied())
    }

    pub(crate) fn pin_validation(&self, context: &Arc<ValidationContext>) {
        for archive in &self.archives {
            archive.validation.get_or_init(|| context.clone());
        }
    }

    pub(crate) fn fork_imports(
        &self,
        budget: &mut impl FnMut(&AllocationBudget) -> AllocationBudget,
    ) -> Self {
        Self {
            archives: self
                .archives
                .iter()
                .map(|archive| {
                    Arc::new(Archive {
                        bytes: archive.bytes.clone(),
                        ids: archive.ids.clone(),
                        budget: budget(&archive.budget),
                        validation: OnceLock::new(),
                        groups: archive.groups.clone(),
                    })
                })
                .collect(),
            locations: self.locations.clone(),
        }
    }

    fn push(&mut self, archive: Arc<Archive>) {
        for (group, records) in archive.groups.iter().enumerate() {
            for (row, &key) in records.keys.iter().enumerate() {
                self.locations
                    .insert(key, (self.archives.len(), group, row));
            }
        }
        self.archives.push(archive);
    }

    pub(crate) fn extend(&mut self, other: &Self) {
        for archive in &other.archives {
            self.push(archive.clone());
        }
    }

    pub(crate) fn error(&self) -> Option<&Error> {
        self.archives
            .iter()
            .flat_map(|archive| &archive.groups)
            .find_map(|group| group.result.get()?.as_ref().err())
    }

    pub(crate) fn get<'a>(&'a self, mir: &FileMir, key: &Key) -> Option<&'a Body> {
        let &(archive, group, row) = self.locations.get(key)?;
        let archive = &self.archives[archive];
        let group = &archive.groups[group];
        let result = group.result.get_or_init(|| {
            let context = archive
                .validation
                .get()
                .ok_or_else(|| Error::new("deferred closure MIR has no validation context"))?;
            let bytes = archive.bytes.read(&group.payload)?;
            let mut d = Decoder::with_ids(&bytes, archive.ids.clone())
                .with_allocation_budget(archive.budget.clone());
            let _fields = flux_solve::remember_field_types(&context.sigs);
            let _queries = flux_solve::remember_solver_queries(&context.items, &context.sigs);
            let bodies = read_bodies(
                &mut d,
                &group.keys,
                &context.items,
                &context.sigs,
                true,
                &mut FxHashSet::default(),
            )?;
            if Summary::collect(&context.items, group.keys.iter().zip(&bodies)) != *group.summary {
                return Err(Error::new("inconsistent imported closure summary"));
            }
            let types = bodies
                .iter()
                .flat_map(|body| body.locals.values().map(|local| local.ty))
                .collect();
            mir.validate_imported_closure_types(&archive.ids, types)?;
            if mir.panic_strategy == crate::PanicStrategy::Abort
                && bodies.iter().any(Body::has_unwind)
            {
                return Err(Error::new("exceptional MIR requires panic=unwind"));
            }
            Ok(bodies)
        });
        result.as_ref().ok()?.get(row)
    }
}

fn read_bodies(
    d: &mut Decoder<'_>,
    keys: &[Key],
    items: &ItemTree,
    sigs: &Signatures,
    check_types: bool,
    validated: &mut FxHashSet<(flux_ty::Ty, u32)>,
) -> Result<Vec<Body>, Error> {
    let mut bodies = Vec::with_capacity(keys.len());
    for &key in keys {
        let body = Body::decode(d)?;
        validate_closure_body(key, &body, &d.ids, items, sigs, check_types, validated)?;
        bodies.push(body);
    }
    d.finish()?;
    Ok(bodies)
}

pub(super) fn decode_indexed(
    mir: &mut FileMir,
    d: &mut Decoder<'_>,
    items: &ItemTree,
    sigs: &Signatures,
    workers: usize,
    source: Option<&DeferredFunctionSource<'_>>,
) -> Result<(), Error> {
    let count = d.length()?;
    if count < MIN_INDEXED_CLOSURES {
        return Err(Error::new("invalid indexed closure count"));
    }
    let source = source.filter(|source| source.defer_closures);
    let budget = d.share_allocation_budget();
    let mut groups = Vec::new();
    let mut eager = Vec::new();
    let mut seen = FxHashSet::default();
    let check_types = !d.mir_typing_staged();
    for offset in (0..count).step_by(GROUP_SIZE) {
        let bytes = d.blob()?;
        let mut reader =
            Decoder::with_ids(bytes, d.ids.clone()).with_allocation_budget(budget.clone());
        let rows = (count - offset).min(GROUP_SIZE);
        let mut keys = Vec::with_capacity(rows);
        for _ in 0..rows {
            let key = Key::decode(&mut reader)?;
            let (kind, raw) = match key.0.owner {
                ClosureOwner::Function(id) => (IdKind::Function, id.into_raw()),
                ClosureOwner::Const(id) => (IdKind::Const, id.into_raw()),
            };
            if reader.ids.is_strict() && !reader.ids.contains_owned(kind, raw) {
                return Err(Error::new("closure belongs to another crate"));
            }
            if mir.has_closure(&key) || !seen.insert(key) {
                return Err(Error::new("duplicate imported closure"));
            }
            keys.push(key);
        }
        let summary = Summary::decode(&mut reader, items, sigs, &keys)?;
        if let Some(source) = source {
            let end = source
                .section_end
                .checked_sub(d.remaining())
                .filter(|&end| end <= source.bytes.len())
                .ok_or_else(|| Error::new("invalid deferred closure section bounds"))?;
            let start = end
                .checked_sub(reader.remaining())
                .ok_or_else(|| Error::new("invalid deferred closure group bounds"))?;
            groups.push(Group {
                keys,
                summary: Arc::new(summary),
                payload: source.bytes.span(start..end, &bytes[reader.position()..]),
                result: OnceLock::new(),
            });
        } else {
            // Keys and summaries contain only item IDs. The body stream
            // starts with its own type and allocation reference tables.
            eager.push((&bytes[reader.position()..], keys, summary));
        }
    }
    if let Some(source) = source.filter(|_| !groups.is_empty()) {
        mir.deferred_functions.closures.push(Arc::new(Archive {
            bytes: source.bytes.clone(),
            ids: d.ids.clone(),
            budget: budget.clone(),
            validation: OnceLock::new(),
            groups,
        }));
    }

    let count = eager.iter().map(|(_, keys, _)| keys.len()).sum::<usize>();
    let workers = workers.min(count / 256).max(1);
    if eager.is_empty() {
        return Ok(());
    }
    let ids = &d.ids;
    let decode = |batch: &[(&[u8], Vec<Key>, Summary)]| {
        let _fields = flux_solve::remember_field_types(sigs);
        let _queries = flux_solve::remember_solver_queries(items, sigs);
        let mut validated = FxHashSet::default();
        let mut rows = Vec::new();
        for (bytes, keys, summary) in batch {
            let mut reader =
                Decoder::with_ids(bytes, ids.clone()).with_allocation_budget(budget.clone());
            let bodies = read_bodies(&mut reader, keys, items, sigs, check_types, &mut validated)?;
            if cfg!(debug_assertions)
                && Summary::collect(items, keys.iter().zip(&bodies)) != *summary
            {
                return Err(Error::new("inconsistent imported closure summary"));
            }
            rows.extend(keys.iter().copied().zip(bodies));
        }
        Ok::<_, Error>(rows)
    };
    let chunk_len = eager.len().div_ceil(workers);
    let mut batches = eager.chunks(chunk_len);
    let first = batches.next().expect("nonempty eager closure groups");
    std::thread::scope(|scope| {
        let helpers: Vec<_> = batches
            .map(|batch| {
                std::thread::Builder::new()
                    .stack_size(8 * 1024 * 1024)
                    .spawn_scoped(scope, move || decode(batch))
                    .map_err(|_| batch)
            })
            .collect();
        mir.closures.extend(decode(first)?);
        for helper in helpers {
            let rows = match helper {
                Ok(worker) => worker.join().expect("closure decoder panicked")?,
                Err(batch) => decode(batch)?,
            };
            mir.closures.extend(rows);
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write;

    #[test]
    fn indexed_closures_preserve_records_and_reject_duplicates() {
        // Keep enough rows for parallel decoding and for groups unaffected by the edit.
        const PARALLEL_ROWS: usize = 512;
        let mut source = String::from(
            "pub trait Object {} pub struct Unit; impl Object for Unit {}\
             pub fn object(x: &Unit) -> &dyn Object { x }",
        );
        for index in 0..=PARALLEL_ROWS / 3 {
            writeln!(
                source,
                "pub fn f{index}() -> u32 {{ let add = |x: u32| x + 1; add({index}) }}"
            )
            .unwrap();
        }
        let (_, _, hir) = flux_hir::lower_text("closures.rs", &source);
        let typed = crate::check_file(&hir);
        let original = crate::build_file(&hir, &typed);
        assert!(
            original.diagnostics.is_empty(),
            "{:?}",
            original.diagnostics
        );
        let rows: Vec<_> = original
            .closures
            .iter()
            .filter(|((id, _), _)| match id.owner {
                flux_ty::ClosureOwner::Function(f) => {
                    hir.items.modules[hir.items.functions[f].loc.module].krate
                        == hir.items.main_crate()
                }
                flux_ty::ClosureOwner::Const(_) => false,
            })
            .collect();
        assert!(rows.len() >= PARALLEL_ROWS);
        let mut e = Encoder::new();
        let mut recording = Recording::default();
        encode(&mut e, &rows, Some(&mut recording), None).unwrap();
        let bytes = e.into_bytes();
        let restore = |mir: &mut FileMir, workers| {
            let mut d = Decoder::new(&bytes);
            assert_eq!(u32::decode(&mut d), Ok(HEADER));
            decode(mir, &mut d, &hir.items, &typed.sigs, workers)?;
            d.finish()
        };
        for workers in [1, 8] {
            let mut restored = FileMir::default();
            restore(&mut restored, workers).unwrap();
            assert_eq!(restored.closures.len(), rows.len());
            let restored_rows: Vec<_> = rows
                .iter()
                .map(|&(key, _)| (key, &restored.closures[key]))
                .collect();
            let mut encoded = Encoder::new();
            encode(&mut encoded, &restored_rows, None, None).unwrap();
            assert_eq!(encoded.into_bytes(), bytes);
            assert_eq!(
                restore(&mut restored, workers).unwrap_err(),
                Error::new("duplicate imported closure")
            );
        }

        let decode_deferred = |rows: &[ClosureRef<'_>]| {
            let mut e = Encoder::new();
            encode(&mut e, rows, None, Some(&hir.items)).unwrap();
            let bytes = Arc::new(e.into_bytes());
            let mut reader = Decoder::new(&bytes);
            assert_eq!(u32::decode(&mut reader), Ok(INDEXED_HEADER));
            let source = DeferredFunctionSource {
                section_end: bytes.len(),
                functions: &[],
                defer_closures: true,
                bytes: bytes.clone().into(),
            };
            let mut mir = FileMir::default();
            decode_indexed(
                &mut mir,
                &mut reader,
                &hir.items,
                &typed.sigs,
                1,
                Some(&source),
            )
            .unwrap();
            reader.finish().unwrap();
            assert!(mir.closures.is_empty());
            assert_eq!(mir.closure_keys().count(), rows.len());
            assert_eq!(
                mir.deferred_functions.closures.counts(),
                (0, rows.len().div_ceil(GROUP_SIZE))
            );
            let context = Arc::new(ValidationContext {
                items: Arc::new(hir.items.clone()),
                sigs: Arc::new(typed.sigs.clone()),
            });
            mir.deferred_functions.closures.pin_validation(&context);
            mir
        };

        // Exercise the writer at the serial/indexed boundary with the same
        // checked bodies used by the parallel and deferred readers.
        let mut ids = IdMap::default();
        for ((id, _), _) in &rows {
            if let ClosureOwner::Function(owner) = id.owner {
                ids.mark_owned(IdKind::Function, owner.into_raw());
            }
        }
        for count in [MIN_INDEXED_CLOSURES - 1, MIN_INDEXED_CLOSURES] {
            let mut subset = FileMir::default();
            for &(key, body) in &rows[..count] {
                subset.closures.insert(*key, body.clone());
            }
            let mut encoder = Encoder::with_ids(ids.clone());
            subset
                .encode_after_functions(&mut encoder, true, Some((&hir.items, &typed.sigs)), None)
                .unwrap();
            let bytes = encoder.into_bytes();
            let header = if count == MIN_INDEXED_CLOSURES {
                INDEXED_HEADER
            } else {
                count as u32
            };
            assert_eq!(u32::decode(&mut Decoder::new(&bytes)), Ok(header));
        }
        let smallest = decode_deferred(&rows[..MIN_INDEXED_CLOSURES]);
        assert_eq!(
            smallest.deferred_closure_group_counts(),
            (0, MIN_INDEXED_CLOSURES / GROUP_SIZE)
        );

        let (&first, first_body) = rows[0];
        let deferred = decode_deferred(&rows);
        let actual = deferred.closure_body(first.0, first.1).unwrap();
        let mut expected = Encoder::new();
        first_body.encode(&mut expected).unwrap();
        let mut encoded = Encoder::new();
        actual.encode(&mut encoded).unwrap();
        assert_eq!(encoded.into_bytes(), expected.into_bytes());
        assert_eq!(deferred.deferred_functions.closures.counts().0, 1);

        // A vtable in a promoted value is known without reading the group.
        let object = &typed.sigs.fns[hir
            .items
            .functions
            .iter()
            .find(|(id, function)| hir.is_program(*id) && function.name.as_str() == "object")
            .unwrap()
            .0];
        let pointee = |ty: Ty| match ty.kind() {
            flux_ty::TyKind::Ref(_, pointee) => pointee,
            _ => panic!("the fixture uses references"),
        };
        let (concrete, object) = (pointee(object.params[0]), pointee(object.ret));
        let mut with_vtable = first_body.clone();
        with_vtable.promoted.push(crate::eval::Value::DynPointer {
            pointer: Arc::new(crate::eval::Value::Aggregate(Default::default())),
            concrete,
            object,
            mutable: flux_ty::Mutability::Not,
        });
        let mut objects = rows.clone();
        objects[0].1 = &with_vtable;
        let deferred = decode_deferred(&objects);
        let closures = &deferred.deferred_functions.closures;
        assert_eq!(closures.vtables().collect::<Vec<_>>(), [(concrete, object)]);
        assert_eq!(closures.counts().0, 0);
        let restored = deferred.closure_body(first.0, first.1).unwrap();
        assert_eq!(restored.promoted.len(), with_vtable.promoted.len());

        let mut bad = first_body.clone();
        bad.param_count = 1;
        let mut invalid = rows.clone();
        invalid[0].1 = &bad;
        let deferred = decode_deferred(&invalid);
        assert!(deferred.deferred_error().is_none());
        assert!(deferred.closure_body(first.0, first.1).is_none());
        assert_eq!(
            deferred.deferred_error(),
            Some(&Error::new("MIR closure owner mismatch"))
        );

        let ClosureOwner::Function(edited) = rows[0].0.0.owner else {
            panic!("the fixture contains only function closures");
        };
        let mut shifted = rows[0].1.clone();
        shifted
            .relocate_source_ranges(&|range| {
                Some(flux_syntax::TextRange::new(
                    range.start() + 1,
                    range.end() + 1,
                ))
            })
            .unwrap();
        let mut rows = rows;
        rows[0].1 = &shifted;
        let affected = rows
            .chunks(GROUP_SIZE)
            .filter(|group| {
                group
                    .iter()
                    .any(|(key, _)| key.0.owner == ClosureOwner::Function(edited))
            })
            .count();
        let changed = BTreeSet::from([edited]);
        let mut reuse = Recording {
            previous: Some(Reuse {
                bytes: &bytes,
                encoded: recording.encoded.as_ref().unwrap(),
                changed: &changed,
            }),
            encoded: None,
        };
        let mut replay = Encoder::new();
        encode(&mut replay, &rows, Some(&mut reuse), None).unwrap();
        let (copied, all) = reuse.encoded.unwrap().counts();
        assert_eq!(copied, all - affected);
        assert!(copied > 0);
        let mut fresh = Encoder::new();
        encode(&mut fresh, &rows, None, None).unwrap();
        let fresh = fresh.into_bytes();
        assert_ne!(fresh, bytes);
        assert_eq!(replay.into_bytes(), fresh);
    }
}
