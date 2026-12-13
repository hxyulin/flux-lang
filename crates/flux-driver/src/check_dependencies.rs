//! One validated dependency graph retained between daemon check requests.

use std::sync::{Arc, Mutex};

use flux_hir::{
    ItemTree, MacroKind, ProcMacroExpander, ProcMacroInput, ProcMacroResolver, ProcMacroToken,
    SourceDb,
};
use flux_mir::{PanicStrategy, imported::ImportedMir};
use flux_ty::Signatures;

use crate::semantic::{Dependency, DependencyInputs, DependencyState};

/// Retain one graph, with a ceiling on the encoded input it can pin in memory.
const MAX_METADATA_BYTES: usize = 256 * 1024 * 1024;

static LAST: Mutex<Option<Arc<Snapshot>>> = Mutex::new(None);

pub(super) fn clear() {
    let old = LAST
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    drop(old);
}

pub(super) fn is_cached() -> bool {
    LAST.lock()
        .unwrap_or_else(|error| error.into_inner())
        .is_some()
}

#[derive(PartialEq, Eq)]
pub(super) struct Key {
    strategy: PanicStrategy,
    checksums: Vec<u8>,
}

impl Key {
    pub(super) fn for_daemon_check(inputs: &DependencyInputs) -> Option<Self> {
        if !crate::session::daemon_serving()
            || flux_metadata::builtins::payload_checksum().is_none()
            || !inputs.metadata_fits(MAX_METADATA_BYTES)
        {
            return None;
        }
        Some(Self {
            strategy: flux_metadata::builtins::selected_strategy(),
            checksums: inputs.checksums(),
        })
    }

    pub(super) fn reuse(&self, roots: &[[u8; 32]]) -> Option<(DependencyState, Arc<ImportedMir>)> {
        let snapshot = LAST
            .lock()
            .expect("check dependency cache poisoned")
            .as_ref()
            .filter(|snapshot| snapshot.key == *self)?
            .clone();
        if snapshot.mir.mir().deferred_error().is_some() {
            return None;
        }
        flux_metadata::flib::time("fork check dependencies", || {
            let mut items = (*snapshot.items).clone();
            if snapshot.db.has_proc_macros() {
                let resolver = flux_proc_macro_host::FlibHostResolver::default();
                map_macro_hosts(&mut items, |descriptor| resolver.resolve(&descriptor)).ok()?;
            }
            Some((
                DependencyState {
                    db: snapshot.db.fork(),
                    items,
                    sigs: snapshot.sigs.fork_for_extension(),
                    mir: Default::default(),
                    dependencies: snapshot.dependencies.clone(),
                    objects: Vec::new(),
                    required_instances: Vec::new(),
                    function_summaries: Default::default(),
                    roots: roots.to_vec(),
                },
                snapshot.mir.clone(),
            ))
        })
    }
}

struct Snapshot {
    key: Key,
    db: SourceDb,
    items: Arc<ItemTree>,
    sigs: Arc<Signatures>,
    dependencies: Vec<Dependency>,
    mir: Arc<ImportedMir>,
}

/// Prepares the immutable tables and gives subsequent checks access to the MIR.
pub(super) fn retain(
    key: Key,
    state: &mut DependencyState,
    signatures: &Signatures,
    mut mir: ImportedMir,
) -> Arc<ImportedMir> {
    state.items.freeze();
    let mut items = state.items.clone();
    if state.db.has_proc_macros() {
        let detached = map_macro_hosts(&mut items, |descriptor| {
            Ok(Arc::new(ArchivedHost(descriptor)))
        });
        if detached.is_err() {
            return Arc::new(mir);
        }
        items.macros.freeze();
    }
    let items = Arc::new(items);
    let mut sigs = signatures.clone();
    sigs.type_ids = signatures.type_ids.fork();
    let sigs = Arc::new(sigs);
    mir.pin_validation(items.clone(), sigs.clone());
    let mir = Arc::new(mir);
    let snapshot = Arc::new(Snapshot {
        key,
        db: state.db.fork(),
        items,
        sigs,
        dependencies: state.dependencies.clone(),
        mir: mir.clone(),
    });
    // Release the old graph without holding the cache lock.
    let previous = LAST
        .lock()
        .expect("check dependency cache poisoned")
        .replace(snapshot);
    drop(previous);
    mir
}

/// Replaces host handles without changing the macro IDs in the item tree.
fn map_macro_hosts(
    items: &mut ItemTree,
    mut host: impl FnMut(Vec<u8>) -> Result<Arc<dyn ProcMacroExpander>, String>,
) -> Result<(), String> {
    let macros = std::mem::take(&mut items.macros);
    for definition in macros.values() {
        let mut definition = definition.clone();
        if let MacroKind::ProcMacro(export) = &mut definition.kind {
            let descriptor = export
                .expander
                .flib_descriptor()
                .ok_or("procedural macro host has no artifact descriptor")?;
            Arc::make_mut(export).expander = host(descriptor)?;
        }
        items.macros.alloc(definition);
    }
    Ok(())
}

/// A snapshot retains the identity of an archived export. Each consumer
/// restores its own verified handle before expanding source.
#[derive(Debug)]
struct ArchivedHost(Vec<u8>);

impl ProcMacroExpander for ArchivedHost {
    fn expand(&self, _: ProcMacroInput) -> Result<Vec<ProcMacroToken>, String> {
        Err("cached procedural macro host must be restored before expansion".into())
    }

    fn flib_descriptor(&self) -> Option<Vec<u8>> {
        Some(self.0.clone())
    }
}
