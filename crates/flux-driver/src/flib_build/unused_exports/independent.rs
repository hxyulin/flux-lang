//! Carry one verified free-function change through the library DAG. The
//! proof is local to one package request. It never changes the meaning of
//! freshness or the published interface hash.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use flux_hir::ItemTree;
use flux_hir::flib::{CrateIndices, Encoder, Positions};

use super::super::{MacroFreshness, SourceInput, configuration};
use super::edit;
use crate::flib::semantic::{self, ArchiveRead, Capability, Dependency, FreshArtifacts};
use crate::{BuildOptions, CrateType};

type Hash = [u8; 32];

pub(crate) fn specialization_guard() -> bool {
    crate::session::daemon_serving()
        && std::env::var_os("FLUX_EXPERIMENT_INDEPENDENT_SPECIALIZATIONS").is_some()
}

#[derive(Clone)]
struct NativeChange {
    checksum: Hash,
    invariants: Hash,
}

impl NativeChange {
    fn new(old: &semantic::Resolved, producer: bool) -> Option<Self> {
        if !old.manifest.linkable || !specialization_guard() {
            return None;
        }
        Some(Self {
            checksum: old.metadata_checksum(),
            invariants: invariants(old, producer)?,
        })
    }
}

#[derive(Clone)]
pub(crate) struct Change {
    path: PathBuf,
    previous: Hash,
    content: Hash,
    producer: Hash,
    name: String,
    namespace: Option<Hash>,
    native: Option<NativeChange>,
}

impl Change {
    pub(super) fn through_library(
        mut self,
        old: &semantic::Resolved,
        content: Hash,
    ) -> Option<Self> {
        // The archived HIR includes original text, macro expansions, imports
        // and reexports. A possible reference always requires a real check.
        if memchr::memmem::find(old.archived_hir()?, self.name.as_bytes()).is_some() {
            return None;
        }
        self.path = old.path.clone();
        self.previous = old.manifest.hash;
        self.content = content;
        self.namespace = old.native_namespace();
        self.native = NativeChange::new(old, false);
        Some(self)
    }
}

// Each entry binds a producer's source and configuration hash to the
// checked rows outside its last free function. Keep only small digests.
// A cold daemon or an evicted entry has to lower the graph normally.
static PRODUCERS: Mutex<BTreeMap<Hash, Hash>> = Mutex::new(BTreeMap::new());

pub(super) fn clear() {
    crate::session::reset(&PRODUCERS);
}

pub(crate) fn remember_producer(
    checked: &semantic::CheckedCrate<'_>,
    indices: &CrateIndices,
) -> Option<()> {
    let items = checked.items;
    let data = &items.crates[checked.krate.0 as usize];
    let file = items.files.get(&items.modules[data.root].file)?;
    if file.text().len() > 64 * 1024 || !file.text().contains("pub fn") {
        return None;
    }
    let name = edit::last_export(file.text(), data.edition, (items, data.root))?;
    // Omit the function ID. Even a pointer, closure or nested type referring
    // to it from a retained signature or body must fail to encode.
    let mut others = indices.clone();
    others.functions.retain(|&raw| {
        items.functions[flux_hir::FunctionId::from_raw(raw)]
            .name
            .as_str()
            != name
    });
    if others.functions.len() + 1 != indices.functions.len() {
        return None;
    }
    let ids = semantic::artifact_ids(&others, checked.krate, checked.dependencies).ok()?;
    let mut encoder = Encoder::with_ids(ids);
    encoder.positions = Positions::Omitted;
    checked.sigs.encode_flib(&mut encoder).ok()?;
    checked
        .mir
        .encode_interface(
            &mut encoder,
            |_| true,
            |_| true,
            None,
            |_, _| Positions::Omitted,
        )
        .ok()?;
    let rows = blake3::hash(&encoder.into_bytes());
    let mut producers = PRODUCERS.lock().expect("producer rows poisoned");
    if producers.len() >= 256 {
        producers.clear();
    }
    producers.insert(checked.content, rows.into());
    Some(())
}

fn invariants(archive: &semantic::Resolved, producer: bool) -> Option<Hash> {
    let mut digest = blake3::Hasher::new();
    digest.update(&archive.specialization_invariants(producer)?);
    if producer {
        let rows = PRODUCERS.lock().expect("producer rows poisoned");
        digest.update(rows.get(&archive.manifest.content)?);
    }
    Some(digest.finalize().into())
}

#[derive(Default)]
pub(crate) struct Changes(Mutex<BTreeMap<Hash, Change>>);

pub(crate) struct Library<'a> {
    pub cache: &'a FreshArtifacts,
    pub input: &'a SourceInput,
    pub options: BuildOptions,
    pub capability: Capability,
    pub output: &'a Path,
    pub items: &'a ItemTree,
    pub indices: &'a CrateIndices,
    pub dependencies: &'a [Dependency],
    pub aliases: &'a [(String, Hash)],
    pub namespace: Option<Hash>,
    pub content: Hash,
    pub configuration: &'a [u8],
}

pub(crate) enum Proof {
    Producer(Change),
    Independent(Change, semantic::Resolved),
}

