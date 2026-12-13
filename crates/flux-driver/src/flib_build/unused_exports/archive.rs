//! Replay a checked library without loading its dependency IR. Only a
//! successful compilation with a reusable freshness snapshot records local hashes.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use super::super::{ExternalLibraries, SourceInput, freshness_inputs, read_dependency_identities};
use crate::flib::semantic::{self, ArchiveRead, LocalHash};
use crate::{BuildOptions, CrateType};

type Hash = [u8; 32];

#[derive(Clone, Copy)]
pub(crate) struct Local {
    pub source: LocalHash,
    pub interface: LocalHash,
    /// Digest of the expansion record written by the successful check or build.
    pub expansion: Option<Hash>,
}

// Retain digests only. A miss, eviction or daemon restart simply falls
// through to the normal compiler and can repopulate the table.
static LIBRARIES: Mutex<BTreeMap<(Hash, Hash), Local>> = Mutex::new(BTreeMap::new());

pub(super) fn clear() {
    crate::session::reset(&LIBRARIES);
}

impl Local {
    fn bind(self, configuration: &[u8], dependencies: &[Hash]) -> (Hash, Hash) {
        (
            self.interface
                .bind(configuration, dependencies.iter().copied()),
            self.source
                .bind(configuration, dependencies.iter().copied()),
        )
    }

    pub(crate) fn remember(self, published: Hash, content: Hash) {
        let mut entries = LIBRARIES.lock().expect("library digests poisoned");
        if entries.len() >= 1024 {
            entries.clear();
        }
        entries.insert((published, content), self);
    }
}

pub(crate) struct Request<'a> {
    pub input: &'a SourceInput,
    pub options: BuildOptions,
    pub libraries: ExternalLibraries<'a>,
    pub native: &'a flux_codegen::NativeLink,
    pub output: &'a Path,
    pub metadata_only: bool,
}

impl Request<'_> {
    pub(crate) fn publish(&self, destination: &Path) -> Option<Result<(), String>> {
        let cache = self.libraries.cache?;
        // Freshness has already read this output. Reject unrecorded content
        // before resolving dependencies or opening the full archive.
        let artifact = cache.read(self.output).ok()?;
        let key = artifact.library_identity();
        let mut local = *LIBRARIES
            .lock()
            .expect("library digests poisoned")
            .get(&key)?;
        let builtins = semantic::embedded_hashes().ok()?;
        // Bind both the independence proof and the expansion checksums to
        // the same metadata read, including each dependency's content hash.
        let graph = if local.expansion.is_some() {
            let paths: Vec<_> = self
                .libraries
                .externs
                .iter()
                .map(|(_, path)| path.clone())
                .collect();
            Some(
                semantic::DependencyInputs::resolve(
                    &paths,
                    &builtins,
                    self.libraries.dependency_files,
                    Some(cache),
                    ArchiveRead::Metadata,
                )
                .ok()?,
            )
        } else {
            None
        };
        let mut identities = match &graph {
            Some(graph) => graph.freshness_identities(),
            None => read_dependency_identities(self.libraries, cache, &builtins).ok()?,
        };
        let inputs = |ids: &semantic::DependencyIdentities| {
            freshness_inputs(
                self.input,
                self.options,
                self.libraries,
                CrateType::Lib,
                self.native,
                self.metadata_only,
                (builtins.clone(), ids),
            )
            .ok()
        };
        let (configuration, dependencies, _) = inputs(&identities)?;
        let parent = cache
            .independent
            .predecessor(&mut identities, !self.metadata_only)?;
        let (prior, previous, _) = inputs(&identities)?;
        let old = cache.read_resolved(self.output, ArchiveRead::Full).ok()?;
        let manifest = &old.manifest;
        if manifest.name != self.input.name
            || manifest.linkable == self.metadata_only
            || old.native_namespace().is_some() != manifest.linkable
            || manifest.dependencies != previous
        {
            return None;
        }
        if (manifest.hash, manifest.content) != key || local.bind(&prior, &previous) != key {
            return None;
        }
        let mut snapshot = old.archived_snapshot()?;
        let (published, content) = local.bind(&configuration, &dependencies);
        let change = parent.through_library(&old, content)?;
        snapshot.rebind_library(
            (&prior, &previous),
            (configuration, dependencies.clone()),
            self.input.environment.as_ref(),
        )?;
        let expansion = if let Some(graph) = graph {
            let recorded = old.archived_expansion()?;
            if Some(crate::flib::digest(recorded)) != local.expansion {
                return None;
            }
            let root = crate::flib::digest(&std::fs::read(&self.input.file).ok()?);
            let proof = graph.rebind_expansion(&identities.ordered, root, recorded)?;
            local.expansion = Some(crate::flib::digest(&proof));
            proof
        } else {
            Vec::new()
        };
        let rebound = old.rebind_archive(published, content, &dependencies, snapshot, expansion)?;
        let write = if self.metadata_only {
            crate::flib::write_check_cache
        } else {
            crate::flib::write_atomic
        };
        if let Err(error) = write(destination, rebound.bytes()) {
            return Some(Err(format!(
                "cannot write {}: {error}",
                destination.display()
            )));
        }
        cache.remember_rebound(destination, rebound);
        local.remember(published, content);
        cache.independent.record(published, change);
        Some(Ok(()))
    }
}
