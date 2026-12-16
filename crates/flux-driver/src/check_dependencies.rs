//! Validated dependency graphs retained between daemon requests.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};

use flux_hir::{
    ItemTree, MacroKind, ProcMacroExpander, ProcMacroInput, ProcMacroResolver, ProcMacroToken,
    SourceDb,
};
use flux_mir::{PanicStrategy, imported::ImportedMir};
use flux_ty::flib::LoadedTypes;

use crate::semantic::{Dependency, DependencyInputs, DependencyState};

/// Retain one graph, with a ceiling on the encoded input it can pin in memory.
const MAX_METADATA_BYTES: usize = 320 * 1024 * 1024;
const MAX_NATIVE_METADATA_BYTES: usize = 320 * 1024 * 1024;

type Slot = Mutex<Option<Arc<Snapshot>>>;
static LAST: Slot = Mutex::new(None);
static LAST_NATIVE: Slot = Mutex::new(None);
// A library using only staged builtins can share the prefix with its check
// without evicting the consumer's decoded dependency graph.
static BUILTINS: Slot = Mutex::new(None);

pub(super) enum Retention {
    Normal,
    /// Keep a checked executable's imports in the native slot while an
    /// edited library needs the check slot. The key stays check-only.
    PendingLink,
}

pub(super) fn clear() {
    for slot in [&LAST, &LAST_NATIVE, &BUILTINS] {
        crate::session::reset(slot);
    }
}

pub(super) fn is_cached() -> bool {
    [&LAST, &LAST_NATIVE, &BUILTINS].iter().any(|slot| {
        slot.lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some()
    })
}

#[derive(PartialEq, Eq)]
pub(super) struct Key {
    strategy: PanicStrategy,
    defer_closures: bool,
    native_link: bool,
    checksums: Vec<u8>,
}

impl Key {
    pub(super) fn for_daemon(
        inputs: &DependencyInputs,
        retain_empty: bool,
        defer_closures: bool,
    ) -> Option<Self> {
        if !crate::session::daemon_serving()
            || crate::builtins::payload_checksum().is_none()
            || !inputs.metadata_fits(MAX_METADATA_BYTES, retain_empty)
        {
            return None;
        }
        let checksums = inputs.checksums();
        Some(Self::for_check(checksums, defer_closures))
    }

    pub(super) fn for_check(checksums: Vec<u8>, defer_closures: bool) -> Self {
        Self {
            strategy: crate::builtins::selected_strategy(),
            defer_closures: defer_closures && !checksums.is_empty(),
            native_link: false,
            checksums,
        }
    }

    pub(super) fn for_native_daemon(
        inputs: &DependencyInputs,
        exact_checksums: &[u8],
        defer_closures: bool,
    ) -> Option<Self> {
        if !crate::session::daemon_serving()
            || crate::builtins::payload_checksum().is_none()
            || !inputs.metadata_fits(MAX_NATIVE_METADATA_BYTES, false)
        {
            return None;
        }
        Some(Self {
            strategy: crate::builtins::selected_strategy(),
            defer_closures,
            native_link: true,
            checksums: exact_checksums.to_vec(),
        })
    }

    pub(super) fn only_builtins(&self) -> bool {
        self.checksums.is_empty()
    }