impl Changes {
    /// A negative freshness hint only. A match sends the consumer through
    /// normal compilation or fully verified archive reuse.
    pub(crate) fn superseded(&self, files: &[&Path], previous: &[Hash]) -> bool {
        let changes = self.0.lock().expect("export changes poisoned");
        changes.values().any(|change| {
            previous.contains(&change.previous) && files.contains(&change.path.as_path())
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.lock().expect("export changes poisoned").is_empty()
    }

    /// Undo only the edits proved in this package request. Keep the order of
    /// the current graph so a changed or ambiguous dependency slot misses.
    pub(super) fn predecessor(
        &self,
        identities: &mut semantic::DependencyIdentities,
        native: bool,
    ) -> Option<Change> {
        let changes = self.0.lock().expect("export changes poisoned");
        let mut parent: Option<Change> = None;
        for (hash, &content) in identities.ordered.iter_mut().zip(&identities.contents) {
            if let Some(change) = changes.get(hash) {
                if change.content != content
                    || change.namespace.is_some() != native
                    || parent
                        .as_ref()
                        .is_some_and(|p| p.producer != change.producer)
                {
                    return None;
                }
                parent = Some(change.clone());
                *hash = change.previous;
            }
        }
        for hash in &mut identities.explicit {
            if let Some(change) = changes.get(hash) {
                *hash = change.previous;
            }
        }
        parent
    }

    pub(crate) fn record(&self, hash: Hash, change: Change) {
        if change.previous != hash {
            self.0
                .lock()
                .expect("export changes poisoned")
                .insert(hash, change);
        }
    }

    pub(crate) fn previous_graph(
        &self,
        graph: &semantic::DependencyInputs,
    ) -> Option<(Vec<u8>, String)> {
        let changes = self.0.lock().expect("export changes poisoned");
        let mut producer = None;
        let mut export = None;
        let checksums = graph.previous_checksums(|archive| {
            let Some(change) = changes.get(&archive.manifest.hash) else {
                return Some(archive.metadata_checksum());
            };
            let native = change.native.as_ref()?;
            let edited = change.previous == change.producer;
            if producer
                .replace(change.producer)
                .is_some_and(|old| old != change.producer)
                || archive.manifest.content != change.content
                || invariants(archive, edited)? != native.invariants
            {
                return None;
            }
            if edited {
                export = Some(change.name.clone());
            }
            Some(native.checksum)
        })?;
        Some((checksums, export?))
    }
}

impl Library<'_> {
    pub(crate) fn verify(self) -> Option<Proof> {
        let own = self.items.main_crate();
        let data = &self.items.crates[own.0 as usize];
        let native = self.capability == Capability::Object;
        if native && self.namespace.is_none() {
            return None;
        }
        let mut previous = self.dependencies.to_vec();
        let mut aliases = self.aliases.to_vec();
        let mut parent: Option<Change> = None;
        {
            let changes = self
                .cache
                .independent
                .0
                .lock()
                .expect("export changes poisoned");
            for dep in &mut previous {
                if let Some(change) = changes.get(&dep.hash) {
                    if dep.native_namespace != change.namespace
                        || parent
                            .as_ref()
                            .is_some_and(|p| p.producer != change.producer)
                    {
                        return None;
                    }
                    parent = Some(change.clone());
                    dep.hash = change.previous;
                }
            }
            for (_, hash) in &mut aliases {
                if let Some(change) = changes.get(hash) {
                    *hash = change.previous;
                }
            }
        }
        // Read the old archive at its published path. Request a full verified
        // member before reusing object code, even when imports are lazy.
        let read = if parent.is_some() && native {
            ArchiveRead::Full
        } else {
            ArchiveRead::Metadata
        };
        let old = self.cache.read_resolved(self.output, read).ok()?;
        if old.manifest.linkable != native
            || old.manifest.name != self.input.name
            || old.native_namespace() != self.namespace
            || !old
                .manifest
                .dependencies
                .iter()
                .copied()
                .eq(previous.iter().map(|d| d.hash))
        {
            return None;
        }
        if let Some(change) = parent {
            let change = change.through_library(&old, self.content)?;
            let prior = configuration(
                self.input,
                self.options,
                CrateType::Lib,
                self.capability,
                &aliases,
                &Default::default(),
                MacroFreshness::Cargo,
            )
            .ok()?;
            if semantic::crate_hash_with_indices(self.items, own, self.indices, &previous, &prior)
                .ok()?
                != old.manifest.content
            {
                return None;
            }
            return Some(Proof::Independent(change, old));
        }

        // A changed producer always goes through normal type checking and
        // codegen. Only its dependents may reuse work. No other physical
        // source or macro input can have changed.
        let root = self.items.modules[data.root].file;
        let file = self.items.files.get(&root)?;
        if file.text().len() > 64 * 1024
            || data.with_tracked_inputs(|t| !t.macro_outputs.is_empty() || !t.files.is_empty())
        {
            return None;
        }
        let before = flux_hir::flib::archived_source(old.archived_hir()?, &file.path)?;
        let name = edit::changed_in_scope(
            &before,
            file.text(),
            data.edition,
            Some((self.items, data.root)),
        )?;
        if before.matches(&name).count() != 1
            || file.text().matches(&name).count() != 1
            || self.indices.files.iter().copied().any(|id| {
                let id = flux_hir::FileId(id);
                id != root && self.items.files[&id].text().contains(&name)
            })
            || semantic::source_hash(
                self.items,
                own,
                self.indices,
                self.dependencies,
                self.configuration,
                Some(&before),
            )
            .ok()?
            .hash
                != old.manifest.content
        {
            return None;
        }
        Some(Proof::Producer(Change {
            path: old.path.clone(),
            previous: old.manifest.hash,
            content: self.content,
            producer: old.manifest.hash,
            name,
            namespace: self.namespace,
            native: NativeChange::new(&old, true),
        }))
    }
}
