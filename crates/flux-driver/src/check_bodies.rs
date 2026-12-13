//! Initial inference results for the last source crate checked by the daemon.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use flux_hir::flib::{CrateIndices, Encode, Encoder, IdMap, Positions};
use flux_hir::{Bodies, Body, Const, Expr, Function, FunctionId, Hir};
use flux_ty::{FunctionInference, InferenceResult, Signatures, Ty};

use crate::semantic;
use flux_metadata::flib::digest;

static LAST: Mutex<Option<Arc<Snapshot>>> = Mutex::new(None);

pub(super) fn clear() {
    let old = LAST
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    drop(old);
}

pub(super) fn entry_count() -> usize {
    LAST.lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .map_or(0, |snapshot| snapshot.results.len())
}

struct Entry {
    hidden: Vec<Option<Ty>>,
    inferred: InferenceResult,
}

struct Snapshot {
    context: [u8; 32],
    signatures: [u8; 32],
    functions: Bodies<Function>,
    constants: Bodies<Const>,
    results: BTreeMap<FunctionId, Arc<Entry>>,
}

pub(super) struct CheckedBodies {
    context: [u8; 32],
    signatures: Option<[u8; 32]>,
    results: BTreeMap<FunctionId, Arc<Entry>>,
}

impl CheckedBodies {
    pub(super) fn save(self, hir: &mut Hir) {
        let Some(signatures) = self.signatures else {
            return;
        };
        let (functions, constants) = hir.take_bodies();
        let old = LAST
            .lock()
            .expect("function check cache poisoned")
            .replace(Arc::new(Snapshot {
                context: self.context,
                signatures,
                functions,
                constants,
                results: self.results,
            }));
        drop(old);
    }
}

pub(super) struct Cache<'a> {
    hir: &'a Hir,
    context: [u8; 32],
    ids: IdMap,
    signatures: Option<[u8; 32]>,
    opaque_slots: Vec<(FunctionId, u32)>,
    previous: Option<Arc<Snapshot>>,
    results: BTreeMap<FunctionId, Arc<Entry>>,
    reused: usize,
}

impl<'a> Cache<'a> {
    pub(super) fn new(
        hir: &'a Hir,
        own: flux_hir::CrateId,
        indices: &CrateIndices,
        dependencies: &[semantic::Dependency],
        dependency_checksums: &[u8],
        configuration: &[u8],
    ) -> Option<Self> {
        let ids = semantic::artifact_ids(indices, own, dependencies).ok()?;
        let mut e = Encoder::with_ids(ids.clone());
        e.positions = Positions::Omitted;
        configuration.encode(&mut e).ok()?;
        dependency_checksums.encode(&mut e).ok()?;
        // Inference results use process-local IDs. A canonical archive
        // alone does not distinguish two allocations of the same items.
        for (_, raw) in indices.tables() {
            raw.encode(&mut e).ok()?;
        }
        indices.source_ranges.encode(&mut e).ok()?;
        flux_hir::flib::write_items_with_indices(&hir.items, own, indices, &mut e).ok()?;
        let context = digest(&e.into_bytes());
        let previous = LAST
            .lock()
            .expect("function check cache poisoned")
            .as_ref()
            .filter(|snapshot| snapshot.context == context)
            .cloned()
            .filter(|snapshot| same_body_dependencies(snapshot, hir));
        Some(Self {
            hir,
            context,
            ids,
            signatures: None,
            opaque_slots: Vec::new(),
            previous,
            results: BTreeMap::new(),
            reused: 0,
        })
    }

    pub(super) fn reused(&self) -> usize {
        self.reused
    }

    pub(super) fn finish(self) -> CheckedBodies {
        let Self {
            context,
            signatures,
            results,
            ..
        } = self;
        CheckedBodies {
            context,
            signatures,
            results,
        }
    }
}

impl FunctionInference for Cache<'_> {
    fn prepare(&mut self, sigs: &Signatures) {
        let mut e = Encoder::with_ids(self.ids.clone());
        e.positions = Positions::Omitted;
        self.signatures = sigs
            .encode_flib(&mut e)
            .ok()
            .map(|()| digest(&e.into_bytes()));
        self.opaque_slots = self
            .hir
            .bodies
            .iter()
            .filter_map(|(id, _)| sigs.opaques.get(id).map(|types| (id, types.len() as u32)))
            .flat_map(|(id, count)| (0..count).map(move |slot| (id, slot)))
            .collect();
        if self
            .previous
            .as_ref()
            .is_some_and(|prev| Some(prev.signatures) != self.signatures)
        {
            self.previous = None;
        }
    }

    fn infer(
        &mut self,
        id: FunctionId,
        sigs: &Signatures,
        fresh: &dyn Fn() -> InferenceResult,
    ) -> InferenceResult {
        let body = &self.hir.bodies[id];
        if self.signatures.is_none() || !ordinary(&self.hir.items.functions[id], &body.0) {
            return fresh();
        }
        let hidden: Vec<_> = self
            .opaque_slots
            .iter()
            .map(|slot| sigs.hidden.get(slot).copied())
            .collect();
        if let Some(previous) = &self.previous
            && previous.functions.get(id) == Some(body)
            && let Some(entry) = previous
                .results
                .get(&id)
                .filter(|entry| entry.hidden == hidden)
        {
            self.results.insert(id, entry.clone());
            self.reused += 1;
            return entry.inferred.clone();
        }
        let inferred = fresh();
        if inferred.reusable() {
            self.results.insert(
                id,
                Arc::new(Entry {
                    hidden,
                    inferred: inferred.clone(),
                }),
            );
        }
        inferred
    }
}

fn ordinary(function: &Function, body: &Body) -> bool {
    !function.is_const
        && !function.is_async
        && function.opaques.is_empty()
        && body.const_blocks.iter().next().is_none()
        && body.block_modules.iter().next().is_none()
        && !body
            .exprs
            .values()
            .any(|expr| matches!(expr, Expr::Closure { is_async: true, .. }))
}

fn same_body_dependencies(previous: &Snapshot, hir: &Hir) -> bool {
    // Constant evaluation and coroutine/opaque types can read across function
    // boundaries. Ordinary body edits cannot change those inputs.
    previous.constants.iter().eq(hir.const_bodies())
        && previous
            .functions
            .iter()
            .zip(hir.bodies.iter())
            .all(|((id, old), (current, new))| {
                if id != current {
                    return false;
                }
                let function = &hir.items.functions[id];
                (ordinary(function, &old.0) && ordinary(function, &new.0)) || old == new
            })
        && previous.functions.iter().count() == hir.bodies.iter().count()
}