    fn slot(&self) -> &'static Slot {
        if self.native_link {
            &LAST_NATIVE
        } else if self.only_builtins() {
            &BUILTINS
        } else {
            &LAST
        }
    }

    pub(super) fn reuse(
        &self,
        roots: &[[u8; 32]],
    ) -> Option<(DependencyState, Arc<LoadedTypes>, RetainedImports)> {
        let find = |slot: &Slot| {
            slot.lock()
                .expect("check dependency cache poisoned")
                .as_ref()
                .filter(|snapshot| snapshot.key == *self)
                .cloned()
        };
        // A pending link can also serve another check of the same inputs.
        // Native lookups require native_link in the key even in this slot.
        let snapshot = find(self.slot()).or_else(|| {
            if self.native_link || self.only_builtins() {
                return None;
            }
            find(&LAST_NATIVE)
        })?;
        if snapshot.imports.mir.mir().deferred_error().is_some() {
            return None;
        }
        crate::flib::time("fork checked dependencies", || {
            let mut items = (*snapshot.items).clone();
            if snapshot.db.has_proc_macros() {
                let resolver = flux_proc_macro_host::FlibHostResolver::default();
                map_macro_hosts(&mut items, |descriptor| resolver.resolve(&descriptor)).ok()?;
            }
            Some((
                DependencyState {
                    db: snapshot.db.fork(),
                    items,
                    sigs: Default::default(),
                    mir: Default::default(),
                    dependencies: snapshot.dependencies.clone(),
                    objects: Vec::new(),
                    required_instances: Vec::new(),
                    requirement_count: snapshot.requirement_count,
                    count_requirements: false,
                    function_summaries: Default::default(),
                    roots: roots.to_vec(),
                },
                snapshot.types.clone(),
                snapshot.imports.clone(),
            ))
        })
    }
}

struct Snapshot {
    key: Key,
    db: SourceDb,
    items: Arc<ItemTree>,
    types: Arc<LoadedTypes>,
    dependencies: Vec<Dependency>,
    requirement_count: usize,
    imports: RetainedImports,
}

type NativeFunctions = Arc<HashSet<String>>;

#[derive(Clone)]
pub(super) struct RetainedImports {
    pub(super) mir: Arc<ImportedMir>,
    pub(super) ordinals: Option<Arc<flux_codegen::DefinitionOrdinalPrefix>>,
    pub(super) native_symbols: Option<Arc<OnceLock<NativeFunctions>>>,
}

/// Prepares the immutable tables and gives subsequent requests access to the MIR.
pub(super) fn retain(
    key: Key,
    retention: Retention,
    state: &mut DependencyState,
    types: &LoadedTypes,
    mut mir: ImportedMir,
) -> RetainedImports {
    state.items.freeze();
    let mut items = state.items.clone();
    if state.db.has_proc_macros() {
        let detached = detach_macro_hosts(&mut items);
        if detached.is_err() {
            if mir.needs_closure_validation() {
                mir.pin_validation(
                    Arc::new(state.items.clone()),
                    Arc::new(types.signatures().clone()),
                );
            }
            return RetainedImports {
                mir: Arc::new(mir),
                ordinals: None,
                native_symbols: None,
            };
        }
        items.macros.freeze();
    }
    let items = Arc::new(items);
    let mut signatures = types.signatures().clone();
    signatures.type_ids = signatures.type_ids.fork();
    mir.pin_validation(items.clone(), Arc::new(signatures));
    let types = Arc::new(types.fork_for_source());
    let imports = RetainedImports {
        mir: Arc::new(mir),
        ordinals: (key.native_link
            && std::env::var_os("FLUX_EXPERIMENT_NATIVE_ORDINALS").is_some())
        .then(|| Arc::new(flux_codegen::DefinitionOrdinalPrefix::new(items.clone()))),
        native_symbols: (key.native_link
            && std::env::var_os("FLUX_EXPERIMENT_NATIVE_SYMBOLS").is_some())
        .then(Default::default),
    };
    let slot = match retention {
        Retention::Normal => key.slot(),
        Retention::PendingLink => &LAST_NATIVE,
    };
    let snapshot = Arc::new(Snapshot {
        key,
        db: state.db.fork(),
        items,
        types,
        dependencies: state.dependencies.clone(),
        requirement_count: state.requirement_count,
        imports: imports.clone(),
    });
    // Release the old graph without holding the cache lock.
    let previous = slot
        .lock()
        .expect("check dependency cache poisoned")
        .replace(snapshot);
    drop(previous);
    imports
}

/// Replaces host handles without changing the macro IDs in the item tree.
pub(crate) fn map_macro_hosts(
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

/// Leaves only verified archive descriptors in a snapshot's macro table.
pub(crate) fn detach_macro_hosts(items: &mut ItemTree) -> Result<(), String> {
    map_macro_hosts(items, |descriptor| Ok(Arc::new(ArchivedHost(descriptor))))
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
