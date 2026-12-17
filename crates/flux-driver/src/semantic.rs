//! Assembly of checked semantic sections into a Fluxlib archive.

mod fresh_record;
mod name_filter;
mod specialization;
mod staged_archive;

use std::path::PathBuf;
use std::sync::OnceLock;

use flux_hir::flib::{
    CrateIndices, Decode, DecodedItems, Decoder, Encode, Encoder, IdKind, IdMap, ItemArchiveLayout,
    PreparedItems,
};
use flux_hir::{CrateId, ItemTree, SourceDb};
use flux_mir::FileMir;
use flux_mir::flib::{
    ArchiveTables, DecodedArchive, DeferredMirFile, EncodedFunctionGroups, FunctionGroupReuse,
};
use flux_ty::Signatures;
use flux_ty::flib::DecodedSignatureRows;

use flux_metadata::flib::{
    self, Archive, ArchiveIndex, BoundedCache, Metadata, MetadataIndex, Section, archive_stream,
    compiler_identity,
    executable::Stamp,
    freshness::{self, Snapshot},
    observation::{Moment, Observed, Readers},
};

pub(crate) use flux_metadata::flib::archive_stream::ArchivePublication;

/// Framing and checksums are checked once against immutable artifact bytes.
#[derive(Debug)]
struct ArtifactIndex {
    archive: ArchiveIndex,
    metadata: MetadataIndex,
    read: ArchiveRead,
    linkage: Linkage,
    deferred_stamp: Option<Stamp>,
}

#[derive(Debug, Default)]
struct Linkage {
    namespace: Option<[u8; 32]>,
    object_checksum: Option<[u8; 32]>,
    /// Validated instance stream, relative to the metadata member.
    requirements: std::ops::Range<usize>,
    requirements_digest: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArchiveRead {
    Full,
    Metadata,
    SplitObjects,
}

impl ArtifactIndex {
    fn decode(bytes: &[u8]) -> Result<Self, String> {
        Self::decode_full(bytes, false)
    }

    fn decode_full(bytes: &[u8], parallel: bool) -> Result<Self, String> {
        let archive = flib::time("archive decode", || ArchiveIndex::decode(bytes))
            .map_err(|e| e.to_string())?;
        const MIN_PARALLEL_MEMBER: usize = 2 * 1024 * 1024;
        if parallel
            && archive.metadata_range().len() >= MIN_PARALLEL_MEMBER
            && let Some(object) = archive.object(bytes)
            && object.len() >= MIN_PARALLEL_MEMBER
            && let workers = flux_codegen::workers::limit().get()
            && let borrowed = (workers == 1)
                .then(|| flux_codegen::workers::borrow(std::time::Duration::ZERO))
                .flatten()
            && (workers > 1 || borrowed.is_some())
        {
            // Both checksums cover disjoint slices of the same captured
            // archive. Keep the metadata error first even if both are invalid.
            return std::thread::scope(|scope| {
                let hash = || flib::time("overlapped object checksum", || flib::digest(object));
                let worker = std::thread::Builder::new().spawn_scoped(scope, hash).ok();
                Self::from_framing_with_hash(archive, bytes, ArchiveRead::Full, || {
                    Some(worker.map_or_else(hash, |worker| {
                        worker.join().expect("archive checksum worker panicked")
                    }))
                })
            });
        }
        Self::from_framing(archive, bytes, ArchiveRead::Full)
    }

    fn from_framing(
        archive: ArchiveIndex,
        bytes: &[u8],
        read: ArchiveRead,
    ) -> Result<Self, String> {
        let object = if read == ArchiveRead::Full {
            archive.object(bytes)
        } else {
            None
        };
        Self::from_framing_with_hash(archive, bytes, read, || object.map(flib::digest))
    }

    fn from_framing_with_hash(
        archive: ArchiveIndex,
        bytes: &[u8],
        read: ArchiveRead,
        object_hash: impl FnOnce() -> Option<[u8; 32]>,
    ) -> Result<Self, String> {
        let compiler = compiler_identity()?;
        let metadata_bytes = match read {
            ArchiveRead::Full => archive.metadata(bytes),
            ArchiveRead::Metadata | ArchiveRead::SplitObjects => bytes,
        };
        let metadata = flib::time("metadata envelope", || {
            MetadataIndex::decode(metadata_bytes, compiler)
        })
        .map_err(|e| e.to_string())?;
        let mut index = Self {
            archive,
            metadata,
            read,
            linkage: Linkage::default(),
            deferred_stamp: None,
        };
        index.linkage = flib::time("linkage validation", || {
            validate_linkage(index.view(bytes), object_hash)
        })?;
        Ok(index)
    }

    fn metadata_start(&self) -> usize {
        match self.read {
            ArchiveRead::Full => self.archive.metadata_start(),
            ArchiveRead::Metadata | ArchiveRead::SplitObjects => 0,
        }
    }

    fn view<'a>(&'a self, bytes: &'a [u8]) -> ArtifactView<'a> {
        ArtifactView { bytes, index: self }
    }
}

#[derive(Clone, Copy)]
struct ArtifactView<'a> {
    bytes: &'a [u8],
    index: &'a ArtifactIndex,
}

impl<'a> ArtifactView<'a> {
    fn metadata_bytes(self) -> &'a [u8] {
        match self.index.read {
            ArchiveRead::Full => self.index.archive.metadata(self.bytes),
            ArchiveRead::Metadata | ArchiveRead::SplitObjects => self.bytes,
        }
    }

    fn section(self, tag: u32) -> Result<&'a [u8], String> {
        self.index
            .metadata
            .section(self.metadata_bytes(), tag)
            .ok_or_else(|| format!("missing flux metadata section {tag}"))
    }

    fn requirements(self) -> &'a [u8] {
        &self.metadata_bytes()[self.index.linkage.requirements.clone()]
    }

    fn object(self) -> Option<&'a [u8]> {
        (self.index.read == ArchiveRead::Full)
            .then(|| self.index.archive.object(self.bytes))
            .flatten()
    }

    fn has_object(self) -> bool {
        self.index.archive.has_object()
    }

    fn checked_hir(self) -> Option<CheckedHir> {
        std::env::var_os("FLUX_EXPERIMENT_CHECK_ADDITIONS")?;
        let range = self.index.metadata.section_range(3)?;
        let digest = *blake3::hash(self.metadata_bytes().get(range.clone())?).as_bytes();
        let start = self.index.archive.metadata_start();
        Some(CheckedHir {
            bytes: start + range.start..start + range.end,
            digest,
        })
    }
}

/// An exact crate identity already present in a compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependency {
    pub krate: CrateId,
    /// What dependents use: the crate hash, or its interface hash.
    pub hash: [u8; 32],
    /// The crate hash, which changes with any of its code.
    pub content: [u8; 32],
    /// A producer's native symbol namespace, when it differs from `hash`.
    pub native_namespace: Option<[u8; 32]>,
    /// See [`Manifest::immutable`]. The compiler's own libraries are.
    pub immutable: bool,
    pub indices: CrateIndices,
    /// Its items by name, if the artifact has them. See [`crate_rows`].
    pub rows: Option<flux_hir::flib::CrateRows>,
}

impl Dependency {
    /// A library that the compiler provides.
    fn embedded(index: usize, hash: [u8; 32], indices: CrateIndices) -> Self {
        Self {
            krate: CrateId(index as u32),
            hash,
            content: hash,
            native_namespace: None,
            immutable: true,
            indices,
            rows: None,
        }
    }

    pub(crate) fn native_identity(&self) -> (CrateId, [u8; 32]) {
        (self.krate, self.native_namespace.unwrap_or(self.hash))
    }
}

/// A decoded dependency's reusable object and identity.
#[derive(Debug)]
pub struct Loaded {
    pub dependency: Dependency,
    pub object: Option<Vec<u8>>,
    pub required_instances: Vec<flux_ty::Instance>,
}

/// Identities for a source graph sharing an optional native built-in object.
pub fn graph_hashes(items: &ItemTree) -> Result<Vec<(CrateId, [u8; 32])>, String> {
    let mut dependencies: Vec<_> =
        flux_metadata::builtins::crate_hashes(items, compiler_identity()?)
            .into_iter()
            .map(|(krate, hash)| Dependency {
                krate,
                hash,
                content: hash,
                native_namespace: None,
                immutable: true,
                indices: CrateIndices::collect(items, krate),
                rows: None,
            })
            .collect();
    for (index, data) in items.crates.iter().enumerate() {
        if data.root.into_raw() < items.core.modules {
            continue;
        }
        let krate = CrateId(index as u32);
        let hash = crate_hash(items, krate, &dependencies, &[])?;
        dependencies.push(Dependency {
            krate,
            hash,
            content: hash,
            native_namespace: None,
            immutable: false,
            indices: CrateIndices::collect(items, krate),
            rows: None,
        });
    }
    Ok(dependencies
        .into_iter()
        .map(|d| (d.krate, d.hash))
        .collect())
}

/// Computes a crate identity from its source inputs and exact dependency identities.
pub fn crate_hash(
    items: &ItemTree,
    krate: CrateId,
    dependencies: &[Dependency],
    configuration: &[u8],
) -> Result<[u8; 32], String> {
    crate_hash_with_indices(
        items,
        krate,
        &CrateIndices::collect(items, krate),
        dependencies,
        configuration,
    )
}

pub(crate) fn crate_hash_with_indices(
    items: &ItemTree,
    krate: CrateId,
    indices: &CrateIndices,
    dependencies: &[Dependency],
    configuration: &[u8],
) -> Result<[u8; 32], String> {
    Ok(source_hash(items, krate, indices, dependencies, configuration, None)?.hash)
}

/// Names in the local part use the archive's dependency slots. Binding
/// their identities separately lets a daemon reuse this digest without
/// retaining the source, macro token streams or encoded interface.
#[derive(Clone, Copy)]
pub(crate) struct LocalHash([u8; 32]);

impl LocalHash {
    pub(crate) fn bind(
        self,
        configuration: &[u8],
        dependencies: impl IntoIterator<Item = [u8; 32]>,
    ) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(self.0);
        hash.update((configuration.len() as u64).to_le_bytes());
        hash.update(configuration);
        for dependency in dependencies {
            hash.update(dependency);
        }
        hash.finalize().into()
    }
}

pub(crate) struct SourceHash {
    pub hash: [u8; 32],
    pub local: LocalHash,
}

/// Replaying a prior root text is only useful for verifying an edit. All
/// other sources, expansion observations and configuration remain current.
pub(crate) fn source_hash(
    items: &ItemTree,
    krate: CrateId,
    indices: &CrateIndices,
    dependencies: &[Dependency],
    configuration: &[u8],
    prior_root: Option<&str>,
) -> Result<SourceHash, String> {
    let mut e = Encoder::new();
    let encode = |result: Result<(), flux_hir::flib::Error>| result.map_err(|e| e.to_string());
    encode("FLIB-CRATE-ID-v3".encode(&mut e))?;
    encode(compiler_identity()?.as_slice().encode(&mut e))?;
    let data = items
        .crates
        .get(krate.0 as usize)
        .ok_or("invalid crate identity")?;
    encode(data.name.encode(&mut e))?;
    encode(data.edition.encode(&mut e))?;
    encode(data.compilation_dir.encode(&mut e))?;
    encode(data.environment.as_deref().encode(&mut e))?;
    encode(data.cfg.as_deref().encode(&mut e))?;
    let mut sources = Vec::new();
    for &index in &indices.files {
        let file = items
            .files
            .get(&flux_hir::FileId(index))
            .ok_or("missing crate source")?;
        if file.expansion_of.is_none() {
            let text = if items.modules[data.root].file.0 == index {
                prior_root.unwrap_or_else(|| file.text())
            } else {
                file.text()
            };
            sources.push((&file.path, text));
        }
    }
    encode(sources.encode(&mut e))?;
    // Observations are a hash input, not one bounded metadata record.
    // Digest the complete stream before encoding it in the crate identity.
    let mut slots: Vec<_> = dependencies.iter().collect();
    if data.package.is_none() {
        // Standalone callers may supply externs in any order, even before
        // deduplicating by hash. Break ties consistently within this graph.
        slots.sort_by_key(|d| (d.hash, d.krate.0));
    }
    data.with_tracked_inputs(|tracked| {
        let observations =
            expansion_observations(items, krate, indices, &slots, &tracked.macro_outputs)?;
        encode(flib::digest(&observations).as_slice().encode(&mut e))?;
        let files: Vec<_> = tracked
            .files
            .iter()
            .map(|(path, hash)| (path, hash.as_slice()))
            .collect();
        encode(files.encode(&mut e))?;
        encode(tracked.environment.encode(&mut e))
    })?;
    let mut aliases = Vec::new();
    for (alias, krate) in &data.dependencies {
        let slot = slots
            .iter()
            .position(|d| d.krate == *krate)
            .ok_or("missing dependency identity")?;
        aliases.push((alias.as_str(), slot));
    }
    aliases.sort();
    encode(aliases.encode(&mut e))?;
    let local = LocalHash(flib::digest(&e.into_bytes()));
    Ok(SourceHash {
        hash: local.bind(configuration, slots.iter().map(|d| d.hash)),
        local,
    })
}

// Host macros can observe undeclared inputs. Hash their actual tokens and
// hygiene, with process-local source and context IDs remapped canonically.
fn expansion_observations(
    items: &ItemTree,
    krate: CrateId,
    own: &CrateIndices,
    dependencies: &[&Dependency],
    macro_outputs: &[Vec<flux_hir::ProcMacroToken>],
) -> Result<Vec<u8>, String> {
    // The embedded macros are implicit imports. Compiler identity already
    // covers them, even for callers that supply no explicit dependencies.
    let mut implicit: Vec<_> = items
        .crates
        .iter()
        .enumerate()
        .filter(|(index, data)| {
            let id = CrateId(*index as u32);
            id != krate
                && data.root.into_raw() < items.core.modules
                && !dependencies.iter().any(|d| d.krate == id)
        })
        .collect();
    implicit.sort_by_key(|(_, data)| data.name.as_str());
    let mut ids =
        IdMap::for_dependencies(dependencies.len() + implicit.len()).map_err(|e| e.to_string())?;
    own.add_origin_mapping(&mut ids, krate, 0)
        .map_err(|e| e.to_string())?;
    for (slot, dependency) in dependencies.iter().enumerate() {
        dependency
            .indices
            .add_origin_mapping(&mut ids, dependency.krate, (slot + 1) as u32)
            .map_err(|e| e.to_string())?;
    }
    for (offset, (index, _)) in implicit.into_iter().enumerate() {
        let id = CrateId(index as u32);
        CrateIndices::collect(items, id)
            .add_origin_mapping(&mut ids, id, (dependencies.len() + offset + 1) as u32)
            .map_err(|e| e.to_string())?;
    }
    let mut e = Encoder::with_ids(ids);
    for &raw in &own.files {
        let file = items
            .files
            .get(&flux_hir::FileId(raw))
            .ok_or("missing expansion source")?;
        if file.expansion_of.is_none() {
            continue;
        }
        file.text().encode(&mut e).map_err(|e| e.to_string())?;
        for token in file.parse.root().tokens() {
            token
                .lexical_kind()
                .encode(&mut e)
                .map_err(|e| e.to_string())?;
            token.edition().encode(&mut e).map_err(|e| e.to_string())?;
            token
                .tree()
                .token_origin(token.index())
                .encode(&mut e)
                .map_err(|e| e.to_string())?;
        }
    }
    macro_outputs.encode(&mut e).map_err(|e| e.to_string())?;
    Ok(e.into_bytes())
}

/// One checked crate and the identities needed to encode it.
#[derive(Debug)]
pub struct CheckedCrate<'a> {
    pub items: &'a ItemTree,
    pub sigs: &'a Signatures,
    pub mir: &'a FileMir,
    pub krate: CrateId,
    /// What dependents see: the crate hash, or its [`interface_hash`].
    pub hash: [u8; 32],
    /// The crate hash, which decides whether this artifact can be reused.
    pub content: [u8; 32],
    pub dependencies: &'a [Dependency],
    /// See [`Manifest::immutable`].
    pub immutable: bool,
    pub object: Option<Vec<u8>>,
    pub required_instances: &'a [flux_ty::Instance],
    pub freshness: Option<&'a Snapshot>,
}

/// Writes already checked metadata. This function never checks or lowers source.
pub fn write_checked(checked: CheckedCrate<'_>) -> Result<Vec<u8>, String> {
    let indices = CrateIndices::collect(checked.items, checked.krate);
    write_checked_with_indices(checked, &indices, &[], &std::sync::OnceLock::new(), None)
}

pub(crate) fn write_checked_with_indices(
    checked: CheckedCrate<'_>,
    indices: &CrateIndices,
    checked_dependencies: &[u8],
    function_summary: &std::sync::OnceLock<Option<flux_mir::imported::FunctionSummary>>,
    native_namespace: Option<[u8; 32]>,
) -> Result<Vec<u8>, String> {
    let archive = encode_checked_sections(
        &checked,
        indices,
        function_summary,
        PriorSections::default(),
        false,
        native_namespace,
        None,
    )?
    .archive(checked.object, checked.freshness, checked_dependencies)?;
    archive.encode().map_err(|e| e.to_string())
}

/// Encoded sections shared by the pipeline's metadata-only archive and
/// the final linkable archive for the same checked crate.
pub(crate) struct CheckedSections {
    metadata: Metadata,
    target: String,
    requirements: Vec<u8>,
    mir_groups: Option<EncodedFunctionGroups>,
    native_namespace: Option<[u8; 32]>,
}

/// An encoded linkage list from a successful build with the same item mapping.
pub(crate) struct EncodedRequirements {
    instances: Box<[flux_ty::Instance]>,
    bytes: Box<[u8]>,
}

pub(crate) struct EncodedMirGroups {
    bytes: Vec<u8>,
    groups: EncodedFunctionGroups,
}

pub(crate) struct MirGroupEdit {
    pub previous: EncodedMirGroups,
    pub changed: std::collections::BTreeSet<flux_hir::FunctionId>,
    pub changed_closures: Option<std::collections::BTreeSet<flux_hir::FunctionId>>,
}

#[derive(Default)]
pub(crate) struct PriorSections {
    pub(crate) requirements: Option<EncodedRequirements>,
    pub(crate) mir: Option<MirGroupEdit>,
    pub(crate) declarations: EncodedDeclarations,
}

#[derive(Default)]
pub(crate) struct EncodedDeclarations {
    pub(crate) signatures: Option<Vec<u8>>,
    pub(crate) summary: Option<Vec<u8>>,
}

impl CheckedSections {
    /// Sets the hash that dependents see, if it was not known when the
    /// sections of `checked` were encoded.
    pub(crate) fn publish_as(&mut self, checked: &CheckedCrate<'_>) -> Result<(), String> {
        let identity = encode_identity(
            checked.items.crates[checked.krate.0 as usize].name.as_str(),
            checked.hash,
            checked.dependencies.iter().map(|d| d.hash),
            checked.content,
            checked.immutable,
        )
        .map_err(|e| e.to_string())?;
        self.metadata.sections[0].bytes = identity.into_bytes();
        Ok(())
    }

    /// Stores the crate's items by name, for the executables that compile
    /// them.
    pub(crate) fn set_rows(&mut self, rows: &flux_hir::flib::CrateRows) {
        self.metadata.sections[6].bytes = rows.as_bytes().to_vec();
    }

    pub(crate) fn archive(
        &mut self,
        object: Option<Vec<u8>>,
        freshness: Option<&Snapshot>,
        checked_dependencies: &[u8],
    ) -> Result<Archive, String> {
        let checksum = flib::time("object checksum write", || {
            object.as_ref().map(|bytes| flib::digest(bytes))
        });
        self.finish_metadata(checksum, freshness, checked_dependencies)?;
        let metadata = self.metadata.encode().map_err(|e| e.to_string())?;
        Ok(Archive { metadata, object })
    }

    pub(crate) fn encode_pipeline_archive(&mut self) -> Result<Vec<u8>, String> {
        self.finish_metadata(None, None, &[])?;
        archive_stream::encode_metadata(&self.metadata)
    }

    pub(crate) fn write_streamed_archive(
        &mut self,
        path: &std::path::Path,
        objects: Option<&[Vec<u8>]>,
        freshness: Option<&Snapshot>,
        checked_dependencies: &[u8],
        announce_stage: Option<ArchivePublication<'_>>,
    ) -> Result<(), String> {
        let objects = objects
            .map(archive_stream::Objects::new)
            .transpose()
            .map_err(|error| error.to_string())?;
        #[cfg(unix)]
        if let Some(objects) = objects.as_ref()
            && flux_codegen::workers::limit().get() > 1
            && std::env::var_os("FLUX_EXPERIMENT_OVERLAP_ARCHIVE_WRITE").is_some()
            && objects.encoded_len() >= 1024 * 1024
        {
            // The checksum is always 32 bytes, so its value cannot move the
            // object member. Encode the freshness sections only once.
            self.finish_metadata(Some([0; 32]), freshness, checked_dependencies)?;
            return archive_stream::write_overlapping(
                path,
                &self.metadata,
                objects,
                announce_stage,
                |checksum| self.encode_linkage(Some(checksum)),
            )
            .map_err(|error| format!("cannot write {}: {error}", path.display()));
        }
        #[cfg(not(unix))]
        let _ = announce_stage;
        let checksum = flib::time("object checksum write", || {
            objects.as_ref().map(archive_stream::Objects::checksum)
        });
        self.finish_metadata(checksum, freshness, checked_dependencies)?;
        archive_stream::write_atomic(path, &self.metadata, objects.as_ref())
            .map_err(|error| format!("cannot write {}: {error}", path.display()))
    }

    fn finish_metadata(
        &mut self,
        checksum: Option<[u8; 32]>,
        freshness: Option<&Snapshot>,
        checked_dependencies: &[u8],
    ) -> Result<(), String> {
        // The section vector stores tags 1 through 9 in order.
        self.metadata.sections[1].bytes = freshness
            .map(Snapshot::to_bytes)
            .transpose()?
            .unwrap_or_default();
        self.metadata.sections[3].bytes = checked_dependencies.to_vec();
        self.metadata.sections[8].bytes = self.encode_linkage(checksum)?;
        Ok(())
    }

    fn encode_linkage(&self, checksum: Option<[u8; 32]>) -> Result<Vec<u8>, String> {
        let mut linkage = Encoder::new();
        (2u32, &self.target, checksum.map(|hash| hash.to_vec()))
            .encode(&mut linkage)
            .map_err(|e| e.to_string())?;
        linkage
            .blob(&self.requirements)
            .map_err(|e| e.to_string())?;
        if let Some(namespace) = self.native_namespace {
            namespace
                .as_slice()
                .encode(&mut linkage)
                .map_err(|e| e.to_string())?;
        }
        Ok(linkage.into_bytes())
    }

    pub(crate) fn retain_requirements(
        self,
        instances: Vec<flux_ty::Instance>,
    ) -> Option<EncodedRequirements> {
        const MAX_BYTES: usize = 8 * 1024 * 1024;
        let size = self.requirements.len() + std::mem::size_of_val(instances.as_slice());
        (size <= MAX_BYTES).then(|| EncodedRequirements {
            instances: instances.into_boxed_slice(),
            bytes: self.requirements.into_boxed_slice(),
        })
    }

    pub(crate) fn mir_group_counts(&self) -> Option<(usize, usize)> {
        self.mir_groups
            .as_ref()
            .map(EncodedFunctionGroups::group_counts)
    }

    pub(crate) fn closure_group_counts(&self) -> Option<(usize, usize)> {
        self.mir_groups.as_ref()?.closure_group_counts()
    }

    pub(crate) fn take_mir_groups(&mut self) -> Option<EncodedMirGroups> {
        const MAX_BYTES: usize = 8 * 1024 * 1024;
        let groups = self.mir_groups.take()?;
        let bytes = &mut self.metadata.sections[7].bytes;
        (bytes.capacity() <= MAX_BYTES).then(|| EncodedMirGroups {
            bytes: std::mem::take(bytes),
            groups,
        })
    }

    pub(crate) fn take_declarations(&mut self) -> EncodedDeclarations {
        const MAX_BYTES: usize = 2 * 1024 * 1024;
        let take = |section: &mut Section| {
            (section.bytes.capacity() <= MAX_BYTES).then(|| std::mem::take(&mut section.bytes))
        };
        EncodedDeclarations {
            signatures: take(&mut self.metadata.sections[4]),
            summary: take(&mut self.metadata.sections[5]),
        }
    }
}

fn encode_identity(
    name: &str,
    hash: [u8; 32],
    dependencies: impl Iterator<Item = [u8; 32]>,
    content: [u8; 32],
    immutable: bool,
) -> Result<Encoder, flux_hir::flib::Error> {
    let mut identity = Encoder::new();
    name.encode(&mut identity)?;
    hash.as_slice().encode(&mut identity)?;
    let hashes: Vec<_> = dependencies.map(|hash| hash.to_vec()).collect();
    hashes.encode(&mut identity)?;
    content.as_slice().encode(&mut identity)?;
    immutable.encode(&mut identity)?;
    Ok(identity)
}

/// Encodes the checked crate. Reused requirements must use the same artifact
/// ID mapping as the current crate.
pub(crate) fn encode_checked_sections(
    checked: &CheckedCrate<'_>,
    indices: &CrateIndices,
    function_summary: &std::sync::OnceLock<Option<flux_mir::imported::FunctionSummary>>,
    previous: PriorSections,
    retain_mir: bool,
    native_namespace: Option<[u8; 32]>,
    artifact_mapping: Option<IdMap>,
) -> Result<CheckedSections, String> {
    let CheckedCrate {
        items,
        sigs,
        mir,
        krate,
        hash,
        content,
        dependencies,
        required_instances,
        ..
    } = *checked;
    let ids = flib::time("artifact ID mapping", || {
        artifact_mapping.map_or_else(|| artifact_ids(indices, krate, dependencies), Ok)
    })?;
    let mut identity = encode_identity(
        items.crates[krate.0 as usize].name.as_str(),
        hash,
        dependencies.iter().map(|d| d.hash),
        content,
        checked.immutable,
    )
    .map_err(|e| e.to_string())?;
    let encode_summary = |ids| {
        flib::time("function summary encode", || {
            let mut encoder = Encoder::with_ids(ids);
            if let Some(summary) = function_summary.get_or_init(|| {
                flux_mir::imported::FunctionSummary::collect(mir, items, &indices.functions)
            }) && summary.encode(&mut encoder).is_ok()
            {
                encoder.into_bytes()
            } else {
                Vec::new()
            }
        })
    };
    let PriorSections {
        requirements: previous_requirements,
        mir: previous_mir,
        declarations: previous_declarations,
    } = previous;
    let bodies_ids = ids.clone();
    // Each section has reference tables of its own, so the bodies can be
    // written beside the rest.
    let (bodies, declarations) = flux_hir::workers::join(
        || {
            let mut bodies = Encoder::with_ids(bodies_ids);
            let mir_groups = flib::time("MIR encode", || {
                let encoded = if retain_mir {
                    let previous = previous_mir.as_ref().map(|edit| FunctionGroupReuse {
                        bytes: &edit.previous.bytes,
                        groups: &edit.previous.groups,
                        changed: &edit.changed,
                        changed_closures: edit.changed_closures.as_ref(),
                    });
                    mir.encode_crate_flib_reusing(&mut bodies, items, sigs, previous)
                } else {
                    mir.encode_crate_flib(&mut bodies, true, items, sigs)
                        .map(|()| None)
                };
                if let Ok(groups) = encoded {
                    if groups
                        .as_ref()
                        .is_some_and(EncodedFunctionGroups::reused_tail)
                    {
                        flib::time("reused MIR constants", || ());
                    }
                    return Ok(groups);
                }
                // Restarted allocation tables can require more space than a
                // single stream when functions share a large constant.
                bodies = Encoder::with_ids(std::mem::take(&mut bodies.ids));
                mir.encode_crate_flib(&mut bodies, false, items, sigs)?;
                Ok::<_, flux_hir::flib::Error>(None)
            })
            .map_err(|e| e.to_string())?;
            Ok::<_, String>((bodies, mir_groups))
        },
        || {
            let mut names = Encoder::with_ids(ids);
            flib::time("HIR encode", || {
                flux_hir::flib::write_items_with_indices(items, krate, indices, &mut names)
            })
            .map_err(|e| names.describe(&e, items))?;
            let ids = std::mem::take(&mut names.ids);
            let (ids, types) = if let Some(bytes) = previous_declarations.signatures {
                flib::time("reused encoded signatures", || (ids, bytes))
            } else {
                let mut types = Encoder::with_ids(ids);
                flib::time("signature encode", || sigs.encode_flib(&mut types))
                    .map_err(|e| types.describe(&e, items))?;
                (std::mem::take(&mut types.ids), types.into_bytes())
            };
            let requirements = previous_requirements.and_then(|old| {
                flib::time("object requirements lookup", || {
                    (old.instances.as_ref() == required_instances).then_some(old.bytes)
                })
            });
            let (ids, requirements) = if let Some(bytes) = requirements {
                flib::time("reused object requirements", || (ids, bytes.into_vec()))
            } else {
                flib::time("object requirements encode", || {
                    flib::time("object requirements validation", || {
                        validate_required_instances(items, required_instances)
                    })?;
                    let mut encoder = Encoder::with_ids(ids);
                    required_instances
                        .encode(&mut encoder)
                        .map_err(|e| e.to_string())?;
                    let ids = std::mem::take(&mut encoder.ids);
                    Ok::<_, String>((ids, encoder.into_bytes()))
                })?
            };
            let summary = if let Some(bytes) = previous_declarations.summary {
                flib::time("reused encoded function summary", || bytes)
            } else {
                encode_summary(ids)
            };
            Ok::<_, String>((names, types, requirements, summary))
        },
    );
    let (mut names, types, requirements, summary) = declarations?;
    let (mut bodies, mir_groups) = bodies?;
    let mut summary = Some(summary);
    let mut types = Some(types);
    let sections = (1..=9)
        .map(|tag| Section {
            tag,
            bytes: match tag {
                1 => identity_bytes(&mut identity),
                3 => identity_bytes(&mut names),
                5 => types.take().unwrap_or_default(),
                6 => summary.take().unwrap_or_default(),
                8 => identity_bytes(&mut bodies),
                _ => Vec::new(),
            },
        })
        .collect();
    Ok(CheckedSections {
        metadata: Metadata {
            compiler: compiler_identity()?,
            sections,
        },
        target: artifact_target()?,
        requirements,
        mir_groups,
        native_namespace,
    })
}
pub(crate) fn artifact_ids(
    indices: &CrateIndices,
    krate: CrateId,
    dependencies: &[Dependency],
) -> Result<IdMap, String> {
    let mut ids = IdMap::for_dependencies(dependencies.len()).map_err(|e| e.to_string())?;
    indices
        .add_mapping(&mut ids, krate, 0)
        .map_err(|e| e.to_string())?;
    for (i, dep) in dependencies.iter().enumerate() {
        dep.indices
            .add_mapping(&mut ids, dep.krate, (i + 1) as u32)
            .map_err(|e| e.to_string())?;
    }
    Ok(ids)
}

pub(crate) struct LibraryInterface {
    pub(crate) hash: [u8; 32],
    pub(crate) local: LocalHash,
    pub(crate) source_ends: Option<Vec<(flux_hir::FileId, u32)>>,
}

/// What the dependents of a library do with it. See [`interface_hash`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dependents {
    /// They only check against it. An executable that compiles the whole
    /// program from it also goes by [`Dependency::content`].
    Check,
    /// They compile their own copies of its generic functions and closures.
    Compile,
}

/// Hashes what a dependent compiled without optimization reads from a
/// library: its items and signatures without source positions, its constants
/// and the functions that constant evaluation can call, and its dependencies'
/// interface hashes. An edit to a body can keep the hash and reuse dependents.
///
/// A check of a dependent also reads the bodies that construct a coroutine,
/// and can name the closures of functions that return `impl Trait`.
///
/// For [`Dependents::Compile`], the hash covers all closures and the bodies
/// that `instantiated` selects, with source positions where they can affect
/// code: a built program compiles every dependency's outstanding generic
/// instances, closures included.
///
/// Optimized dependents also copy small function bodies and query others,
/// so they use the crate hash instead.
pub(crate) fn interface_hash(
    checked: &CheckedCrate<'_>,
    (indices, ids): (&CrateIndices, IdMap),
    configuration: &[u8],
    function_summary: &std::sync::OnceLock<Option<flux_mir::imported::FunctionSummary>>,
    instantiated: impl Fn(flux_hir::FunctionId) -> bool,
    dependents: Dependents,
    track_positions: bool,
) -> Result<LibraryInterface, String> {
    use flux_hir::flib::{Positions, SourceLines};
    use flux_ty::ClosureOwner;
    let CheckedCrate {
        items,
        sigs,
        mir,
        krate,
        dependencies,
        ..
    } = *checked;
    let error = |e: flux_hir::flib::Error| e.to_string();
    let mut e = Encoder::new();
    let version = match dependents {
        Dependents::Check => "flux-checked-interface-v1",
        Dependents::Compile => "flux-interface-v4",
    };
    version.encode(&mut e).map_err(error)?;
    compiler_identity()?
        .as_slice()
        .encode(&mut e)
        .map_err(error)?;
    items.crates[krate.0 as usize]
        .name
        .encode(&mut e)
        .map_err(error)?;
    let mut ids = ids;
    let declared = match dependents {
        Dependents::Check => {
            ids.hide(indices, &indices.tables().map(|(kind, _)| kind));
            std::borrow::Cow::Owned(indices.declared())
        }
        Dependents::Compile => std::borrow::Cow::Borrowed(indices),
    };
    let hash_declarations = {
        let ids = ids.clone();
        || {
            let mut section = Encoder::with_ids(ids);
            section.positions = Positions::Omitted;
            flux_hir::flib::write_items_with_indices(items, krate, &declared, &mut section)
                .and_then(|()| sigs.encode_flib(&mut section))
                .map_err(|e| section.describe(&e, items))?;
            Ok::<_, String>(flib::digest(&section.into_bytes()))
        }
    };
    let mut lines = SourceLines::new(items, &indices.files);
    if track_positions {
        lines.track_offsets();
    }
    let lines = std::sync::Arc::new(lines);
    let file = |owner| match owner {
        ClosureOwner::Function(f) => items.functions[f].loc.file,
        ClosureOwner::Const(c) => items.consts[c].loc.file,
    };
    let hash_checked = |mut section: Encoder| {
        let coroutines = flux_mir::coroutine_owners(items, mir, |owner| match owner {
            ClosureOwner::Function(f) => section.ids.contains_owned(IdKind::Function, f.into_raw()),
            ClosureOwner::Const(_) => false,
        });
        let read = |function| {
            items.functions[function].is_const
                || coroutines.contains(&ClosureOwner::Function(function))
        };
        let named_closures = |function| {
            let data = &items.functions[function];
            read(function) || data.is_async || !data.opaques.is_empty()
        };
        mir.encode_interface(
            &mut section,
            read,
            named_closures,
            Some((items, sigs)),
            |owner, body| match evaluates_location(items, body) {
                true => Positions::Lines(lines.clone(), file(owner)),
                false => Positions::Omitted,
            },
        )
        .map_err(error)?;
        Ok::<_, String>(section)
    };
    let hash_compiled = |mut section: Encoder| {
        if let Some(summary) = function_summary.get_or_init(|| {
            flux_mir::imported::FunctionSummary::collect(mir, items, &indices.functions)
        }) {
            summary.encode(&mut section).map_err(error)?;
        }
        let uses_source_positions = flux_codegen::closure_source_positions(items);
        mir.encode_interface(
            &mut section,
            &instantiated,
            |_| true,
            Some((items, sigs)),
            |owner, body| {
                if let ClosureOwner::Function(f) = owner {
                    let function = &items.functions[f];
                    if !instantiated(f)
                        && !function.const_unstable
                        && !function.is_async
                        && function.opaques.is_empty()
                        && !uses_source_positions(body)
                    {
                        return Positions::Omitted;
                    }
                }
                Positions::Lines(lines.clone(), file(owner))
            },
        )
        .map_err(error)?;
        Ok::<_, String>(section)
    };
    let hash_code = || {
        let mut section = Encoder::with_ids(ids);
        section.positions = Positions::Omitted;
        let mut section = match dependents {
            Dependents::Check => hash_checked(section)?,
            Dependents::Compile => hash_compiled(section)?,
        };
        // A call through a pointer reports a `#[track_caller]` function's
        // definition as its location. Only its own code has that location,
        // unless constant evaluation makes the call.
        for &index in &declared.functions {
            let function = &items.functions[flux_hir::FunctionId::from_raw(index)];
            if function.track_caller && (dependents == Dependents::Compile || function.is_const) {
                section.positions = Positions::Lines(lines.clone(), function.loc.file);
                function.def_range.encode(&mut section).map_err(error)?;
            }
        }
        Ok::<_, String>(flib::digest(&section.into_bytes()))
    };
    let (code, declarations) = flux_hir::workers::join(hash_code, hash_declarations);
    for digest in [declarations?, code?] {
        digest.as_slice().encode(&mut e).map_err(error)?;
    }
    let local = LocalHash(flib::digest(&e.into_bytes()));
    Ok(LibraryInterface {
        hash: local.bind(configuration, dependencies.iter().map(|d| d.hash)),
        local,
        source_ends: lines.encoded_offsets(),
    })
}

/// Whether evaluating `body` can give a value that depends on where it is
/// written: `Location::caller` gives the place of a call. Other functions of
/// the compiler's libraries only show that place when they panic, which is an
/// error in a constant.
pub(crate) fn evaluates_location(items: &ItemTree, body: &flux_mir::Body) -> bool {
    !body.inline_constants.is_empty()
        || body
            .blocks
            .values()
            .any(|block| match block.terminator.kind {
                flux_mir::TerminatorKind::Call { func, .. } => {
                    let callee = &items.functions[func];
                    let library = func.index() < items.core.functions as usize;
                    callee.intrinsic == Some(flux_hir::Intrinsic::CallerLocation)
                        || matches!(callee.owner, Some(flux_hir::Owner::Trait(_)))
                        || callee.track_caller && (!library || callee.name.as_str() == "caller")
                }
                flux_mir::TerminatorKind::CallIndirect { .. } => true,
                _ => false,
            })
}

fn identity_bytes(e: &mut Encoder) -> Vec<u8> {
    std::mem::take(e).into_bytes()
}

/// Loads semantic records into caller-owned staging state. Discard staging on failure.
pub fn load_checked(
    bytes: &[u8],
    db: &mut SourceDb,
    items: &mut ItemTree,
    sigs: &mut Signatures,
    mir: &mut FileMir,
    dependencies: &[Dependency],
) -> Result<Loaded, String> {
    let index = ArtifactIndex::decode(bytes)?;
    load_checked_with_resolver(
        index.view(bytes),
        db,
        items,
        sigs,
        mir,
        dependencies,
        std::sync::Arc::new(flux_proc_macro_host::FlibHostResolver::default()),
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn load_checked_with_resolver(
    artifact: ArtifactView<'_>,
    db: &mut SourceDb,
    items: &mut ItemTree,
    sigs: &mut Signatures,
    mir: &mut FileMir,
    dependencies: &[Dependency],
    resolver: std::sync::Arc<dyn flux_hir::ProcMacroResolver>,
    append_indexes: bool,
) -> Result<Loaded, String> {
    let (dependency, ids) = load_hir(artifact, db, items, dependencies, resolver)?;
    let ir = load_ir(artifact, items, sigs, mir, &dependency, ids, append_indexes)?;
    Ok(Loaded {
        dependency,
        object: artifact.object().map(<[u8]>::to_vec),
        required_instances: ir.required_instances,
    })
}

fn load_hir(
    artifact: ArtifactView<'_>,
    db: &mut SourceDb,
    items: &mut ItemTree,
    dependencies: &[Dependency],
    resolver: std::sync::Arc<dyn flux_hir::ProcMacroResolver>,
) -> Result<(Dependency, IdMap), String> {
    let dependency = |hash: &[u8; 32]| {
        dependencies
            .iter()
            .find(|dep| &dep.hash == hash)
            .map(|dep| (dep.krate, &dep.indices))
    };
    flib::time("HIR decode and append", || {
        prepare_hir(
            artifact,
            dependency,
            resolver,
            &mut ItemArchiveLayout::new(items),
            db,
        )?
        .decode()?
        .append(items, db)
    })
}

/// `error`, with where reading `section` stopped.
fn located(error: &flux_hir::flib::Error, at: &Decoder<'_>, section: &str) -> String {
    format!("{error} at byte {} of the {section} records", at.position())
}

fn prepare_hir<'a, 'dep>(
    artifact: ArtifactView<'a>,
    dependency: impl Fn(&[u8; 32]) -> Option<(CrateId, &'dep CrateIndices)>,
    resolver: std::sync::Arc<dyn flux_hir::ProcMacroResolver>,
    layout: &mut ItemArchiveLayout,
    db: &mut SourceDb,
) -> Result<PreparedHir<'a>, String> {
    let section = |tag| artifact.section(tag);
    let mut identity = Decoder::new(section(1)?);
    let name = flux_intern::Symbol::decode(&mut identity).map_err(|e| e.to_string())?;
    let hash = decode_hash(&mut identity)?;
    let hashes = Vec::<Vec<u8>>::decode(&mut identity).map_err(|e| e.to_string())?;
    let content = decode_hash(&mut identity)?;
    let immutable = bool::decode(&mut identity).map_err(|e| e.to_string())?;
    identity.finish().map_err(|e| e.to_string())?;
    let mut ids = IdMap::for_dependencies(hashes.len()).map_err(|e| e.to_string())?;
    for (i, hash) in hashes.iter().enumerate() {
        let hash: [u8; 32] = hash
            .as_slice()
            .try_into()
            .map_err(|_| "invalid dependency hash")?;
        let (krate, indices) =
            dependency(&hash).ok_or("flux dependency identity mismatch; rebuild the artifact")?;
        indices
            .add_decode_mapping(&mut ids, krate, (i + 1) as u32)
            .map_err(|e| e.to_string())?;
    }
    let mut names = Decoder::with_ids(section(3)?, ids);
    names.set_proc_macro_resolver(resolver);
    let prepared = layout
        .prepare(db, &mut names)
        .map_err(|e| located(&e, &names, "item"))?;
    Ok(PreparedHir {
        name,
        hash,
        content,
        native_namespace: artifact.index.linkage.namespace,
        immutable,
        names,
        prepared,
    })
}

struct PreparedHir<'a> {
    name: flux_intern::Symbol,
    hash: [u8; 32],
    content: [u8; 32],
    native_namespace: Option<[u8; 32]>,
    immutable: bool,
    names: Decoder<'a>,
    prepared: PreparedItems<'a>,
}

struct DecodedHir<'a> {
    header: (flux_intern::Symbol, [u8; 32], [u8; 32]),
    native_namespace: Option<[u8; 32]>,
    immutable: bool,
    names: Decoder<'a>,
    records: DecodedItems,
}

impl<'a> PreparedHir<'a> {
    fn decode(mut self) -> Result<DecodedHir<'a>, String> {
        let records = self.prepared.decode(&mut self.names).map_err(|e| {
            self.names
                .proc_macro_error()
                .map_or_else(|| located(&e, &self.names, "item"), str::to_owned)
        })?;
        Ok(DecodedHir {
            header: (self.name, self.hash, self.content),
            native_namespace: self.native_namespace,
            immutable: self.immutable,
            names: self.names,
            records,
        })
    }
}

impl DecodedHir<'_> {
    fn append(
        self,
        items: &mut ItemTree,
        db: &mut SourceDb,
    ) -> Result<(Dependency, IdMap), String> {
        let (krate, indices) = self
            .records
            .append(items, db, &self.names.ids)
            .map_err(|e| e.to_string())?;
        self.names.finish().map_err(|e| e.to_string())?;
        let (name, hash, content) = self.header;
        if items.crates[krate.0 as usize].name != name {
            return Err("inconsistent flux crate identity".into());
        }
        Ok((
            Dependency {
                krate,
                hash,
                content,
                native_namespace: self.native_namespace,
                immutable: self.immutable,
                indices,
                rows: None,
            },
            self.names.ids,
        ))
    }
}

struct LoadedIr {
    required_instances: Vec<flux_ty::Instance>,
    requirement_count: usize,
    function_summary: Option<flux_mir::imported::FunctionSummary>,
}

/// Loads the signatures and MIR of one archive whose items are the last of
/// `items`. With `append_indexes`, the tables only had earlier imports added.
fn load_ir(
    artifact: ArtifactView<'_>,
    items: &ItemTree,
    sigs: &mut Signatures,
    mir: &mut FileMir,
    dependency: &Dependency,
    ids: IdMap,
    append_indexes: bool,
) -> Result<LoadedIr, String> {
    let mut types = Decoder::with_ids(artifact.section(5)?, ids);
    flib::time("signature decode", || {
        if append_indexes {
            sigs.decode_appended_flib_into(&mut types, items)
        } else {
            sigs.decode_flib_into(&mut types, items)
        }
    })
    .map_err(|e| located(&e, &types, "signature"))?;
    types.finish().map_err(|e| e.to_string())?;
    let tables = ArchiveTables::new(items, sigs).map_err(|e| e.to_string())?;
    let workers = flux_codegen::workers::limit().get();
    let context = IrContext {
        items,
        sigs,
        tables,
        panic_strategy: mir.panic_strategy,
        count_requirements: false,
    };
    let ir = context.decode(artifact, dependency, types.ids, None, workers)?;
    mir.append_archive(ir.mir, &tables)
        .map_err(|e| e.to_string())?;
    Ok(ir.loaded)
}

/// The complete items and signatures of a graph whose MIR is to be read.
struct IrContext<'a> {
    items: &'a ItemTree,
    sigs: &'a Signatures,
    tables: ArchiveTables<'a>,
    panic_strategy: flux_mir::PanicStrategy,
    count_requirements: bool,
}

struct DecodedIr {
    mir: DecodedArchive,
    loaded: LoadedIr,
}

impl IrContext<'_> {
    /// Reads what an archive stores beside its items and signatures. With
    /// `defer`, function bodies stay in the archive until something reads
    /// them, and closures too if it says so.
    fn decode(
        &self,
        artifact: ArtifactView<'_>,
        dependency: &Dependency,
        ids: IdMap,
        defer: Option<(&Resolved, bool)>,
        workers: usize,
    ) -> Result<DecodedIr, String> {
        let (items, sigs) = (self.items, self.sigs);
        let requirements = artifact.requirements();
        let requirement_count = requirement_count(requirements)?;
        let (required_instances, ids) = if self.count_requirements {
            (Vec::new(), ids)
        } else {
            decode_requirements(items, requirements, ids)?
        };
        let records = artifact.section(6)?;
        let mir_bytes = artifact.section(8)?;
        let source = defer
            .filter(|_| !records.is_empty())
            .map(|(source, defer_closures)| -> Result<_, String> {
                let section = artifact
                    .index
                    .metadata
                    .section_range(8)
                    .expect("validated metadata has a MIR section");
                let (bytes, section_end) = if let Some(file) = &source.backing_file {
                    let offset = artifact.index.archive.metadata_start() + section.start;
                    (
                        flux_mir::flib::DeferredBytes::file(
                            file.clone(),
                            offset as u64,
                            mir_bytes.len(),
                        ),
                        mir_bytes.len(),
                    )
                } else {
                    (
                        source.read_bytes()?.clone().into(),
                        artifact.index.metadata_start() + section.end,
                    )
                };
                Ok(flux_mir::flib::DeferredFunctionSource {
                    bytes,
                    section_end,
                    functions: &dependency.indices.functions,
                    defer_closures,
                })
            })
            .transpose()?;
        let mut bodies = Decoder::with_ids(mir_bytes, ids);
        let decoded = flib::time("MIR decode and validation", || {
            self.tables
                .decode(self.panic_strategy, &mut bodies, workers, source)
        })
        .map_err(|e| e.to_string())?;
        bodies.finish().map_err(|e| e.to_string())?;
        let mir = decoded.mir();
        for &raw in &dependency.indices.functions {
            let id = flux_hir::FunctionId::from_raw(raw);
            if items.functions[id].has_body && !mir.has_function_body(id) {
                return Err("missing imported function MIR".into());
            }
        }
        for &raw in &dependency.indices.consts {
            let id = flux_hir::ConstId::from_raw(raw);
            if items.consts[id].has_body
                && mir.consts.get(id).is_none()
                && !mir.has_exported_data_value(items, sigs, id)
            {
                return Err("missing imported constant MIR".into());
            }
        }
        let function_summary = if records.is_empty() {
            None
        } else {
            let mut summary = Decoder::with_ids(records, bodies.ids);
            let facts = flux_mir::imported::FunctionSummary::decode(
                &mut summary,
                items,
                mir,
                sigs,
                &dependency.indices.functions,
            )
            .map_err(|e| e.to_string())?;
            summary.finish().map_err(|e| e.to_string())?;
            Some(facts)
        };
        Ok(DecodedIr {
            mir: decoded,
            loaded: LoadedIr {
                required_instances,
                requirement_count,
                function_summary,
            },
        })
    }
}

/// One dependency's records of one kind, which decode on any thread.
struct DependencyWork<'a> {
    index: usize,
    weight: usize,
    records: Records<'a>,
}

enum Records<'a> {
    Items(Box<PreparedHir<'a>>),
    Signatures(Result<&'a [u8], String>, IdMap),
}

impl Records<'_> {
    fn decode_signatures(bytes: &[u8], ids: IdMap) -> Result<DecodedSignatureRows, String> {
        let mut types = Decoder::with_ids(bytes, ids);
        DecodedSignatureRows::decode(&mut types)
            .map_err(|error| located(&error, &types, "signature"))
    }
}

impl<'a> DependencyWork<'a> {
    fn new(index: usize, records: Records<'a>) -> Self {
        let weight = match &records {
            Records::Items(hir) => hir.names.remaining(),
            Records::Signatures(bytes, _) => bytes.as_ref().map_or(0, |bytes| bytes.len()),
        };
        Self {
            index,
            weight,
            records,
        }
    }

    fn decode(self) -> DecodedRecords<'a> {
        match self.records {
            Records::Items(hir) => DecodedRecords::Items(hir.decode().map(Box::new)),
            Records::Signatures(bytes, ids) => DecodedRecords::Signatures(
                bytes.and_then(|bytes| Records::decode_signatures(bytes, ids)),
            ),
        }
    }
}

enum DecodedRecords<'a> {
    Items(Result<Box<DecodedHir<'a>>, String>),
    Signatures(Result<DecodedSignatureRows, String>),
}

struct DecodedDependency<'a> {
    hir: DecodedHir<'a>,
    signatures: Option<Result<DecodedSignatureRows, String>>,
}

/// What other threads have decoded of one dependency so far.
#[derive(Default)]
struct DecodedSlot<'a> {
    items: Option<Result<Box<DecodedHir<'a>>, String>>,
    signatures: Option<Result<DecodedSignatureRows, String>>,
}

impl<'a> DecodedSlot<'a> {
    fn add(&mut self, records: DecodedRecords<'a>) {
        match records {
            DecodedRecords::Items(items) => self.items = Some(items),
            DecodedRecords::Signatures(rows) => self.signatures = Some(rows),
        }
    }

    /// Whether the dependency can be appended, or its items cannot be read.
    fn is_ready(&self, decode_signatures: bool) -> bool {
        match &self.items {
            Some(Ok(_)) => !decode_signatures || self.signatures.is_some(),
            Some(Err(_)) => true,
            None => false,
        }
    }
}

fn decode_hash(d: &mut Decoder<'_>) -> Result<[u8; 32], String> {
    Vec::<u8>::decode(d)
        .map_err(|e| e.to_string())?
        .try_into()
        .map_err(|_| "invalid crate hash".into())
}

/// Artifact identities needed to resolve a dependency closure before decoding IR.
#[derive(Debug, Clone)]
pub struct Manifest {
    pub name: String,
    /// What dependents use: the crate hash, or its interface hash.
    pub hash: [u8; 32],
    /// The crate hash.
    pub content: [u8; 32],
    pub dependencies: Vec<[u8; 32]>,
    /// The sources of the crate and of all its dependencies come from a
    /// registry or a Git repository.
    pub immutable: bool,
    pub linkable: bool,
}

/// Reads and validates the identity envelope without loading semantic records.
pub fn manifest(bytes: &[u8]) -> Result<Manifest, String> {
    let index = ArtifactIndex::decode(bytes)?;
    manifest_from_view(index.view(bytes))
}

fn manifest_from_view(artifact: ArtifactView<'_>) -> Result<Manifest, String> {
    decode_manifest(artifact.section(1)?, artifact.has_object())
}

fn decode_manifest(bytes: &[u8], linkable: bool) -> Result<Manifest, String> {
    let mut d = Decoder::new(bytes);
    let name = String::decode(&mut d).map_err(|e| e.to_string())?;
    let hash = decode_hash(&mut d)?;
    let dependencies = Vec::<Vec<u8>>::decode(&mut d)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|h| {
            h.try_into()
                .map_err(|_| "invalid dependency hash".to_owned())
        })
        .collect::<Result<_, _>>()?;
    let content = decode_hash(&mut d)?;
    let immutable = bool::decode(&mut d).map_err(|e| e.to_string())?;
    d.finish().map_err(|e| e.to_string())?;
    Ok(Manifest {
        name,
        hash,
        content,
        dependencies,
        immutable,
        linkable,
    })
}

type ArchiveBytes = std::sync::OnceLock<Result<std::sync::Arc<Vec<u8>>, String>>;

/// A validated artifact in dependency order, ready for semantic loading.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub path: std::path::PathBuf,
    bytes: std::sync::Arc<ArchiveBytes>,
    objects: Option<std::sync::Arc<Vec<u8>>>,
    backing_file: Option<std::sync::Arc<DeferredMirFile>>,
    index: std::sync::Arc<ArtifactIndex>,
    pub manifest: Manifest,
}

impl Resolved {
    fn new(path: std::path::PathBuf, bytes: Vec<u8>) -> Result<Self, String> {
        let index = std::sync::Arc::new(ArtifactIndex::decode(&bytes)?);
        let manifest = manifest_from_view(index.view(&bytes))?;
        Ok(Self {
            path,
            bytes: std::sync::Arc::new(Ok(std::sync::Arc::new(bytes)).into()),
            objects: None,
            backing_file: None,
            index,
            manifest,
        })
    }

    /// The immutable bytes returned by the public dependency resolver.
    pub fn bytes(&self) -> &[u8] {
        self.read_bytes()
            .expect("publicly resolved archives contain their bytes")
    }

    /// A checked graph already has the semantic tables. Read just the
    /// instance stream from a deferred archive and match it to the stream
    /// captured when the complete metadata checksum was verified.
    fn requirements(&self) -> Result<std::borrow::Cow<'_, [u8]>, String> {
        use std::borrow::Cow;

        if self.bytes.get().is_none()
            && let Some(bytes) = self.read_stamped_requirements()
            && *blake3::hash(&bytes).as_bytes() == self.index.linkage.requirements_digest
        {
            return Ok(Cow::Owned(bytes));
        }
        // A pinned descriptor can still supply the original after a rename.
        // Otherwise, check all metadata before using a replacement.
        Ok(Cow::Borrowed(self.view()?.requirements()))
    }

    fn read_stamped_requirements(&self) -> Option<Vec<u8>> {
        let stamp = self.index.deferred_stamp?;
        let start = self.index.archive.metadata_start();
        let range = &self.index.linkage.requirements;
        let absolute = start + range.start..start + range.end;
        if let Some(file) = &self.backing_file {
            if Stamp::of(&file.metadata().ok()?) != stamp {
                return None;
            }
            let bytes = file.read_at(absolute.start as u64, absolute.len()).ok()?;
            return (Stamp::of(&file.metadata().ok()?) == stamp).then_some(bytes);
        }
        let mut file = std::fs::File::open(&self.path).ok()?;
        if Stamp::of(&file.metadata().ok()?) != stamp {
            return None;
        }
        let bytes = ArchiveIndex::read_member(&mut file, &absolute).ok()?;
        (Stamp::of(&file.metadata().ok()?) == stamp).then_some(bytes)
    }

    fn read_bytes(&self) -> Result<&std::sync::Arc<Vec<u8>>, String> {
        self.bytes
            .get_or_init(|| {
                let range = self.index.archive.metadata_range();
                // Small archives do not pin a descriptor. A replacement at
                // the same path must still match the original metadata digest.
                let bytes = match &self.backing_file {
                    Some(file) => file.read_at(range.start as u64, range.len()),
                    None => std::fs::File::open(&self.path)
                        .and_then(|mut file| ArchiveIndex::read_member(&mut file, &range)),
                }
                .map_err(|error| format!("cannot reread {}: {error}", self.path.display()))?;
                let footer = bytes.len() - 32;
                let expected = self.index.metadata.checksum();
                if bytes[footer..] != expected || flib::digest(&bytes[..footer]) != expected {
                    return Err(format!(
                        "{}: flux metadata checksum mismatch; rebuild the artifact",
                        self.path.display()
                    ));
                }
                Ok(std::sync::Arc::new(bytes))
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn view(&self) -> Result<ArtifactView<'_>, String> {
        Ok(self.index.view(self.read_bytes()?))
    }

    pub(crate) fn matches_checked_source(
        &self,
        items: &ItemTree,
        indices: &CrateIndices,
        configuration: &[u8],
        dependencies: &[[u8; 32]],
    ) -> bool {
        use freshness::MacroFreshness;

        !self.manifest.linkable
            && self.manifest.dependencies == dependencies
            && self
                .view()
                .and_then(|view| view.section(2))
                .is_ok_and(|bytes| {
                    Snapshot::from_bytes(bytes).is_ok_and(|snapshot| {
                        // Bind the checked rows to the source and macro inputs
                        // this build actually read, including private bodies.
                        Snapshot::capture_with_indices(
                            items,
                            items.main_crate(),
                            indices,
                            configuration,
                            dependencies,
                            MacroFreshness::Cargo,
                        )
                        .is_ok_and(|current| current.as_ref() == Some(&snapshot))
                    })
                })
    }

    pub(crate) fn archived_hir(&self) -> Option<&[u8]> {
        self.view().ok()?.section(3).ok()
    }

    pub(crate) fn archived_snapshot(&self) -> Option<Snapshot> {
        Snapshot::from_bytes(self.view().ok()?.section(2).ok()?).ok()
    }

    pub(crate) fn archived_expansion(&self) -> Option<&[u8]> {
        self.view().ok()?.section(4).ok()
    }

    /// Rebind only a complete archive with a matching proof layout. The
    /// caller has verified that every retained slot still has its meaning.
    pub(crate) fn rebind_archive(
        self,
        hash: [u8; 32],
        content: [u8; 32],
        dependencies: &[[u8; 32]],
        freshness: Snapshot,
        expansion: Vec<u8>,
    ) -> Option<ReboundArchive> {
        use std::sync::Arc;

        if self.index.read != ArchiveRead::Full {
            return None;
        }
        let identity = encode_identity(
            &self.manifest.name,
            hash,
            dependencies.iter().copied(),
            content,
            self.manifest.immutable,
        )
        .ok()?
        .into_bytes();
        // Full reads own an initialized buffer. Keep any other reader's
        // verified bytes intact, but patch the usual private buffer in place.
        let bytes = Arc::unwrap_or_clone(self.bytes).into_inner()?.ok()?;
        let mut bytes = Arc::unwrap_or_clone(bytes);
        let metadata = bytes.get_mut(self.index.archive.metadata_range())?;
        for (tag, value) in [
            (1, identity),
            (2, freshness.to_bytes().ok()?),
            (4, expansion),
        ] {
            let section = metadata.get_mut(self.index.metadata.section_range(tag)?)?;
            if section.len() != value.len() {
                return None;
            }
            section.copy_from_slice(&value);
        }
        let (body, checksum) = metadata.split_at_mut(metadata.len().checked_sub(32)?);
        let rebound = flib::digest(body);
        checksum.copy_from_slice(&rebound);
        let view = self.index.view(&bytes);
        let artifact = Arc::new(FreshArtifact {
            manifest: manifest_from_view(view).ok()?,
            snapshot: Some(freshness),
            hir: view.checked_hir(),
        });
        // Checked section ranges are disjoint. Only sections 1, 2 and 4
        // changed, so a known digest of 3, 5, 6 and 8 is still exact.
        if let Some(digest) = section_digest_for(self.index.metadata.checksum()) {
            remember_section_digest(rebound, digest);
        }
        Some(ReboundArchive { bytes, artifact })
    }

    /// Reads the checked local rows in the current item's numbering. The
    /// caller has already matched the dependency slots and front-end inputs.
    pub(crate) fn checked_crate_mir(
        &self,
        items: &ItemTree,
        indices: &CrateIndices,
        dependencies: &[Dependency],
        imported: &Signatures,
        panic_strategy: flux_mir::PanicStrategy,
    ) -> Result<(flux_ty::TypedFile, FileMir, Vec<flux_ty::Instance>), String> {
        let view = self.view()?;
        let krate = items.main_crate();
        let mut names = Encoder::with_ids(artifact_ids(indices, krate, dependencies)?);
        let stored = view.section(3)?;
        // What dependents can reach is not known before the bodies are.
        let indices = &CrateIndices {
            hidden: flux_hir::flib::hidden_rows(stored).map_err(|error| error.to_string())?,
            ..indices.clone()
        };
        flux_hir::flib::write_items_with_indices(items, krate, indices, &mut names)
            .map_err(|error| error.to_string())?;
        if names.into_bytes() != stored {
            return Err("checked declarations or macro expansions changed".into());
        }
        let dependency = Dependency {
            krate,
            hash: self.manifest.hash,
            content: self.manifest.content,
            native_namespace: self.native_namespace(),
            immutable: self.manifest.immutable,
            indices: indices.clone(),
            rows: None,
        };
        let mut ids = IdMap::for_dependencies(dependencies.len()).map_err(|e| e.to_string())?;
        let mut add = |indices: &CrateIndices, krate, slot| {
            indices
                .add_decode_mapping(&mut ids, krate, slot)
                .map_err(|e| e.to_string())
        };
        add(indices, krate, 0)?;
        for (index, dependency) in dependencies.iter().enumerate() {
            add(&dependency.indices, dependency.krate, (index + 1) as u32)?;
        }
        let mut sigs = imported.fork_for_extension();
        let mut mir = FileMir {
            panic_strategy,
            ..FileMir::default()
        };
        let loaded = load_ir(view, items, &mut sigs, &mut mir, &dependency, ids, false)?;
        Ok((
            flux_ty::TypedFile {
                sigs,
                bodies: Default::default(),
                consts: Default::default(),
                diagnostics: Vec::new(),
                warnings: Vec::new(),
            },
            mir,
            loaded.required_instances,
        ))
    }

    pub(crate) fn native_namespace(&self) -> Option<[u8; 32]> {
        self.index.linkage.namespace
    }

    /// The recorded digest, checked against the bytes when loading objects.
    pub(crate) fn native_checksum(&self) -> Option<[u8; 32]> {
        self.index.linkage.object_checksum
    }

    pub(crate) fn native_objects(&self) -> Result<Vec<ObjectBytes>, String> {
        if let Some(payload) = &self.objects {
            return flib::unpack_objects(payload)
                .map_err(|error| error.to_string())
                .map(|objects| {
                    objects
                        .into_iter()
                        .map(|object| {
                            // Every slice returned by unpack_objects is within payload.
                            let start = object.as_ptr().addr() - payload.as_ptr().addr();
                            ObjectBytes {
                                buffer: payload.clone(),
                                range: start..start + object.len(),
                            }
                        })
                        .collect()
                });
        }
        let payload = self
            .view()?
            .object()
            .ok_or("dependency object was not read for linking")?;
        Ok(flib::unpack_objects(payload)
            .map_err(|error| error.to_string())?
            .into_iter()
            .map(|object| ObjectBytes {
                buffer: std::sync::Arc::new(object.to_vec()),
                range: 0..object.len(),
            })
            .collect())
    }

    /// What this archive's object requires, decoded with the items of the
    /// loaded crate and of the crates before it.
    fn required_instances(
        &self,
        items: &ItemTree,
        loaded: &Dependency,
        prior: &[Dependency],
    ) -> Result<Vec<flux_ty::Instance>, String> {
        let requirements = self.requirements()?;
        if requirements.as_ref() == 0u32.to_le_bytes() {
            return Ok(Vec::new());
        }
        let hashes = &self.manifest.dependencies;
        let mut ids = IdMap::for_dependencies(hashes.len()).map_err(|e| e.to_string())?;
        (loaded.indices)
            .add_decode_mapping(&mut ids, loaded.krate, 0)
            .map_err(|e| e.to_string())?;
        for (index, hash) in hashes.iter().enumerate() {
            let imported = (prior.iter().find(|d| &d.hash == hash))
                .ok_or("an object requirement names an unknown dependency")?;
            (imported.indices)
                .add_decode_mapping(&mut ids, imported.krate, (index + 1) as u32)
                .map_err(|e| e.to_string())?;
        }
        decode_requirements(items, &requirements, ids).map(|(instances, _)| instances)
    }

    fn append_native_objects(
        &self,
        objects: &mut Vec<(PathBuf, ObjectBytes)>,
    ) -> Result<(), String> {
        if self.index.archive.has_object() {
            let member = self
                .native_objects()
                .map_err(|error| format!("{}: {error}", self.path.display()))?;
            objects.extend(member.into_iter().map(|object| (self.path.clone(), object)));
        }
        Ok(())
    }
}

/// One native object backed by an immutable buffer, possibly shared by units.
#[derive(Debug)]
pub struct ObjectBytes {
    buffer: std::sync::Arc<Vec<u8>>,
    range: std::ops::Range<usize>,
}

impl AsRef<[u8]> for ObjectBytes {
    fn as_ref(&self) -> &[u8] {
        &self.buffer[self.range.clone()]
    }
}

/// Resolves exact dependency hashes among explicit paths and their sibling Fluxlibs.
pub fn resolve_paths(
    paths: &[std::path::PathBuf],
    known: &[Dependency],
) -> Result<Vec<Resolved>, String> {
    let hashes: Vec<_> = known.iter().map(|dependency| dependency.hash).collect();
    resolve_paths_with_roots(paths, &hashes, None, None, ArchiveRead::Full)
        .map(|(artifacts, _)| artifacts)
}

pub(crate) fn resolve_paths_with_roots(
    paths: &[std::path::PathBuf],
    known: &[[u8; 32]],
    dependency_files: Option<&[&std::path::Path]>,
    cache: Option<&FreshArtifacts>,
    read: ArchiveRead,
) -> Result<(Vec<Resolved>, Vec<[u8; 32]>), String> {
    let mut prefetched = match (cache, dependency_files) {
        (Some(cache), Some(files)) => cache.prefetch(paths, files, read),
        _ => Default::default(),
    };
    resolve_with(
        paths,
        known,
        dependency_files,
        |path| {
            if let Some(result) = prefetched.remove(path) {
                return result;
            }
            if let Some(cache) = cache {
                return cache.read_resolved(path, read);
            }
            let bytes =
                std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            Resolved::new(path.to_owned(), bytes).map_err(|e| format!("{}: {e}", path.display()))
        },
        |artifact| &artifact.manifest,
    )
}

fn resolve_with<T>(
    paths: &[std::path::PathBuf],
    known: &[[u8; 32]],
    dependency_files: Option<&[&std::path::Path]>,
    mut load: impl FnMut(&std::path::Path) -> Result<T, String>,
    manifest: impl Copy + Fn(&T) -> &Manifest,
) -> Result<(Vec<T>, Vec<[u8; 32]>), String> {
    let mut candidates = std::collections::BTreeMap::new();
    let mut explicit = std::collections::BTreeMap::new();
    let mut roots = Vec::new();
    let mut directories = std::collections::BTreeSet::new();
    for path in paths {
        if let Some(&hash) = explicit.get(path) {
            roots.push(hash);
            continue;
        }
        let artifact = load(path)?;
        let hash = manifest(&artifact).hash;
        roots.push(hash);
        explicit.insert(path.clone(), hash);
        candidates.insert(hash, artifact);
        if dependency_files.is_none() {
            directories.insert(
                path.parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| std::path::Path::new("."))
                    .to_owned(),
            );
        }
    }
    for &path in dependency_files.into_iter().flatten() {
        if explicit.contains_key(path) {
            continue;
        }
        let artifact = load(path)?;
        candidates
            .entry(manifest(&artifact).hash)
            .or_insert(artifact);
    }
    let need_search = dependency_files.is_none()
        && candidates.values().any(|artifact| {
            manifest(artifact)
                .dependencies
                .iter()
                .any(|hash| !known.contains(hash) && !candidates.contains_key(hash))
        });
    for directory in directories.into_iter().filter(|_| need_search) {
        let mut siblings = Vec::new();
        for entry in std::fs::read_dir(&directory)
            .map_err(|e| format!("cannot search {}: {e}", directory.display()))?
        {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.extension().is_some_and(|e| e == "flib") {
                siblings.push(path);
            }
        }
        siblings.sort();
        for path in siblings {
            if explicit.contains_key(&path) {
                continue;
            }
            let Ok(artifact) = load(&path) else {
                continue;
            };
            candidates
                .entry(manifest(&artifact).hash)
                .or_insert(artifact);
        }
    }
    fn visit<T>(
        hash: [u8; 32],
        candidates: &mut std::collections::BTreeMap<[u8; 32], T>,
        known: &mut std::collections::BTreeSet<[u8; 32]>,
        active: &mut std::collections::BTreeSet<[u8; 32]>,
        out: &mut Vec<T>,
        manifest: impl Copy + Fn(&T) -> &Manifest,
    ) -> Result<(), String> {
        if known.contains(&hash) {
            return Ok(());
        }
        if !active.insert(hash) {
            return Err("cyclic fluxlib dependency".into());
        }
        let artifact = candidates.remove(&hash).ok_or(
            "missing fluxlib dependency; supply its artifact beside the importing library",
        )?;
        for &dependency in &manifest(&artifact).dependencies {
            visit(dependency, candidates, known, active, out, manifest)?;
        }
        active.remove(&hash);
        known.insert(hash);
        out.push(artifact);
        Ok(())
    }
    let mut known = known.iter().copied().collect();
    let mut active = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    // Load larger dependency trees first. A change to an independent leaf
    // then leaves the earlier numeric IDs intact. Keep the extern slots in
    // their original order for the caller.
    let mut order = std::borrow::Cow::Borrowed(&roots);
    if roots.len() > 1 && dependency_files.is_some() && incremental_check_enabled() {
        order.to_mut().sort_by_key(|hash| {
            std::cmp::Reverse(
                candidates
                    .get(hash)
                    .map(|item| manifest(item).dependencies.len()),
            )
        });
    }
    for &root in order.iter() {
        visit(
            root,
            &mut candidates,
            &mut known,
            &mut active,
            &mut out,
            manifest,
        )?;
    }
    Ok((out, roots))
}

#[cfg(test)]
mod dependency_tests {
    use super::*;
    use crate::scratch::Scratch;
    use std::path::{Path, PathBuf};

    #[test]
    fn package_dependency_files_keep_direct_roots_and_skip_discovery() {
        let root = PathBuf::from("unavailable/root.flib");
        let dependency = PathBuf::from("unavailable/dependency.flib");
        let paths = [root.clone()];
        let files = [root.as_path(), dependency.as_path()];
        let load = |path: &Path| {
            let (hash, dependencies) = if path == root {
                ([1; 32], vec![[2; 32]])
            } else {
                assert_eq!(path, dependency);
                ([2; 32], Vec::new())
            };
            Ok(Manifest {
                name: path.display().to_string(),
                hash,
                content: hash,
                dependencies,
                immutable: false,
                linkable: true,
            })
        };

        let (artifacts, roots) = resolve_with(&paths, &[], Some(&files), load, |m| m).unwrap();
        assert_eq!(roots, [[1; 32]]);
        assert_eq!(
            artifacts.iter().map(|m| m.hash).collect::<Vec<_>>(),
            [[2; 32], [1; 32]]
        );
        let incomplete = resolve_with(&paths, &[], Some(&files[..1]), load, |m| m).unwrap_err();
        assert!(
            incomplete.starts_with("missing fluxlib dependency"),
            "{incomplete}"
        );
    }

    #[test]
    fn parallel_archive_reads_report_the_first_requested_error() {
        let scratch = Scratch::new(std::env::temp_dir().join("flux-read-tests"));
        let paths: Vec<_> = (0..8)
            .rev()
            .map(|index| scratch.path().join(format!("{index}.flib")))
            .collect();
        std::fs::write(&paths[0], b"invalid archive").unwrap();
        let files: Vec<_> = paths.iter().map(PathBuf::as_path).collect();
        let cache = FreshArtifacts::for_outputs(scratch.path());
        let resolve = || {
            resolve_paths_with_roots(
                &paths[..1],
                &[],
                Some(&files),
                Some(&cache),
                ArchiveRead::Full,
            )
            .unwrap_err()
        };
        let serial = resolve();
        assert!(serial.contains("invalid fluxlib archive"), "{serial}");
        assert_eq!(flux_codegen::workers::with_limit(4, resolve), serial);
    }

    fn archive_fixture(object_len: usize, metadata_padding: usize) -> Archive {
        let mut identity = Encoder::new();
        "dep".encode(&mut identity).unwrap();
        vec![0u8; 32].encode(&mut identity).unwrap();
        Vec::<Vec<u8>>::new().encode(&mut identity).unwrap();
        vec![0u8; 32].encode(&mut identity).unwrap();
        false.encode(&mut identity).unwrap();
        let object = vec![17; object_len];
        let mut linkage = Encoder::new();
        (
            2u32,
            artifact_target().unwrap(),
            Some(flib::digest(&object).to_vec()),
        )
            .encode(&mut linkage)
            .unwrap();
        linkage.blob(&0u32.to_le_bytes()).unwrap();
        let sections = (1..=9)
            .map(|tag| Section {
                tag,
                bytes: match tag {
                    1 => identity_bytes(&mut identity),
                    8 => vec![0; metadata_padding],
                    9 => identity_bytes(&mut linkage),
                    _ => Vec::new(),
                },
            })
            .collect();
        Archive {
            metadata: Metadata {
                compiler: compiler_identity().unwrap(),
                sections,
            }
            .encode()
            .unwrap(),
            object: Some(object),
        }
    }

    #[test]
    fn clear_cache_releases_dependency_archive_state() {
        use std::sync::Arc;

        let _cache = CACHE_TEST_LOCK.lock().unwrap();
        let scratch = Scratch::new(std::env::temp_dir().join("flux-dependency-cache-reset"));
        let path = scratch.path().join("dep.flib");
        let bytes = archive_fixture(8, 7).encode().unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let stamp = Stamp::of(&std::fs::metadata(&path).unwrap());
        let resolved = Resolved::new(path.clone(), bytes).unwrap();
        let exact = resolved.index.metadata.checksum();
        remember_freshness(
            &path,
            stamp,
            &Arc::new(FreshArtifact {
                manifest: resolved.manifest.clone(),
                snapshot: None,
                hir: None,
            }),
        );
        remember_section_digest(exact, [1; 32]);
        retained_metadata().lock().unwrap().insert(
            stamp,
            RetainedMetadata {
                bytes: Arc::downgrade(resolved.read_bytes().unwrap()),
                reload: Arc::downgrade(&resolved.bytes),
                backing_file: Default::default(),
                index: resolved.index.clone(),
                manifest: resolved.manifest.clone(),
            },
        );
        let object = Arc::new(vec![17; 8]);
        RETAINED_NATIVE_OBJECTS
            .lock()
            .unwrap()
            .remember((stamp, exact), &object);
        let retained = Arc::downgrade(&object);
        drop(object);
        assert!(retained.upgrade().is_some());
        *LAST_IMPORT_PREFIX.lock().unwrap() = Some(ImportPrefix {
            archives: 1,
            checksums: exact.to_vec(),
            state: DependencyState::new().unwrap(),
        });

        clear_cache();

        assert!(cached_freshness(&path, stamp).is_none());
        assert!(section_digest_for(exact).is_none());
        assert!(!retained_metadata().lock().unwrap().contains_key(&stamp));
        assert!(retained.upgrade().is_none());
        assert!(LAST_IMPORT_PREFIX.lock().unwrap().is_none());
    }

    #[test]
    fn rebinding_consumes_private_bytes_and_preserves_shared_archives() {
        let _cache = CACHE_TEST_LOCK.lock().unwrap();
        let scratch = Scratch::new(std::env::temp_dir().join("flux-rebind-archive"));
        let source = scratch.path().join("lib.rs");
        std::fs::write(&source, "pub fn value() -> u32 { 42 }").unwrap();
        let mut db = SourceDb::new();
        let root = db.load(&source).unwrap();
        let items = flux_hir::lower(&mut db, root, flux_intern::Symbol::intern("dep")).items;
        let snapshot =
            flib::freshness::Snapshot::capture(&items, items.main_crate(), b"config", &[])
                .unwrap()
                .unwrap();
        let mut archive = archive_fixture(64, 0);
        let mut metadata =
            Metadata::decode(&archive.metadata, compiler_identity().unwrap()).unwrap();
        metadata.sections[1].bytes = snapshot.to_bytes().unwrap();
        archive.metadata = metadata.encode().unwrap();
        let original = archive.encode().unwrap();
        let old = Resolved::new(source.clone(), original.clone()).unwrap();
        let original_checksum = old.index.metadata.checksum();
        let semantic = experimental_section_digest(&old).unwrap();
        let rebind = |dep: Resolved| {
            dep.rebind_archive([1; 32], [2; 32], &[], snapshot.clone(), Vec::new())
                .unwrap()
        };
        let shared = rebind(old.clone());
        assert_eq!(old.bytes(), original);
        let buffer = old.bytes().as_ptr();
        let private = rebind(old);
        assert_eq!(private.bytes.as_ptr(), buffer);
        assert_eq!(private.bytes, shared.bytes);

        let path = scratch.path().join("staged.flib");
        std::fs::write(&path, &private.bytes).unwrap();
        let rebound = Resolved::new(path.clone(), shared.bytes).unwrap();
        assert_ne!(rebound.index.metadata.checksum(), original_checksum);
        assert_eq!(
            section_digest_for(rebound.index.metadata.checksum()),
            Some(semantic)
        );
        assert_eq!(compute_section_digest(&rebound), Some(semantic));
        assert_eq!(rebound.manifest.hash, [1; 32]);
        assert_eq!(rebound.manifest.content, [2; 32]);
        assert_eq!(rebound.view().unwrap().object(), archive.object.as_deref());

        let cache = FreshArtifacts::default();
        let saved = private.artifact.clone();
        cache.remember_rebound(&path, private);
        assert!(std::sync::Arc::ptr_eq(&saved, &cache.read(&path).unwrap()));
        // Equal length alone must not permit a stale or damaged artifact.
        assert_eq!(rebound.bytes().len(), original.len());
        std::fs::write(&path, &original).unwrap();
        assert_eq!(cache.read(&path).unwrap().manifest.hash, [0; 32]);
        let mut damaged = rebound.bytes().to_vec();
        *damaged.last_mut().unwrap() ^= 1;
        std::fs::write(&path, damaged).unwrap();
        assert!(cache.read(&path).is_err());
    }

    #[test]
    fn parallel_archive_checksums_validate_both_members() {
        let mut archive = archive_fixture(2 * 1024 * 1024, 2 * 1024 * 1024);
        let check = |archive: &Archive| {
            let bytes = archive.encode().unwrap();
            flux_codegen::workers::with_limit(2, || ArtifactIndex::decode_full(&bytes, true))
        };
        assert!(check(&archive).is_ok());

        archive.object.as_mut().unwrap()[0] ^= 1;
        assert!(check(&archive).unwrap_err().contains("object checksum"));

        *archive.metadata.last_mut().unwrap() ^= 1;
        assert!(check(&archive).unwrap_err().contains("metadata checksum"));
    }

    #[cfg(unix)]
    #[test]
    fn prefetched_freshness_rejects_a_rewritten_archive() {
        let scratch = Scratch::new(std::env::temp_dir().join("flux-prefetched-freshness"));
        let first = scratch.path().join("first.flib");
        let second = scratch.path().join("second.flib");
        let mut archive = archive_fixture(8, 0);
        let bytes = archive.encode().unwrap();
        std::fs::write(&first, &bytes).unwrap();
        std::fs::write(&second, bytes).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));

        let validation = FreshArtifacts::for_check_validation(scratch.path());
        validation.prefetch_freshness(&[&first, &second], 2);
        assert!(validation.has_validated_artifact(&first));
        assert!(validation.has_validated_artifact(&second));
        assert!(validation.validation_is_current());

        archive.object.as_mut().unwrap()[0] ^= 1;
        std::fs::write(&first, archive.encode().unwrap()).unwrap();
        assert!(!validation.validation_is_current());
        let next = FreshArtifacts::for_check_validation(scratch.path());
        let error = next.read(&first).err().expect("object checksum changed");
        assert!(error.contains("object checksum"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn an_archive_read_ahead_stands_only_for_the_file_that_was_read() {
        use crate::compile_ahead::{begin, end, read_archive, take_archive};

        let scratch = Scratch::new(std::env::temp_dir().join("flux-archives-ahead"));
        let path = scratch.path().join("dep.flib");
        let mut archive = archive_fixture(8, 8);
        std::fs::write(&path, archive.encode().unwrap()).unwrap();
        begin(8);
        // Another write could still get the same times.
        read_archive(&path, ArchiveRead::Full);
        let stamp = || Stamp::of(&std::fs::metadata(&path).unwrap());
        assert!(take_archive(&path, stamp(), ArchiveRead::Full).is_none());
        std::thread::sleep(std::time::Duration::from_secs(2));

        read_archive(&path, ArchiveRead::Full);
        assert!(take_archive(&path, stamp(), ArchiveRead::Metadata).is_none());
        let cache = FreshArtifacts::for_outputs(scratch.path());
        let read = cache.read_resolved(&path, ArchiveRead::Full).unwrap();
        assert_eq!(read.bytes(), std::fs::read(&path).unwrap());
        // The job took the archive, so nothing keeps it in memory.
        assert!(take_archive(&path, stamp(), ArchiveRead::Full).is_none());

        for read in [ArchiveRead::Full, ArchiveRead::Metadata] {
            read_archive(&path, read);
            let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
            archive.metadata[0] ^= 1;
            std::fs::write(&path, archive.encode().unwrap()).unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(modified).unwrap();
            let cache = FreshArtifacts::for_outputs(scratch.path());
            assert!(cache.read_resolved(&path, read).is_err());
            archive.metadata[0] ^= 1;
            std::fs::write(&path, archive.encode().unwrap()).unwrap();
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
        assert!(!end(), "no job was prepared");
    }

    #[cfg(unix)]
    #[test]
    fn retained_archive_identity_loads_bytes_only_on_demand() {
        use std::io::{Seek, SeekFrom, Write};
        use std::sync::Arc;

        let scratch = Scratch::new(std::env::temp_dir().join("flux-metadata-backing-tests"));
        let path = scratch.path().join("dep.flib");
        let archive = archive_fixture(8, 2 * 1024 * 1024);
        std::fs::write(&path, archive.encode().unwrap()).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));
        let _cache_state = CACHE_TEST_LOCK.lock().unwrap();

        let cache = FreshArtifacts {
            file_backed_mir: true,
            retain_native_objects: true,
            ..FreshArtifacts::for_outputs(scratch.path())
        };
        let first = cache
            .read_resolved(&path, ArchiveRead::SplitObjects)
            .unwrap();
        let file = first.backing_file.as_ref().unwrap().clone();
        let index = first.index.clone();
        let objects = Arc::downgrade(first.objects.as_ref().unwrap());
        let bytes = Arc::downgrade(first.read_bytes().unwrap());
        drop(first);
        assert!(bytes.upgrade().is_none());

        let next = cache
            .read_resolved(&path, ArchiveRead::SplitObjects)
            .unwrap();
        assert!(Arc::ptr_eq(&index, &next.index));
        assert!(Arc::ptr_eq(&file, next.backing_file.as_ref().unwrap()));
        assert!(Arc::ptr_eq(
            &objects.upgrade().unwrap(),
            next.objects.as_ref().unwrap()
        ));
        assert_eq!(next.native_objects().unwrap()[0].as_ref(), &[17; 8]);
        assert!(next.bytes.get().is_none());
        assert_eq!(next.requirements().unwrap().as_ref(), 0u32.to_le_bytes());
        assert!(next.bytes.get().is_none());
        assert_eq!(next.read_bytes().unwrap().as_slice(), archive.metadata);
        assert_eq!(next.requirements().unwrap().as_ref(), 0u32.to_le_bytes());
        drop(next);

        drop(file);
        // A native build can use a checked graph after all original native
        // archive handles have been released. Reopen only the stamped file.
        let reopened = cache
            .read_resolved(&path, ArchiveRead::SplitObjects)
            .unwrap();
        assert!(Arc::ptr_eq(&index, &reopened.index));
        assert!(reopened.bytes.get().is_none());
        assert_eq!(reopened.native_objects().unwrap()[0].as_ref(), &[17; 8]);
        let pending = cache.read_resolved(&path, ArchiveRead::Metadata).unwrap();
        assert!(pending.bytes.get().is_none());
        let mut writer = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        let offset = index.archive.metadata_start() + index.linkage.requirements.start;
        writer.seek(SeekFrom::Start(offset as u64)).unwrap();
        writer.write_all(&[1]).unwrap();
        let error = reopened.requirements().unwrap_err();
        assert!(error.contains("metadata checksum mismatch"), "{error}");
        writer
            .seek(SeekFrom::Start(index.archive.metadata_start() as u64 + 9))
            .unwrap();
        writer.write_all(&[255]).unwrap();
        let error = pending.read_bytes().unwrap_err();
        assert!(error.contains("metadata checksum mismatch"), "{error}");

        let mut corrupt = archive;
        corrupt.object.as_mut().unwrap()[0] ^= 1;
        std::fs::write(&path, corrupt.encode().unwrap()).unwrap();
        let error = cache
            .read_resolved(&path, ArchiveRead::SplitObjects)
            .unwrap_err();
        assert!(error.contains("object checksum mismatch"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn split_objects_can_skip_unrequested_metadata_without_a_descriptor() {
        let scratch = Scratch::new(std::env::temp_dir().join("flux-small-metadata-tests"));
        let path = scratch.path().join("dep.flib");
        let archive = archive_fixture(8, 0);
        std::fs::write(&path, archive.encode().unwrap()).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));
        let _cache_state = CACHE_TEST_LOCK.lock().unwrap();
        let cache = FreshArtifacts {
            file_backed_mir: true,
            ..FreshArtifacts::for_outputs(scratch.path())
        };
        let first = cache
            .read_resolved(&path, ArchiveRead::SplitObjects)
            .unwrap();
        let index = first.index.clone();
        drop(first);
        let next = cache
            .read_resolved(&path, ArchiveRead::SplitObjects)
            .unwrap();
        assert!(std::sync::Arc::ptr_eq(&index, &next.index));
        assert!(next.backing_file.is_none());
        assert_eq!(next.native_objects().unwrap()[0].as_ref(), &[17; 8]);
        assert_eq!(next.requirements().unwrap().as_ref(), 0u32.to_le_bytes());
        assert!(next.bytes.get().is_none());
        assert_eq!(next.read_bytes().unwrap().as_slice(), archive.metadata);
        drop(next);

        let pending = cache
            .read_resolved(&path, ArchiveRead::SplitObjects)
            .unwrap();
        assert!(pending.bytes.get().is_none());
        let replacement = scratch.path().join("other.flib");
        // Change only the crate name. The file length, requirements and
        // their offset stay identical, but this is a different archive.
        let mut other = archive;
        let mut meta = Metadata::decode(&other.metadata, compiler_identity().unwrap()).unwrap();
        meta.sections[0].bytes[4] ^= 1;
        other.metadata = meta.encode().unwrap();
        std::fs::write(&replacement, other.encode().unwrap()).unwrap();
        std::fs::rename(replacement, &path).unwrap();
        assert!(pending.requirements().is_err());
        let error = pending.read_bytes().unwrap_err();
        assert!(error.contains("metadata checksum mismatch"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn verified_archive_index_is_reused_and_invalidated_on_write() {
        let scratch = Scratch::new(std::env::temp_dir().join("flux-index-tests"));
        let path = scratch.path().join("dep.flib");
        let mut archive = archive_fixture(128 * 1024 + 3, 0);
        std::fs::write(&path, archive.encode().unwrap()).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));
        let cache_state = CACHE_TEST_LOCK.lock().unwrap();
        let cache = FreshArtifacts::for_outputs(scratch.path());
        let first = cache.read_resolved(&path, ArchiveRead::Full).unwrap();
        let second = cache.read_resolved(&path, ArchiveRead::Full).unwrap();
        assert!(std::sync::Arc::ptr_eq(&first.index, &second.index));

        let partial = cache.read_resolved(&path, ArchiveRead::Metadata).unwrap();
        assert!(partial.manifest.linkable);
        assert!(partial.view().unwrap().object().is_none());
        assert_eq!(partial.bytes(), archive.metadata);
        let next_request = FreshArtifacts::for_outputs(scratch.path());
        let repeated = next_request
            .read_resolved(&path, ArchiveRead::Metadata)
            .unwrap();
        assert!(std::sync::Arc::ptr_eq(&partial.bytes, &repeated.bytes));
        assert!(std::sync::Arc::ptr_eq(&partial.index, &repeated.index));
        let split = next_request
            .read_resolved(&path, ArchiveRead::SplitObjects)
            .unwrap();
        assert!(std::sync::Arc::ptr_eq(&partial.bytes, &split.bytes));
        assert!(std::sync::Arc::ptr_eq(&partial.index, &split.index));
        let objects = split.native_objects().unwrap();
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0].as_ref(), archive.object.as_deref().unwrap());
        assert!(std::sync::Arc::ptr_eq(
            &objects[0].buffer,
            split.objects.as_ref().unwrap(),
        ));

        drop(cache_state);
        // A metadata-only read must never satisfy a later full-object read.
        archive.object.as_mut().unwrap()[0] ^= 1;
        std::fs::write(&path, archive.encode().unwrap()).unwrap();
        let changed = cache.read_resolved(&path, ArchiveRead::Metadata).unwrap();
        assert!(!std::sync::Arc::ptr_eq(&partial.bytes, &changed.bytes));
        let bytes = std::sync::Arc::downgrade(&partial.bytes);
        drop((partial, repeated, split));
        assert!(bytes.upgrade().is_none());
        let error = cache.read_resolved(&path, ArchiveRead::Full).unwrap_err();
        assert!(error.contains("object checksum"), "{error}");
        let error = cache
            .read_resolved(&path, ArchiveRead::SplitObjects)
            .unwrap_err();
        assert!(error.contains("object checksum"), "{error}");

        // A disk proof can survive a loss of archive data. A daemon using
        // ordinary file sync verifies the file on its first read instead.
        std::thread::sleep(std::time::Duration::from_secs(2));
        let stamp = Stamp::settled_file(&path).unwrap();
        let record = fresh_record::path(&path);
        fresh_record::record(
            &record,
            stamp,
            changed.view().unwrap().section(1).unwrap(),
            &[],
            true,
            None,
        );
        assert!(fresh_record::read(&record, stamp).is_some());
        let checking = FreshArtifacts {
            verify_disk_archives: true,
            validation: Some(Default::default()),
            ..FreshArtifacts::for_outputs(scratch.path())
        };
        let error = checking.read(&path).err().expect("object checksum changed");
        assert!(error.contains("object checksum"), "{error}");

        let mut bad_padding = archive.encode().unwrap();
        *bad_padding.last_mut().unwrap() = 0;
        std::fs::write(&path, bad_padding).unwrap();
        let error = cache
            .read_resolved(&path, ArchiveRead::Metadata)
            .unwrap_err();
        assert!(error.contains("archive padding"), "{error}");

        archive.metadata[0] ^= 1;
        std::fs::write(&path, archive.encode().unwrap()).unwrap();
        assert!(cache.read_resolved(&path, ArchiveRead::Full).is_err());
        assert!(cache.read_resolved(&path, ArchiveRead::Metadata).is_err());
    }
}

/// Dependency state assembled before lowering the current source crate.
#[derive(Debug)]
pub struct DependencyState {
    pub db: SourceDb,
    pub items: ItemTree,
    pub sigs: Signatures,
    pub mir: FileMir,
    pub dependencies: Vec<Dependency>,
    pub objects: Vec<(std::path::PathBuf, ObjectBytes)>,
    pub required_instances: Vec<flux_ty::Instance>,
    /// How many instances the loaded objects require.
    pub(crate) requirement_count: usize,
    /// Counts the required instances without decoding them.
    /// [`DependencyInputs::required_instances`] can do that later.
    pub(crate) count_requirements: bool,
    pub function_summaries: flux_mir::imported::ImportedFunctionSummaries,
    /// Exact identities in the order of the explicit paths passed to `load`.
    pub roots: Vec<[u8; 32]>,
}

fn embedded_hash(compiler: &[u8; 32], name: &str) -> [u8; 32] {
    let mut bytes = compiler.to_vec();
    bytes.extend_from_slice(name.as_bytes());
    flib::digest(&bytes)
}

/// Freshness uses crate identities without constructing a semantic state.
pub(crate) fn embedded_hashes() -> Result<Vec<[u8; 32]>, String> {
    let compiler = compiler_identity()?;
    if flux_metadata::builtins::has_staged_libraries() {
        return Ok(flux_hir::flib::BUILTIN_CRATE_NAMES
            .into_iter()
            .map(|name| embedded_hash(&compiler, name))
            .collect());
    }
    Ok(flux_hir::Core::get()
        .items
        .crates
        .iter()
        .map(|krate| embedded_hash(&compiler, krate.name.as_str()))
        .collect())
}

/// Immutable, integrity-checked inputs retained across HIR and semantic loading.
#[derive(Clone)]
pub(crate) struct DependencyInputs {
    artifacts: Vec<Resolved>,
    pub(crate) roots: Vec<[u8; 32]>,
}

impl DependencyInputs {
    pub(crate) fn resolve(
        paths: &[std::path::PathBuf],
        known: &[[u8; 32]],
        dependency_files: Option<&[&std::path::Path]>,
        cache: Option<&FreshArtifacts>,
        read: ArchiveRead,
    ) -> Result<Self, String> {
        flib::time("dependency discovery", || {
            let (artifacts, roots) =
                resolve_paths_with_roots(paths, known, dependency_files, cache, read)?;
            Ok(Self { artifacts, roots })
        })
    }

    /// Admits graphs by their encoded metadata size before retaining decoded tables.
    pub(crate) fn metadata_fits(&self, limit: usize, allow_empty: bool) -> bool {
        (allow_empty || !self.artifacts.is_empty())
            && self
                .artifacts
                .iter()
                .try_fold(limit, |left, artifact| {
                    left.checked_sub(artifact.index.archive.metadata_range().len())
                })
                .is_some()
    }

    /// Native members from the current verified archives, in link order.
    pub(crate) fn native_objects(&self) -> Result<Vec<(PathBuf, ObjectBytes)>, String> {
        let mut objects = Vec::new();
        for artifact in &self.artifacts {
            artifact.append_native_objects(&mut objects)?;
        }
        Ok(objects)
    }

    pub(crate) fn freshness_identities(&self) -> DependencyIdentities {
        DependencyIdentities::collect(
            self.artifacts.iter().map(|artifact| &artifact.manifest),
            self.roots.clone(),
        )
    }

    /// Matches the ordered semantic input graph and its direct import slots.
    pub(crate) fn same_front_end(
        &self,
        (checked, roots): (&[std::sync::Arc<CheckedFingerprint>], &[[u8; 32]]),
    ) -> bool {
        if self.artifacts.len() != checked.len() || self.roots.len() != roots.len() {
            return false;
        }
        let mapping: std::collections::HashMap<_, _> = checked
            .iter()
            .zip(&self.artifacts)
            .map(|(original, native)| (original.manifest.hash, native.manifest.hash))
            .collect();
        let same = |native: &[[u8; 32]], original: &[[u8; 32]]| {
            native.len() == original.len()
                && native
                    .iter()
                    .zip(original)
                    .all(|(native, original)| native == mapping.get(original).unwrap_or(original))
        };
        same(&self.roots, roots)
            && self
                .artifacts
                .iter()
                .zip(checked)
                .all(|(native, original)| {
                    native.manifest.name == original.manifest.name
                        && same(
                            &native.manifest.dependencies,
                            &original.manifest.dependencies,
                        )
                        && experimental_section_digest(native) == Some(original.semantic)
                })
    }

    /// The checked graph supplied the same items, signatures and MIR in the
    /// same slots. Replace its archive identities and decode only the object
    /// requirements, which are absent from metadata-only checks.
    pub(crate) fn attach_native_objects(
        &self,
        state: &mut DependencyState,
        checked: &[[u8; 32]],
    ) -> Option<()> {
        if !state.dependencies.iter().map(|dep| &dep.hash).eq(checked) {
            return None;
        }
        let prefix = state.dependencies.len().checked_sub(self.artifacts.len())?;
        for (i, artifact) in self.artifacts.iter().enumerate() {
            let (prior, rest) = state.dependencies.split_at_mut(prefix + i);
            let dep = &mut rest[0];
            dep.hash = artifact.manifest.hash;
            dep.content = artifact.manifest.content;
            dep.native_namespace = artifact.native_namespace();
            let instances = artifact.required_instances(&state.items, dep, prior).ok()?;
            state.requirement_count += instances.len();
            state.required_instances.extend(instances);
        }
        state.objects = self.native_objects().ok()?;
        Some(())
    }

    /// Decodes what the objects require. `dependencies` are the loaded
    /// counterparts of these inputs, after the built-in crates.
    pub(crate) fn required_instances(
        &self,
        items: &ItemTree,
        dependencies: &[Dependency],
    ) -> Result<Vec<flux_ty::Instance>, String> {
        let prefix = (dependencies.len())
            .checked_sub(self.artifacts.len())
            .ok_or("dependency inputs do not match the loaded graph")?;
        let mut instances = Vec::new();
        for (i, artifact) in self.artifacts.iter().enumerate() {
            let (prior, rest) = dependencies.split_at(prefix + i);
            instances.extend(artifact.required_instances(items, &rest[0], prior)?);
        }
        Ok(instances)
    }

    /// Each validated metadata checksum binds all sections, including the
    /// expected native-object digest. Order also binds the loading context.
    pub(crate) fn checksums(&self) -> Vec<u8> {
        Self::graph_checksums(
            self.artifacts
                .iter()
                .map(|artifact| artifact.index.metadata.checksum()),
        )
    }

    pub(crate) fn checked_checksums(checked: &[std::sync::Arc<CheckedFingerprint>]) -> Vec<u8> {
        Self::graph_checksums(checked.iter().map(|artifact| artifact.checksum))
    }

    fn graph_checksums(checksums: impl ExactSizeIterator<Item = [u8; 32]>) -> Vec<u8> {
        if checksums.len() == 0 {
            return Vec::new();
        }
        let mut result = Vec::with_capacity(33 + checksums.len() * 32);
        if let Some(checksum) = flux_metadata::builtins::payload_checksum() {
            result.push(1);
            result.extend_from_slice(&checksum);
        } else {
            result.push(0);
        }
        for checksum in checksums {
            result.extend_from_slice(&checksum);
        }
        result
    }

    /// Recreate the checked expansion record for a change already proved
    /// independent. Unchanged slots, including hosts, must match byte for byte.
    pub(crate) fn rebind_expansion(
        &self,
        prior: &[[u8; 32]],
        root: [u8; 32],
        recorded: &[u8],
    ) -> Option<Vec<u8>> {
        let (&flag, body) = recorded.split_last()?;
        if flag != 1 || prior.len() != self.artifacts.len() || prior.is_empty() {
            return None;
        }
        let mut prefix = Self::graph_checksums(prior.iter().copied());
        prefix.extend_from_slice(&root);
        let old = body.strip_prefix(prefix.as_slice())?;
        let checksums = self.checksums();
        let start = checksums.len().checked_sub(prior.len() * 32)?;
        if old.len() != checksums.len() || old[..start] != checksums[..start] {
            return None;
        }
        let (recorded, _) = old[start..].as_chunks::<32>();
        for ((artifact, hash), checksum) in self.artifacts.iter().zip(prior).zip(recorded) {
            if artifact.manifest.hash == *hash && artifact.index.metadata.checksum() != *checksum {
                return None;
            }
        }
        let mut bytes = self.identities();
        bytes.extend_from_slice(&root);
        bytes.extend_from_slice(&checksums);
        bytes.push(flag);
        Some(bytes)
    }

    /// Compares the semantic records a source checker can read, independent
    /// of native object contents and the capability at which they were published.
    pub(crate) fn experimental_front_end_checksums(&self) -> Option<Vec<u8>> {
        use sha2::{Digest, Sha256};

        let builtins = flux_metadata::builtins::payload_checksum()?;
        let slots: std::collections::HashMap<_, _> = self
            .artifacts
            .iter()
            .enumerate()
            .map(|(index, artifact)| (artifact.manifest.hash, index as u64))
            .collect();
        let mut hash = Sha256::new();
        hash.update(b"flux-front-end-inputs-v1");
        hash.update(builtins);
        hash.update((self.artifacts.len() as u64).to_le_bytes());
        for artifact in &self.artifacts {
            // References in each section use the producer's slots. Compare
            // where those slots resolve in the current ordered graph as well.
            hash.update((artifact.manifest.dependencies.len() as u64).to_le_bytes());
            for dep in &artifact.manifest.dependencies {
                if let Some(slot) = slots.get(dep) {
                    hash.update([1]);
                    hash.update(slot.to_le_bytes());
                } else {
                    hash.update([0]);
                    hash.update(dep);
                }
            }
            hash.update(experimental_section_digest(artifact)?);
        }
        Some(hash.finalize().to_vec())
    }

    /// The published hash of each dependency, which binds everything a
    /// checked dependent read, plus the built-in payload.
    pub(crate) fn identities(&self) -> Vec<u8> {
        Self::graph_checksums(self.artifacts.iter().map(|artifact| artifact.manifest.hash))
    }

    /// The crate hash of each package whose source an edit cannot change,
    /// plus the built-in payload. `None` if every dependency is one.
    pub(crate) fn immutable_contents(&self) -> Option<Vec<u8>> {
        let immutable: Vec<_> = (self.artifacts.iter())
            .filter(|artifact| artifact.manifest.immutable)
            .map(|artifact| artifact.manifest.content)
            .collect();
        (immutable.len() < self.artifacts.len())
            .then(|| Self::graph_checksums(immutable.into_iter()))
    }

    pub(crate) fn all_linkable(&self, staging: Option<&std::path::Path>) -> bool {
        self.artifacts.iter().all(|artifact| {
            artifact.manifest.linkable
                || staging.is_some_and(|staging| artifact.path.parent() == Some(staging))
        })
    }
}

pub(crate) struct CheckedFingerprint {
    manifest: Manifest,
    semantic: [u8; 32],
    checksum: [u8; 32],
}

impl CheckedFingerprint {
    pub(crate) fn hash(&self) -> [u8; 32] {
        self.manifest.hash
    }
}

type CheckedDependencyGraph = (Vec<std::sync::Arc<CheckedFingerprint>>, Vec<[u8; 32]>);

type FingerprintSlot =
    std::sync::Arc<std::sync::Mutex<Option<(Stamp, std::sync::Arc<CheckedFingerprint>)>>>;

/// Per-build fingerprints for checked dependencies shared by its library jobs.
#[derive(Default)]
pub struct CheckedFingerprints {
    entries: std::sync::Mutex<std::collections::BTreeMap<PathBuf, FingerprintSlot>>,
}

impl CheckedFingerprints {
    pub(crate) fn resolve(
        &self,
        paths: &[PathBuf],
        known: &[[u8; 32]],
        dependency_files: &[&std::path::Path],
        cache: &FreshArtifacts,
    ) -> Result<CheckedDependencyGraph, String> {
        resolve_with(
            paths,
            known,
            Some(dependency_files),
            |path| self.read(path, cache),
            |artifact| &artifact.manifest,
        )
    }

    fn read(
        &self,
        path: &std::path::Path,
        cache: &FreshArtifacts,
    ) -> Result<std::sync::Arc<CheckedFingerprint>, String> {
        let slot = self
            .entries
            .lock()
            .expect("checked library fingerprint cache poisoned")
            .entry(path.to_owned())
            .or_default()
            .clone();
        let mut slot = slot
            .lock()
            .expect("checked library fingerprint slot poisoned");
        let stamp = Stamp::settled_file(path);
        if let Some((before, fingerprint)) = slot.as_ref()
            && stamp == Some(*before)
        {
            return Ok(fingerprint.clone());
        }
        let artifact = cache.read_resolved(path, ArchiveRead::Metadata)?;
        let semantic = experimental_section_digest(&artifact)
            .ok_or("cannot fingerprint checked library semantics")?;
        let fingerprint = std::sync::Arc::new(CheckedFingerprint {
            manifest: artifact.manifest,
            semantic,
            checksum: artifact.index.metadata.checksum(),
        });
        *slot = stamp
            .filter(|stamp| Stamp::settled_file(path) == Some(*stamp))
            .map(|stamp| (stamp, fingerprint.clone()));
        Ok(fingerprint)
    }
}

static SECTION_DIGESTS: std::sync::Mutex<std::collections::BTreeMap<[u8; 32], [u8; 32]>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

fn section_digest_for(exact: [u8; 32]) -> Option<[u8; 32]> {
    SECTION_DIGESTS
        .lock()
        .expect("semantic digest cache poisoned")
        .get(&exact)
        .copied()
}

fn remember_section_digest(exact: [u8; 32], digest: [u8; 32]) {
    let mut entries = SECTION_DIGESTS
        .lock()
        .expect("semantic digest cache poisoned");
    if entries.len() >= 1024 {
        entries.clear();
    }
    entries.insert(exact, digest);
}

fn experimental_section_digest(artifact: &Resolved) -> Option<[u8; 32]> {
    let exact = artifact.index.metadata.checksum();
    if let Some(digest) = section_digest_for(exact) {
        return Some(digest);
    }
    let digest = compute_section_digest(artifact)?;
    remember_section_digest(exact, digest);
    Some(digest)
}

fn compute_section_digest(artifact: &Resolved) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};

    let view = artifact.view().ok()?;
    let mut hash = Sha256::new();
    for section in [3, 5, 6, 8] {
        let bytes = view.section(section).ok()?;
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    Some(hash.finalize().into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Recheck {
    Full,
    LowerBodies,
    Collect,
}

/// Reads the prior checked output. A metadata read can reject reuse, while
/// keeping a linkable output requires a full read.
///
/// `checked` lists what the earlier check depended on: its first `identities`
/// bytes the dependencies' published hashes, the rest their exact metadata.
/// Matching identities alone carry the earlier result over; the returned flag
/// says whether the metadata matched too and no input of the crate changed,
/// so that dependency IR loaded on demand was validated already and the
/// source can expand to what it expanded to before.
pub(crate) fn reusable_library(
    output: &std::path::Path,
    checked: &[u8],
    identities: usize,
    cache: Option<&FreshArtifacts>,
    read: ArchiveRead,
) -> Result<(Manifest, Recheck, bool), String> {
    let artifact = if let Some(cache) = cache {
        cache.read_resolved(output, read)?
    } else {
        let bytes = std::fs::read(output).map_err(|e| e.to_string())?;
        Resolved::new(output.to_owned(), bytes)?
    };
    let view = artifact.view()?;
    let (recheck, exact) = match view.section(4)?.split_last() {
        Some((&flag, recorded))
            if !checked.is_empty()
                && recorded.len() == checked.len()
                && recorded[..identities] == checked[..identities] =>
        {
            let recheck = match flag {
                0 => Recheck::LowerBodies,
                1 => Recheck::Collect,
                _ => Recheck::Full,
            };
            // An edited input changes what the source expands to, so loading
            // the items alone to compare the expansion would repeat the load.
            let exact = recorded == checked
                && Snapshot::from_bytes(view.section(2)?)
                    .is_ok_and(|snapshot| snapshot.inputs_current());
            (recheck, exact)
        }
        _ => (Recheck::Full, false),
    };
    Ok((artifact.manifest, recheck, exact))
}

/// Reserves the identifiers and sources of `artifacts`, in order, until the
/// first one that cannot be read.
fn prepare_batch<'a>(
    layout: &mut ItemArchiveLayout,
    db: &mut SourceDb,
    dependencies: &[Dependency],
    artifacts: &'a [Resolved],
    resolver: &std::sync::Arc<dyn flux_hir::ProcMacroResolver>,
) -> (Vec<PreparedHir<'a>>, Option<String>) {
    let mut prepared: Vec<PreparedHir<'a>> = Vec::with_capacity(artifacts.len());
    for artifact in artifacts {
        let result = artifact.view().and_then(|view| {
            prepare_hir(
                view,
                |hash| {
                    dependencies
                        .iter()
                        .find(|dep| &dep.hash == hash)
                        .map(|dep| (dep.krate, &dep.indices))
                        .or_else(|| {
                            prepared
                                .iter()
                                .find(|hir| &hir.hash == hash)
                                .map(|hir| hir.prepared.identity())
                        })
                },
                resolver.clone(),
                layout,
                db,
            )
        });
        match result {
            Ok(hir) => prepared.push(hir),
            Err(error) => return (prepared, Some(error)),
        }
    }
    (prepared, None)
}

type DecodedRow<'a> = (usize, DecodedRecords<'a>);

/// The rows of a run of dependencies, which other threads decode while the
/// owner of the staging state appends them in order.
pub(crate) struct DecodedBatch<'a> {
    /// The tables that the first dependency's rows follow.
    start: ItemArchiveLayout,
    /// The staging sources with those of the whole batch.
    db: SourceDb,
    decode_signatures: bool,
    decoded: Vec<DecodedSlot<'a>>,
    receiver: std::sync::mpsc::Receiver<DecodedRow<'a>>,
}

/// Decodes `artifacts` on up to `workers` threads of `scope`, of the `total`
/// that the job has.
fn decode_batch<'scope, 'a: 'scope>(
    scope: &'scope std::thread::Scope<'scope, '_>,
    (mut db, start): (SourceDb, ItemArchiveLayout),
    dependencies: &[Dependency],
    artifacts: &'a [Resolved],
    resolver: &std::sync::Arc<dyn flux_hir::ProcMacroResolver>,
    decode_signatures: bool,
    (workers, total): (usize, usize),
) -> DecodedBatch<'a> {
    // A cached graph needs only the validated identities. Read the bytes
    // in parallel when we have to decode a graph.
    if artifacts
        .iter()
        .any(|artifact| artifact.bytes.get().is_none())
    {
        let read = |group: &[Resolved]| {
            for artifact in group {
                // Ordered decoding reports any errors stored by these reads.
                let _ = artifact.read_bytes();
            }
        };
        std::thread::scope(|scope| {
            let mut groups = artifacts.chunks(artifacts.len().div_ceil(workers));
            let first = groups.next().unwrap_or_default();
            for group in groups {
                if std::thread::Builder::new()
                    .spawn_scoped(scope, move || read(group))
                    .is_err()
                {
                    read(group);
                }
            }
            read(first);
        });
    }
    let mut layout = start;
    let (prepared, first_error) = flib::time("prepare dependency layouts", || {
        prepare_batch(&mut layout, &mut db, dependencies, artifacts, resolver)
    });
    let mut decoded: Vec<_> = artifacts.iter().map(|_| DecodedSlot::default()).collect();
    if let Some(error) = first_error {
        decoded[prepared.len()].items = Some(Err(error));
    }
    let mut work = Vec::with_capacity(prepared.len() * 2);
    for (index, (hir, artifact)) in prepared.into_iter().zip(artifacts).enumerate() {
        if decode_signatures {
            let bytes = artifact.view().and_then(|view| view.section(5));
            let records = Records::Signatures(bytes, hir.names.ids.clone());
            work.push(DependencyWork::new(index, records));
        }
        work.push(DependencyWork::new(index, Records::Items(Box::new(hir))));
    }
    // Small batches finish quickly with all slots decoding. With a
    // larger batch, leave a slot for ordered append and prioritize its
    // first inputs while giving larger archives a head start.
    let streaming = workers >= 4;
    let helpers = if streaming {
        workers.min(total - 1)
    } else {
        workers - 1
    };
    work.sort_unstable_by_key(|row| {
        (
            streaming && row.index >= helpers * 2,
            std::cmp::Reverse(row.weight),
        )
    });
    let pending = std::sync::Arc::new(std::sync::Mutex::new(work.into_iter()));
    let (sender, receiver) = std::sync::mpsc::channel();
    let drain = |sender: std::sync::mpsc::Sender<DecodedRow<'a>>| {
        let pending = pending.clone();
        move || {
            loop {
                let next = pending
                    .lock()
                    .expect("dependency HIR queue poisoned")
                    .next();
                let Some(work) = next else { break };
                let index = work.index;
                if sender.send((index, work.decode())).is_err() {
                    break;
                }
            }
        }
    };
    let started = (0..helpers)
        .take_while(|_| {
            std::thread::Builder::new()
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, drain(sender.clone()))
                .is_ok()
        })
        .count();
    if !streaming || started == 0 {
        drain(sender)();
    }
    DecodedBatch {
        start,
        db,
        decode_signatures,
        decoded,
        receiver,
    }
}

/// A batch that starts decoding as soon as the suite's layout is known, for
/// the load that later appends it to the suite's tables.
pub(crate) struct EarlyBatch<'a>(pub(crate) std::sync::mpsc::Receiver<DecodedBatch<'a>>);

/// Decodes every dependency in `inputs` before the suite's own rows exist.
pub(crate) fn decode_early<'scope, 'a: 'scope>(
    scope: &'scope std::thread::Scope<'scope, '_>,
    suite: flux_metadata::builtins::SuiteLayout,
    inputs: &'a DependencyInputs,
) -> Result<Option<DecodedBatch<'a>>, String> {
    let total = flux_codegen::workers::limit().get();
    let workers = total.min(inputs.artifacts.len() / 2);
    if workers <= 1 {
        return Ok(None);
    }
    let resolver: std::sync::Arc<dyn flux_hir::ProcMacroResolver> =
        std::sync::Arc::new(flux_proc_macro_host::FlibHostResolver::default());
    Ok(Some(decode_batch(
        scope,
        (suite.db, suite.items),
        &suite_dependencies(&suite.indices)?,
        &inputs.artifacts,
        &resolver,
        true,
        (workers, total),
    )))
}

fn suite_dependencies(indices: &[CrateIndices]) -> Result<Vec<Dependency>, String> {
    let hashes = embedded_hashes()?;
    if hashes.len() != indices.len() {
        return Err("the built-in suite has other crates than this compiler".into());
    }
    Ok((hashes.into_iter().zip(indices).enumerate())
        .map(|(i, (hash, indices))| Dependency::embedded(i, hash, indices.clone()))
        .collect())
}

impl DependencyState {
    /// Starts with the compiler-owned embedded libraries and their signature tables.
    pub fn new() -> Result<Self, String> {
        if let Some(suite) = flux_metadata::builtins::active() {
            Self::from_interface(&suite.db, &suite.items, &suite.sigs, &suite.indices)
        } else {
            let items = flux_hir::Core::get().items.clone();
            let dependencies = Self::prefix_dependencies(&items, &compiler_identity()?);
            let sigs = &flux_ty::LibraryTypes::get().sigs;
            Ok(Self::with_prefix(
                SourceDb::new(),
                items,
                sigs.fork_for_extension(),
                dependencies,
            ))
        }
    }

    /// Starts from the staged suite, whose crates own the rows in `indices`.
    pub(crate) fn from_interface(
        db: &SourceDb,
        items: &ItemTree,
        sigs: &Signatures,
        indices: &[CrateIndices],
    ) -> Result<Self, String> {
        Ok(Self::with_prefix(
            db.fork(),
            items.clone(),
            sigs.fork_for_extension(),
            suite_dependencies(indices)?,
        ))
    }

    fn with_prefix(
        db: SourceDb,
        mut items: ItemTree,
        sigs: Signatures,
        dependencies: Vec<Dependency>,
    ) -> Self {
        items.core = items.counts();
        Self {
            db,
            items,
            sigs,
            mir: FileMir {
                panic_strategy: flux_metadata::builtins::selected_strategy(),
                deferred_functions: Default::default(),
                bodies: Default::default(),
                closures: Default::default(),
                consts: Default::default(),
                const_values: Default::default(),
                discriminants: Default::default(),
                diagnostics: Vec::new(),
                warnings: Vec::new(),
                bugs: Vec::new(),
            },
            dependencies,
            objects: Vec::new(),
            required_instances: Vec::new(),
            requirement_count: 0,
            count_requirements: false,
            function_summaries: Default::default(),
            roots: Vec::new(),
        }
    }

    fn prefix_dependencies(items: &ItemTree, compiler: &[u8; 32]) -> Vec<Dependency> {
        (items.crates.iter().zip(CrateIndices::collect_all(items)))
            .enumerate()
            .map(|(i, (data, indices))| {
                let hash = embedded_hash(compiler, data.name.as_str());
                Dependency::embedded(i, hash, indices)
            })
            .collect()
    }

    /// Loads exact artifact dependencies. Failure consumes the unpublished staging state.
    pub fn load(self, paths: &[std::path::PathBuf]) -> Result<Self, String> {
        self.load_with_files(paths, None)
    }

    pub(crate) fn load_with_files(
        self,
        paths: &[std::path::PathBuf],
        dependency_files: Option<&[&std::path::Path]>,
    ) -> Result<Self, String> {
        let inputs = self.resolve(paths, dependency_files, None, ArchiveRead::Full)?;
        self.load_inputs(&inputs, false, false, true, None)
    }

    pub(crate) fn resolve(
        &self,
        paths: &[std::path::PathBuf],
        dependency_files: Option<&[&std::path::Path]>,
        cache: Option<&FreshArtifacts>,
        read: ArchiveRead,
    ) -> Result<DependencyInputs, String> {
        let known: Vec<_> = self.dependencies.iter().map(|dep| dep.hash).collect();
        DependencyInputs::resolve(paths, &known, dependency_files, cache, read)
    }

    fn fork_prefix(&mut self) -> Option<Self> {
        flib::time("fork dependency prefix", || {
            self.items.freeze();
            self.sigs.freeze();
            let mut items = self.items.clone();
            if self.db.has_proc_macros() {
                crate::flib_build::check_dependencies::detach_macro_hosts(&mut items).ok()?;
                items.macros.freeze();
            }
            let mut sigs = self.sigs.clone();
            sigs.type_ids = self.sigs.type_ids.fork();
            Some(DependencyState {
                db: self.db.fork(),
                items,
                sigs,
                mir: self.mir.fork_imports(),
                dependencies: self.dependencies.clone(),
                objects: Vec::new(),
                required_instances: self.required_instances.clone(),
                requirement_count: self.requirement_count,
                count_requirements: self.count_requirements,
                function_summaries: self.function_summaries.clone(),
                roots: Vec::new(),
            })
        })
    }

    /// Keep a single checked prefix for a warm executable. Only deferred
    /// metadata checks use it. Every request resolves the current archives
    /// and supplies new root slots and a fresh MIR validation context.
    pub(crate) fn load_incremental_check(
        self,
        inputs: &DependencyInputs,
        timings: bool,
    ) -> Result<Self, String> {
        if inputs.artifacts.len() < 2
            || !incremental_check_enabled()
            || !inputs.metadata_fits(32 * 1024 * 1024, false)
        {
            return self.load_deferred_inputs(inputs, false, true, None);
        }
        let count = inputs.artifacts.len() - 1;
        let checksums = DependencyInputs::graph_checksums(
            inputs.artifacts[..count]
                .iter()
                .map(|artifact| artifact.index.metadata.checksum()),
        );
        let saved = LAST_IMPORT_PREFIX
            .lock()
            .expect("daemon check prefix poisoned")
            .take();
        let mut state = if let Some(saved) = saved.filter(|saved| {
            saved.archives == count
                && saved.checksums == checksums
                && saved.state.mir.panic_strategy == flux_metadata::builtins::selected_strategy()
        }) {
            if timings {
                eprintln!("reused {count} unchanged dependency archives");
            }
            saved.state
        } else {
            self.load_range(inputs, 0..count, (false, true, false, true), None)?
        };
        if let Some(prefix) = state.fork_prefix() {
            let saved = ImportPrefix {
                checksums,
                archives: count,
                state: prefix,
            };
            let previous = LAST_IMPORT_PREFIX
                .lock()
                .expect("daemon check prefix poisoned")
                .replace(saved);
            drop(previous);
        }
        state.load_import_suffix(inputs, true, count, true)
    }

    pub(crate) fn load_inputs(
        self,
        inputs: &DependencyInputs,
        hir_only: bool,
        defer_functions: bool,
        link_dependency_objects: bool,
        early: Option<EarlyBatch<'_>>,
    ) -> Result<Self, String> {
        self.load_range(
            inputs,
            0..inputs.artifacts.len(),
            (hir_only, defer_functions, link_dependency_objects, false),
            early,
        )
    }

    pub(crate) fn load_deferred_inputs(
        self,
        inputs: &DependencyInputs,
        hir_only: bool,
        defer_functions: bool,
        early: Option<EarlyBatch<'_>>,
    ) -> Result<Self, String> {
        self.load_range(
            inputs,
            0..inputs.artifacts.len(),
            (hir_only, defer_functions, false, true),
            early,
        )
    }

    /// Read native objects while leaving indexed function and closure MIR
    /// to the consumers that reach those bodies.
    pub(crate) fn load_link_inputs(
        self,
        inputs: &DependencyInputs,
        early: Option<EarlyBatch<'_>>,
    ) -> Result<Self, String> {
        self.load_range(
            inputs,
            0..inputs.artifacts.len(),
            (false, true, true, true),
            early,
        )
    }

    pub(crate) fn load_import_suffix(
        self,
        inputs: &DependencyInputs,
        defer_functions: bool,
        prefix: usize,
        defer_closures: bool,
    ) -> Result<Self, String> {
        self.load_range(
            inputs,
            prefix..inputs.artifacts.len(),
            (false, defer_functions, false, defer_closures),
            None,
        )
    }

    fn load_range(
        mut self,
        inputs: &DependencyInputs,
        range: std::ops::Range<usize>,
        flags: (bool, bool, bool, bool),
        early: Option<EarlyBatch<'_>>,
    ) -> Result<Self, String> {
        let resolver = std::sync::Arc::new(flux_proc_macro_host::FlibHostResolver::default());
        if range.start != 0 && self.db.has_proc_macros() {
            use flux_hir::ProcMacroResolver;
            crate::flib_build::check_dependencies::map_macro_hosts(
                &mut self.items,
                |descriptor| resolver.resolve(&descriptor),
            )?;
        }
        let resolver: std::sync::Arc<dyn flux_hir::ProcMacroResolver> = resolver;
        self.roots.clone_from(&inputs.roots);
        let artifacts = &inputs.artifacts[range];
        let early = (early.filter(|_| !flags.0))
            .and_then(|early| early.0.recv().ok())
            .filter(|batch| {
                batch.start == ItemArchiveLayout::new(&self.items)
                    && batch.decoded.len() == artifacts.len()
            });
        let total = flux_codegen::workers::limit().get();
        if let Some(batch) = early {
            return self.append_batch(artifacts, batch, &resolver, flags, total);
        }
        let workers = total.min(artifacts.len() / 2);
        if workers <= 1 {
            let mut ids = Vec::with_capacity(artifacts.len());
            for artifact in artifacts {
                ids.push(self.append_tables(artifact, None, &resolver, flags.0)?);
            }
            self.append_ir(artifacts, ids, flags, total)?;
            return Ok(self);
        }
        std::thread::scope(|scope| {
            let batch = decode_batch(
                scope,
                (self.db.fork(), ItemArchiveLayout::new(&self.items)),
                &self.dependencies,
                artifacts,
                &resolver,
                !flags.0,
                (workers, total),
            );
            self.append_batch(artifacts, batch, &resolver, flags, total)
        })
    }

    fn append_batch(
        mut self,
        artifacts: &[Resolved],
        batch: DecodedBatch<'_>,
        resolver: &std::sync::Arc<dyn flux_hir::ProcMacroResolver>,
        flags: (bool, bool, bool, bool),
        total: usize,
    ) -> Result<Self, String> {
        let DecodedBatch {
            db,
            decode_signatures,
            mut decoded,
            receiver,
            ..
        } = batch;
        self.db = db;
        let mut ids = Vec::with_capacity(artifacts.len());
        for (index, artifact) in artifacts.iter().enumerate() {
            while !decoded[index].is_ready(decode_signatures) {
                let (ready, records) = receiver.recv().expect("dependency decoder stopped");
                decoded[ready].add(records);
            }
            let DecodedSlot { items, signatures } = std::mem::take(&mut decoded[index]);
            let hir = (items.expect("dependency decoded"))
                .map_err(|error| format!("{}: {error}", artifact.path.display()))?;
            let result = DecodedDependency {
                hir: *hir,
                signatures,
            };
            ids.push(self.append_tables(artifact, Some(result), resolver, flags.0)?);
        }
        self.append_ir(artifacts, ids, flags, total)?;
        Ok(self)
    }

    /// Adds the items and the signatures of one archive. The signatures have
    /// no lookup tables until [`DependencyState::append_ir`].
    fn append_tables(
        &mut self,
        artifact: &Resolved,
        decoded: Option<DecodedDependency<'_>>,
        resolver: &std::sync::Arc<dyn flux_hir::ProcMacroResolver>,
        hir_only: bool,
    ) -> Result<IdMap, String> {
        let context = |error| format!("{}: {error}", artifact.path.display());
        let ((mut dependency, ids), signatures) = if let Some(decoded) = decoded {
            let hir = flib::time("HIR append", || {
                decoded.hir.append(&mut self.items, &mut self.db)
            })
            .map_err(context)?;
            (hir, decoded.signatures)
        } else {
            let hir = load_hir(
                artifact.view().map_err(context)?,
                &mut self.db,
                &mut self.items,
                &self.dependencies,
                resolver.clone(),
            )
            .map_err(context)?;
            (hir, None)
        };
        if dependency.hash != artifact.manifest.hash {
            return Err(context("inconsistent artifact identity".into()));
        }
        if !hir_only {
            let signatures = signatures.unwrap_or_else(|| {
                let bytes = artifact.view()?.section(5)?;
                Records::decode_signatures(bytes, ids.clone())
            });
            flib::time("signature append", || {
                signatures.map(|rows| rows.append(&mut self.sigs))
            })
            .map_err(context)?;
        }
        let rows = artifact.view().and_then(|view| view.section(7));
        dependency.rows = flux_hir::flib::CrateRows::from_bytes(rows.map_err(context)?);
        self.dependencies.push(dependency);
        Ok(ids)
    }

    /// Reads the MIR of `artifacts`, the last dependencies, whose items and
    /// signatures are here. No archive's MIR refers to another's, so threads
    /// read them in any order and this one adds them in dependency order.
    fn append_ir(
        &mut self,
        artifacts: &[Resolved],
        ids: Vec<IdMap>,
        (hir_only, defer_functions, link_dependency_objects, defer_closures): (
            bool,
            bool,
            bool,
            bool,
        ),
        total: usize,
    ) -> Result<(), String> {
        if hir_only || artifacts.is_empty() {
            return Ok(());
        }
        flib::time("signature indexes", || {
            self.sigs.append_flib_indexes(&self.items)
        });
        let tables = ArchiveTables::new(&self.items, &self.sigs).map_err(|e| e.to_string())?;
        let context = IrContext {
            items: &self.items,
            sigs: &self.sigs,
            tables,
            panic_strategy: self.mir.panic_strategy,
            count_requirements: self.count_requirements,
        };
        let first = self.dependencies.len() - artifacts.len();
        let workers = total.min(artifacts.len());
        let decode = |index: usize, ids: IdMap| {
            let artifact = &artifacts[index];
            let defer = defer_functions.then_some((artifact, defer_closures));
            let dependency = &self.dependencies[first + index];
            context.decode(artifact.view()?, dependency, ids, defer, total / workers)
        };
        let size = |index: usize| {
            let section = artifacts[index].index.metadata.section_range(8);
            section.map_or(0, |bytes| bytes.len())
        };
        let mut work: Vec<_> = ids.into_iter().enumerate().collect();
        // The largest last, so that threads take them first and end together.
        work.sort_by_key(|&(index, _)| size(index));
        let work = std::sync::Mutex::new(work);
        let (own, helpers) =
            flux_codegen::workers::share(artifacts.len(), workers, 1, |next, _| {
                let mut decoded = Vec::new();
                while next().is_some() {
                    let row = work.lock().expect("dependency MIR queue poisoned").pop();
                    let (index, ids) = row.expect("one row for each job");
                    decoded.push((index, decode(index, ids)));
                }
                decoded
            });
        let helpers = (helpers.into_iter())
            .flat_map(|rows| rows.unwrap_or_else(|panic| std::panic::resume_unwind(panic)));
        let mut decoded: Vec<_> = own.into_iter().chain(helpers).collect();
        decoded.sort_unstable_by_key(|&(index, _)| index);
        flib::time("MIR append", || {
            for ((index, ir), artifact) in decoded.into_iter().zip(artifacts) {
                let error = |error| format!("{}: {error}", artifact.path.display());
                let DecodedIr { mir, loaded } = ir.map_err(error)?;
                (self.mir.append_archive(mir, &tables)).map_err(|e| error(e.to_string()))?;
                self.required_instances.extend(loaded.required_instances);
                self.requirement_count += loaded.requirement_count;
                let functions = &self.dependencies[first + index].indices.functions;
                (self.function_summaries).append(loaded.function_summary, functions);
                if link_dependency_objects {
                    artifact.append_native_objects(&mut self.objects)?;
                }
            }
            Ok(())
        })
    }
}

fn artifact_target() -> Result<String, String> {
    flux_codegen::Target::host()
        .map(|t| t.triple().to_owned())
        .ok_or_else(|| "unsupported flux artifact target".into())
}

/// The artifact capability needed by the requested compilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    Metadata,
    Object,
}

/// Checks recorded package inputs without decoding dependency IR or parsing source.
pub fn is_fresh(
    bytes: &[u8],
    configuration: &[u8],
    dependencies: &[[u8; 32]],
    environment: Option<&std::collections::BTreeMap<String, String>>,
    capability: Capability,
) -> Result<bool, String> {
    let index = match ArtifactIndex::decode(bytes) {
        Ok(index) => index,
        Err(_) => return Ok(false),
    };
    let artifact = index.view(bytes);
    if capability == Capability::Object && artifact.object().is_none() {
        return Ok(false);
    }
    let section = artifact.section(2)?;
    if section.is_empty() {
        return Ok(false);
    }
    let snapshot = match Snapshot::from_bytes(section) {
        Ok(s) => s,
        Err(_) => return Ok(false),
    };
    snapshot.is_fresh(configuration, dependencies, environment)
}

type OutputLock = std::sync::Arc<std::sync::Mutex<()>>;

const MAX_STAMPED_ARTIFACTS: usize = 4096;

type StampedArtifacts = std::sync::Mutex<BoundedCache<PathBuf, StampedArtifact>>;
type ValidationArtifacts = std::sync::Mutex<std::collections::BTreeMap<PathBuf, StampedArtifact>>;

/// Artifacts read by any build in this process, by path. Each entry is
/// checked against the file's settled stamp, so a daemon's later builds
/// reuse it until the file changes.
fn stamped_artifacts() -> &'static StampedArtifacts {
    static ENTRIES: StampedArtifacts =
        std::sync::Mutex::new(BoundedCache::new(MAX_STAMPED_ARTIFACTS));
    &ENTRIES
}

#[cfg(test)]
pub(crate) static CACHE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Artifacts that the running request has read and that have not settled.
static OBSERVED: Observed<std::sync::Arc<FreshArtifact>> = Observed::new();

/// Clears process-wide caches of previously read dependency archives.
pub fn clear_cache() {
    let stamped = {
        let mut entries = stamped_artifacts()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        std::mem::replace(&mut *entries, BoundedCache::new(MAX_STAMPED_ARTIFACTS))
    };
    drop(stamped);
    crate::session::reset(&SECTION_DIGESTS);
    crate::session::reset(&LAST_IMPORT_PREFIX);
    crate::session::reset(&RETAINED_NATIVE_OBJECTS);
    if let Some(metadata) = RETAINED_METADATA.get() {
        crate::session::reset(metadata);
    }
}

/// Returns the number of cached stamped artifacts currently retained in memory.
pub fn cache_len() -> usize {
    stamped_artifacts()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .len()
}

fn cached_freshness(path: &std::path::Path, stamp: Stamp) -> Option<std::sync::Arc<FreshArtifact>> {
    stamped_artifacts()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(path)
        .filter(|cached| cached.stamp == stamp)
        .map(|cached| cached.artifact.clone())
}

fn remember_freshness(
    path: &std::path::Path,
    stamp: Stamp,
    artifact: &std::sync::Arc<FreshArtifact>,
) {
    stamped_artifacts()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(
            path.to_owned(),
            StampedArtifact {
                stamp,
                settled: true,
                artifact: artifact.clone(),
            },
        );
}

/// Reads and verifies a library as a check does, which then finds the result
/// if the file has settled. Returns the sources that it was compiled from.
pub(crate) fn read_ahead(path: &std::path::Path) -> Option<Snapshot> {
    let artifacts = FreshArtifacts::for_check_validation(path.parent()?);
    artifacts.read(path).ok()?.snapshot.clone()
}

pub(crate) struct ReboundArchive {
    bytes: Vec<u8>,
    artifact: std::sync::Arc<FreshArtifact>,
}

impl ReboundArchive {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

type ReboundArchives =
    std::sync::Mutex<std::collections::BTreeMap<PathBuf, std::sync::Arc<ReboundArchive>>>;

/// Validated metadata shared by the workers of one package build.
#[derive(Default)]
pub struct FreshArtifacts {
    pub(crate) independent: crate::flib_build::unused_exports::Changes,
    file_backed_mir: bool,
    retain_native_objects: bool,
    indexes: std::sync::Mutex<std::collections::BTreeMap<std::path::PathBuf, StampedIndex>>,
    output_directory: Option<std::path::PathBuf>,
    verify_disk_archives: bool,
    output_locks: std::sync::Mutex<std::collections::BTreeMap<std::path::PathBuf, OutputLock>>,
    validation: Option<ValidationArtifacts>,
    retained_check_graph: Option<std::sync::atomic::AtomicBool>,
    cold_check: std::sync::OnceLock<ColdCheckRetention>,
    staged_archive: Option<std::sync::Mutex<Option<staged_archive::StagedArchive>>>,
    rebound: std::sync::OnceLock<ReboundArchives>,
    import_prefix: std::sync::OnceLock<PlannedPrefix>,
}

struct ColdCheckRetention {
    root: PathBuf,
    shared: std::collections::BTreeSet<PathBuf>,
}

struct PlannedPrefix {
    producer: std::path::PathBuf,
    consumer: std::path::PathBuf,
    saved: std::sync::Mutex<Option<ImportPrefix>>,
}

fn incremental_check_enabled() -> bool {
    crate::session::daemon_serving()
        && std::env::var_os("FLUX_EXPERIMENT_CHECK_PREFIX_CACHE").is_some()
}

static LAST_IMPORT_PREFIX: std::sync::Mutex<Option<ImportPrefix>> = std::sync::Mutex::new(None);

/// The loaded graph of the first of a crate's dependencies.
pub(crate) struct ImportPrefix {
    checksums: Vec<u8>,
    archives: usize,
    state: DependencyState,
}

impl ImportPrefix {
    /// Loads all of `inputs` for a job that reads metadata.
    pub(crate) fn load(state: DependencyState, inputs: &DependencyInputs) -> Result<Self, String> {
        Ok(Self {
            checksums: inputs.checksums(),
            archives: inputs.artifacts.len(),
            state: state.load_deferred_inputs(inputs, false, true, None)?,
        })
    }

    /// The graph, if it was made of exactly `inputs`.
    pub(crate) fn complete(self, inputs: &DependencyInputs) -> Option<DependencyState> {
        (self.archives == inputs.artifacts.len() && self.describes(inputs)).then_some(self.state)
    }

    /// Whether `inputs` begin with the graph's archives. The complete
    /// artifact checksums bind the input records and their order, which also
    /// guarantee the old numeric IDs in the extended graph.
    fn describes(&self, inputs: &DependencyInputs) -> bool {
        self.state.mir.panic_strategy == flux_metadata::builtins::selected_strategy()
            && inputs.checksums().starts_with(&self.checksums)
    }

    /// How many archives of the crate it stands for.
    pub(crate) fn archives(&self) -> usize {
        self.archives
    }

    pub(crate) fn fork(&mut self) -> Option<Self> {
        Some(Self {
            checksums: self.checksums.clone(),
            archives: self.archives,
            state: self.state.fork_prefix()?,
        })
    }

    /// See [`DependencyState::count_requirements`].
    pub(crate) fn only_count_requirements(&mut self) {
        self.state.count_requirements = true;
        self.state.required_instances = Vec::new();
    }

    /// Loads the rest of `inputs`.
    pub(crate) fn load_suffix(
        self,
        inputs: &DependencyInputs,
        defer_functions: bool,
        defer_closures: bool,
    ) -> Result<DependencyState, String> {
        (self.state).load_import_suffix(inputs, defer_functions, self.archives, defer_closures)
    }
}

struct StampedArtifact {
    stamp: Stamp,
    /// Whether the stamp still describes the file in a later request.
    settled: bool,
    artifact: std::sync::Arc<FreshArtifact>,
}

#[derive(Clone)]
struct CheckedHir {
    bytes: std::ops::Range<usize>,
    digest: [u8; 32],
}

struct CheckedFile {
    path: std::path::PathBuf,
    stamp: Stamp,
    hir: Option<CheckedHir>,
}

impl CheckedFile {
    fn read_hir<T>(&self, visit: impl FnOnce(&[u8]) -> T) -> Option<T> {
        let mut file = std::fs::File::open(&self.path).ok()?;
        let meta = file.metadata().ok()?;
        if Stamp::of(&meta) != self.stamp {
            return None;
        }
        let result = if let Some(hir) = &self.hir {
            let bytes = ArchiveIndex::read_member(&mut file, &hir.bytes).ok()?;
            if blake3::hash(&bytes).as_bytes() != &hir.digest {
                return None;
            }
            visit(&bytes)
        } else {
            let (archive, bytes) = ArchiveIndex::read_metadata(&mut file, meta.len()).ok()?;
            let index = ArtifactIndex::from_framing(archive, &bytes, ArchiveRead::Metadata).ok()?;
            visit(index.view(&bytes).section(3).ok()?)
        };
        (Stamp::of(&file.metadata().ok()?) == self.stamp).then_some(result)
    }
}

impl StampedArtifact {
    fn checked_file(&self, path: &std::path::Path) -> CheckedFile {
        CheckedFile {
            path: path.to_owned(),
            stamp: self.stamp,
            hir: self.artifact.hir.clone(),
        }
    }
}

/// The settled files and source snapshots read by a successful graph check.
pub struct CheckedArtifacts {
    files: std::sync::Arc<[CheckedFile]>,
    sources: Vec<std::sync::Arc<FreshArtifact>>,
    source_inputs: freshness::CheckedSources,
    names: std::sync::Arc<std::sync::OnceLock<name_filter::NameFilter>>,
}

impl CheckedArtifacts {
    fn capture(mut files: Vec<CheckedFile>, sources: Vec<std::sync::Arc<FreshArtifact>>) -> Self {
        let source_inputs = freshness::CheckedSources::capture(
            sources
                .iter()
                .filter_map(|artifact| artifact.snapshot.as_ref()),
        );
        files.sort_by_key(|file| {
            std::cmp::Reverse(
                file.hir
                    .as_ref()
                    .map_or(file.stamp.file_len(), |hir| hir.bytes.len() as u64),
            )
        });
        Self {
            files: files.into(),
            sources,
            source_inputs,
            names: Default::default(),
        }
    }

    /// Whether validation of this graph also verifies the exact revisions
    /// used by a retained source check.
    pub fn covers_stamps(&self, stamps: &[(PathBuf, Stamp)]) -> bool {
        stamps.iter().all(|(path, stamp)| {
            self.files
                .iter()
                .any(|file| file.stamp == *stamp && file.path == *path)
        })
    }

    /// Exact HIR records contain the original and expanded source text,
    /// resolved symbols, and procedural macro token outputs.
    pub fn lacks_name(&self, name: &str, workers: usize) -> bool {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let workers = workers.min(self.files.len() / 4).max(1);
        if self
            .names
            .get()
            .is_some_and(|index| index.proves_absent(name.as_bytes()))
        {
            // The caller still checks the stamps of every file in this proof.
            return true;
        }
        let find = memchr::memmem::Finder::new(name);
        let has_proof = |checked: &CheckedFile| {
            checked.read_hir(|bytes| find.find(bytes).is_none()) == Some(true)
        };
        if workers == 1 {
            return self.files.iter().all(has_proof);
        }
        let next = AtomicUsize::new(0);
        let scan = || {
            std::iter::from_fn(|| self.files.get(next.fetch_add(1, Ordering::Relaxed)))
                .all(has_proof)
        };
        std::thread::scope(|scope| {
            let mut helpers = Vec::new();
            for _ in 1..workers {
                let Ok(helper) = std::thread::Builder::new().spawn_scoped(scope, scan) else {
                    break;
                };
                helpers.push(helper);
            }
            let mut absent = scan();
            for helper in helpers {
                absent &= helper.join().expect("check name worker panicked");
            }
            absent
        })
    }

    /// The worker reads only the recorded absolute ranges. The daemon can
    /// continue checking requests while it verifies and indexes the bytes.
    pub fn start_name_filter(&self, workers: usize) {
        use std::sync::atomic::{AtomicBool, Ordering};

        static INDEXING: AtomicBool = AtomicBool::new(false);
        struct Indexing;
        impl Drop for Indexing {
            fn drop(&mut self) {
                INDEXING.store(false, Ordering::Release);
            }
        }

        if std::env::var_os("FLUX_EXPERIMENT_CHECK_NAME_FILTER").is_none()
            || self
                .files
                .iter()
                .any(|file| file.hir.is_none() || !file.path.is_absolute())
            || INDEXING.swap(true, Ordering::Acquire)
        {
            return;
        }
        let indexing = Indexing;
        let files = self.files.clone();
        let names = std::sync::Arc::downgrade(&self.names);
        let workers = workers.min(files.len() / 4).clamp(1, 4);
        let _ = std::thread::Builder::new().spawn(move || {
            let _indexing = indexing;
            if let Some(index) = Self::index_names(&files, workers, || names.strong_count() == 0)
                && let Some(names) = names.upgrade()
            {
                let _ = names.set(index);
            }
        });
    }

    fn index_names(
        files: &[CheckedFile],
        workers: usize,
        discarded: impl Fn() -> bool + Sync,
    ) -> Option<name_filter::NameFilter> {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let next = AtomicUsize::new(0);
        let scan = || {
            let mut index = name_filter::NameFilter::new();
            while let Some(file) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                if discarded() {
                    return None;
                }
                file.read_hir(|bytes| index.insert(bytes))?;
            }
            Some(index)
        };
        std::thread::scope(|scope| {
            let mut helpers = Vec::new();
            for _ in 1..workers {
                let Ok(helper) = std::thread::Builder::new().spawn_scoped(scope, scan) else {
                    break;
                };
                helpers.push(helper);
            }
            let mut index = scan()?;
            for helper in helpers {
                index.merge(helper.join().expect("check name index worker panicked")?);
            }
            Some(index)
        })
    }

    pub fn is_current(&self, workers: usize) -> bool {
        use freshness::validation_chunk;

        let parallel = workers > 1;
        let Ok(directory) = std::env::current_dir() else {
            return false;
        };
        let current = |source: &std::sync::Arc<FreshArtifact>| {
            source
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.request_is_current(&directory))
        };
        let files_current = |files: &[CheckedFile]| {
            files.iter().all(|file| {
                std::fs::metadata(&file.path).is_ok_and(|meta| Stamp::of(&meta) == file.stamp)
            })
        };
        let check = |index| {
            validation_chunk(&self.sources, index, workers)
                .iter()
                .all(current)
                && (!parallel
                    || (self.source_inputs.chunk_is_current(index, workers)
                        && files_current(validation_chunk(&self.files, index, workers))))
        };
        let valid = std::thread::scope(|scope| {
            let helpers: Vec<_> = (1..workers)
                .map(|index| scope.spawn(move || check(index)))
                .collect();
            let mut valid = check(0);
            for helper in helpers {
                valid &= helper.join().expect("check validation worker panicked");
            }
            valid
        });
        valid && (parallel || (self.source_inputs.is_current() && files_current(&self.files)))
    }
}

struct StampedIndex {
    stamp: Stamp,
    index: std::sync::Arc<ArtifactIndex>,
    manifest: Manifest,
}

struct RetainedMetadata {
    bytes: std::sync::Weak<Vec<u8>>,
    reload: std::sync::Weak<ArchiveBytes>,
    backing_file: std::sync::Weak<DeferredMirFile>,
    index: std::sync::Arc<ArtifactIndex>,
    manifest: Manifest,
}

type RetainedMetadataCache = std::sync::Mutex<std::collections::HashMap<Stamp, RetainedMetadata>>;
static RETAINED_METADATA: OnceLock<RetainedMetadataCache> = OnceLock::new();

fn retained_metadata() -> &'static RetainedMetadataCache {
    RETAINED_METADATA.get_or_init(Default::default)
}

type NativeObjectKey = (Stamp, [u8; 32]);
type ObjectBuffer = std::sync::Arc<Vec<u8>>;

#[derive(Default)]
struct NativeObjects {
    buffers: std::collections::VecDeque<(NativeObjectKey, ObjectBuffer)>,
    bytes: usize,
}

impl NativeObjects {
    fn get(&mut self, key: NativeObjectKey) -> Option<ObjectBuffer> {
        let index = self.buffers.iter().position(|(stamp, _)| *stamp == key)?;
        let entry = self.buffers.remove(index).expect("found native object");
        let result = entry.1.clone();
        self.buffers.push_back(entry);
        Some(result)
    }

    fn remember(&mut self, key: NativeObjectKey, bytes: &ObjectBuffer) {
        const LIMIT: usize = 128 * 1024 * 1024;
        let size = bytes.capacity();
        if size > LIMIT || self.get(key).is_some() {
            return;
        }
        while self.bytes + size > LIMIT || self.buffers.len() >= 512 {
            let (_, old) = self.buffers.pop_front().expect("native object usage");
            self.bytes -= old.capacity();
        }
        self.bytes += size;
        self.buffers.push_back((key, bytes.clone()));
    }
}

static RETAINED_NATIVE_OBJECTS: std::sync::Mutex<NativeObjects> =
    std::sync::Mutex::new(NativeObjects {
        buffers: std::collections::VecDeque::new(),
        bytes: 0,
    });

pub struct FreshArtifact {
    manifest: Manifest,
    snapshot: Option<Snapshot>,
    hir: Option<CheckedHir>,
}

pub(crate) struct DependencyIdentities {
    pub ordered: Vec<[u8; 32]>,
    /// The crate hashes, in the same order.
    pub contents: Vec<[u8; 32]>,
    pub explicit: Vec<[u8; 32]>,
}

impl DependencyIdentities {
    fn collect<'a>(manifests: impl Iterator<Item = &'a Manifest>, explicit: Vec<[u8; 32]>) -> Self {
        let (ordered, contents) = manifests
            .map(|manifest| (manifest.hash, manifest.content))
            .unzip();
        Self {
            ordered,
            contents,
            explicit,
        }
    }
}

impl FreshArtifacts {
    pub(crate) fn prefix_producer(&self, output: &std::path::Path) -> bool {
        self.import_prefix
            .get()
            .is_some_and(|prefix| prefix.producer == output)
    }

    /// Share dependency imports between a library and an executable that
    /// uses it, for this request only. The consumer still opens its own
    /// archives.
    pub fn plan_import_prefix(&self, producer: &std::path::Path, consumer: &std::path::Path) {
        self.import_prefix.get_or_init(|| PlannedPrefix {
            producer: producer.to_owned(),
            consumer: consumer.to_owned(),
            saved: Default::default(),
        });
    }

    pub(crate) fn save_import_prefix(
        &self,
        output: &std::path::Path,
        inputs: &DependencyInputs,
        state: &mut DependencyState,
    ) {
        let Some(prefix) = self
            .import_prefix
            .get()
            .filter(|prefix| prefix.producer == output)
        else {
            return;
        };
        if inputs.artifacts.is_empty() {
            return;
        }
        let copy = state.fork_prefix().map(|state| ImportPrefix {
            checksums: inputs.checksums(),
            archives: inputs.artifacts.len(),
            state,
        });
        *prefix.saved.lock().expect("import prefix cache poisoned") = copy;
    }

    pub(crate) fn take_import_prefix(
        &self,
        output: &std::path::Path,
        inputs: &DependencyInputs,
    ) -> Option<ImportPrefix> {
        let prefix = self
            .import_prefix
            .get()
            .filter(|prefix| prefix.consumer == output)?;
        let saved = prefix
            .saved
            .lock()
            .expect("import prefix cache poisoned")
            .take()?;
        (saved.archives < inputs.artifacts.len() && saved.describes(inputs)).then_some(saved)
    }

    pub fn output_lock(&self, path: &std::path::Path) -> OutputLock {
        self.output_locks
            .lock()
            .expect("shared host output locks poisoned")
            .entry(path.to_owned())
            .or_default()
            .clone()
    }

    /// Only a package build's own output directory gets disk cache records.
    pub fn for_outputs(directory: &std::path::Path) -> Self {
        Self {
            output_directory: Some(directory.to_owned()),
            file_backed_mir: crate::session::daemon_serving()
                && std::env::var_os("FLUX_EXPERIMENT_FILE_BACKED_MIR").is_some(),
            retain_native_objects: crate::session::daemon_serving()
                && std::env::var_os("FLUX_EXPERIMENT_NATIVE_OBJECT_CACHE").is_some(),
            verify_disk_archives: flib::use_standard_build_cache_sync(),
            ..Self::default()
        }
    }

    pub fn for_package_outputs(directory: &std::path::Path, output: &std::path::Path) -> Self {
        let warm = output.is_file();
        let keep_edited =
            warm && std::env::var_os("FLUX_EXPERIMENT_KEEP_EDITED_DEPENDENCIES").is_some();
        let reuse_staged =
            warm && std::env::var_os("FLUX_EXPERIMENT_REUSE_STAGED_ARCHIVE").is_some();
        Self {
            retained_check_graph: keep_edited.then(Default::default),
            staged_archive: reuse_staged.then(Default::default),
            ..Self::for_outputs(directory)
        }
    }

    /// Keep the first archives in the graph for downstream freshness reads.
    /// Later jobs can use more of these than the last library in the chain.
    pub(crate) fn remember_rebound(&self, path: &std::path::Path, archive: ReboundArchive) {
        let mut entries = self
            .rebound
            .get_or_init(Default::default)
            .lock()
            .expect("rebound archive cache poisoned");
        let retained = entries.values().map(|a| a.bytes.capacity()).sum::<usize>();
        if entries.len() < 32 && retained + archive.bytes.capacity() <= staged_archive::MAX_BYTES {
            entries.insert(path.to_owned(), std::sync::Arc::new(archive));
        }
    }

    pub fn stage_archive(&self, path: &std::path::Path) {
        if let Some(slot) = &self.staged_archive {
            *slot.lock().expect("staged archive cache poisoned") =
                Some(staged_archive::StagedArchive::new(path));
        }
    }

    pub fn publish_staged_archive(&self, from: &std::path::Path, output: &std::path::Path) {
        if let Some(slot) = &self.staged_archive
            && let Some(archive) = slot.lock().expect("staged archive cache poisoned").as_mut()
        {
            archive.publish(from, output);
        }
    }

    pub(crate) fn take_staged_objects(&self, path: &std::path::Path) -> Option<Vec<u8>> {
        self.staged_archive
            .as_ref()?
            .lock()
            .expect("staged archive cache poisoned")
            .as_mut()?
            .take_objects(path)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn visit_staged_objects<T>(
        &self,
        visit: impl FnOnce(&std::path::Path, &[u8]) -> T,
    ) -> Option<T> {
        let slot = self
            .staged_archive
            .as_ref()?
            .lock()
            .expect("staged archive cache poisoned");
        let (path, bytes) = slot.as_ref()?.validated_objects()?;
        Some(visit(path, bytes))
    }

    /// During a warm graph rebuild, retain the first stale package's
    /// dependency graph before checking the packages that use it.
    pub(crate) fn keep_dependency_snapshot(
        &self,
        check: bool,
        output: &std::path::Path,
        only_builtins: bool,
    ) -> bool {
        if let Some(cold) = self.cold_check.get() {
            return cold.root == output || cold.shared.contains(output);
        }
        match &self.retained_check_graph {
            Some(retained) => {
                // Built-ins occupy a separate cache slot. An edited leaf
                // need not evict or suppress its consumer's checked graph.
                output.is_file()
                    && (only_builtins || !retained.swap(true, std::sync::atomic::Ordering::Relaxed))
            }
            None => check || output.is_file(),
        }
    }

    pub fn limit_cold_check_retention(
        &self,
        root: PathBuf,
        shared: std::collections::BTreeSet<PathBuf>,
    ) {
        self.cold_check
            .get_or_init(|| ColdCheckRetention { root, shared });
    }

    pub(crate) fn retain_checked_source(&self, output: &std::path::Path) -> bool {
        self.cold_check.get().is_none_or(|cold| cold.root == output)
    }

    /// Shares artifact reads across one check of a graph whose outputs will
    /// all be left in place. The caller must verify the stamps before use.
    pub fn for_check_validation(directory: &std::path::Path) -> Self {
        Self {
            validation: Some(Default::default()),
            ..Self::for_outputs(directory)
        }
    }

    pub fn validation_is_current(&self) -> bool {
        self.validation.as_ref().is_some_and(|validation| {
            validation
                .lock()
                .expect("check validation cache poisoned")
                .iter()
                .all(|(path, cached)| {
                    std::fs::metadata(path).is_ok_and(|meta| Stamp::of(&meta) == cached.stamp)
                })
        })
    }

    /// Loads the settled archive records before a first check of the graph.
    /// The caller still validates the sources and the recorded stamps.
    pub fn prefetch_freshness(&self, paths: &[&std::path::Path], workers: usize) {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let next = AtomicUsize::new(0);
        let load = || {
            while let Some(&path) = paths.get(next.fetch_add(1, Ordering::Relaxed)) {
                if Stamp::settled_file(path).is_some() {
                    let _ = self.read(path);
                }
            }
        };
        std::thread::scope(|scope| {
            for _ in 1..workers {
                if std::thread::Builder::new()
                    .spawn_scoped(scope, load)
                    .is_err()
                {
                    break;
                }
            }
            load();
        });
    }

    pub fn has_validated_artifact(&self, path: &std::path::Path) -> bool {
        self.validation.as_ref().is_some_and(|validation| {
            validation
                .lock()
                .expect("check validation cache poisoned")
                .contains_key(path)
        })
    }

    /// Keeps the proof for a dependency-closed subset that passed full
    /// freshness checks. Other archive reads can belong to dirty libraries.
    pub fn library_proof<'a>(
        &self,
        outputs: impl Iterator<Item = &'a std::path::Path>,
    ) -> Option<CheckedArtifacts> {
        let validation = self
            .validation
            .as_ref()?
            .lock()
            .expect("check validation cache poisoned");
        let mut files = Vec::new();
        let mut sources = Vec::new();
        for path in outputs {
            let entry = validation.get(path).filter(|entry| entry.settled)?;
            entry.artifact.snapshot.as_ref()?;
            files.push(entry.checked_file(path));
            sources.push(entry.artifact.clone());
        }
        drop(validation);
        Some(CheckedArtifacts::capture(files, sources))
    }

    /// Keeps the proof for successful source checks whose states are still in
    /// the request's read cache. Exclude any source checked by the edit path.
    pub fn checked_artifacts<'a>(
        &self,
        all_outputs: impl Iterator<Item = &'a std::path::Path>,
        unedited_outputs: impl Iterator<Item = &'a std::path::Path>,
    ) -> Option<CheckedArtifacts> {
        let validation = self
            .validation
            .as_ref()?
            .lock()
            .expect("check validation cache poisoned");
        if !all_outputs
            .into_iter()
            .all(|path| validation.contains_key(path))
            || validation.values().any(|entry| !entry.settled)
        {
            return None;
        }
        let sources = unedited_outputs
            .map(|path| {
                let artifact = &validation.get(path)?.artifact;
                artifact.snapshot.as_ref()?;
                Some(artifact.clone())
            })
            .collect::<Option<Vec<_>>>()?;
        let files = validation
            .iter()
            .map(|(path, entry)| entry.checked_file(path))
            .collect();
        drop(validation);
        Some(CheckedArtifacts::capture(files, sources))
    }

    /// Reads explicitly enumerated package inputs within the scheduler's worker
    /// budget. The resolver consumes each result in its original input order.
    pub(crate) fn prefetch<'a>(
        &self,
        paths: &'a [std::path::PathBuf],
        files: &[&'a std::path::Path],
        read: ArchiveRead,
    ) -> std::collections::BTreeMap<&'a std::path::Path, Result<Resolved, String>> {
        use std::sync::atomic::{AtomicUsize, Ordering};

        const MIN_FILES_PER_WORKER: usize = 4;
        let budget = flux_codegen::workers::limit().get();
        if budget < 2 || paths.len() + files.len() < 2 * MIN_FILES_PER_WORKER {
            return Default::default();
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut queue: Vec<_> = paths
            .iter()
            .map(std::path::PathBuf::as_path)
            .chain(files.iter().copied())
            .filter(|path| seen.insert(*path))
            .collect();
        let workers = budget.min(queue.len() / MIN_FILES_PER_WORKER);
        if workers < 2 {
            return Default::default();
        }
        // Larger archives take longer to read and verify. Start them first
        // so one large archive does not outlast the other workers at the end.
        queue.sort_by_cached_key(|path| {
            std::cmp::Reverse(std::fs::metadata(path).map_or(0, |metadata| metadata.len()))
        });

        let next = AtomicUsize::new(0);
        let drain = || {
            std::iter::from_fn(|| queue.get(next.fetch_add(1, Ordering::Relaxed)).copied())
                .map(|path| (path, self.read_resolved(path, read)))
                .collect::<Vec<_>>()
        };
        std::thread::scope(|scope| {
            let mut helpers = Vec::new();
            for _ in 1..workers {
                let Ok(helper) = std::thread::Builder::new().spawn_scoped(scope, drain) else {
                    break;
                };
                helpers.push(helper);
            }
            let mut results: std::collections::BTreeMap<_, _> = drain().into_iter().collect();
            for helper in helpers {
                results.extend(helper.join().expect("dependency artifact reader panicked"));
            }
            results
        })
    }

    /// Reads a dependency archive. A matching settled stamp can reuse the
    /// index and, for metadata reads, bytes already held by another consumer.
    pub(crate) fn read_resolved(
        &self,
        path: &std::path::Path,
        read: ArchiveRead,
    ) -> Result<Resolved, String> {
        use std::io::Read;

        let io_error = |error| format!("cannot read {}: {error}", path.display());
        let mut file = std::fs::File::open(path).map_err(io_error)?;
        let metadata = file.metadata().map_err(io_error)?;
        let length = metadata.len();
        let before = Stamp::of(&metadata);
        if read == ArchiveRead::SplitObjects
            && self.validation.as_ref().is_some_and(|validation| {
                validation
                    .lock()
                    .expect("check validation cache poisoned")
                    .get(path)
                    .is_some_and(|checked| checked.stamp != before)
            })
        {
            return Err(format!("{} changed since validation", path.display()));
        }
        let ahead = crate::compile_ahead::take_archive(path, before, read);
        let managed = self
            .output_directory
            .as_ref()
            .is_some_and(|root| path.starts_with(root));
        if read != ArchiveRead::Full && managed {
            let cacheable = metadata.is_file() && before.settled();
            let finish = |file: &mut std::fs::File, mut artifact: Resolved| {
                let mut remember = None;
                if read == ArchiveRead::SplitObjects
                    && let Some(range) = artifact.index.archive.object_range()
                {
                    let checksum = artifact.index.linkage.object_checksum;
                    let key = checksum
                        .filter(|_| cacheable && self.retain_native_objects)
                        .map(|checksum| (before, checksum));
                    let cached = key.and_then(|key| {
                        RETAINED_NATIVE_OBJECTS
                            .lock()
                            .expect("native object cache poisoned")
                            .get(key)
                    });
                    artifact.objects = if let Some(cached) = cached {
                        Some(cached)
                    } else {
                        // Use the same file and framing as the validated metadata.
                        let bytes = ArchiveIndex::read_member(file, range).map_err(io_error)?;
                        if Some(flib::digest(&bytes)) != checksum {
                            return Err(format!(
                                "{}: flux artifact object checksum mismatch; rebuild the artifact",
                                path.display()
                            ));
                        }
                        remember = key;
                        Some(std::sync::Arc::new(bytes))
                    };
                }
                if artifact.backing_file.is_none()
                    && self.file_backed_mir
                    && artifact.index.archive.metadata_range().len() >= 1024 * 1024
                {
                    artifact.backing_file =
                        DeferredMirFile::retain(file, |bytes| *blake3::hash(bytes).as_bytes());
                }
                if Stamp::of(&file.metadata().map_err(io_error)?) != before {
                    return Err(format!("{} changed while reading", path.display()));
                }
                if let Some(key) = remember {
                    RETAINED_NATIVE_OBJECTS
                        .lock()
                        .expect("native object cache poisoned")
                        .remember(
                            key,
                            artifact.objects.as_ref().expect("verified native object"),
                        );
                }
                Ok(artifact)
            };
            let reuse = || {
                let entries = retained_metadata()
                    .lock()
                    .expect("retained metadata cache poisoned");
                let entry = entries.get(&before)?;
                let backing_file = self
                    .file_backed_mir
                    .then(|| entry.backing_file.upgrade())
                    .flatten();
                let bytes = entry
                    .reload
                    .upgrade()
                    .filter(|bytes| bytes.get().is_some() || backing_file.is_some())
                    .or_else(|| {
                        entry
                            .bytes
                            .upgrade()
                            .map(|bytes| std::sync::Arc::new(Ok(bytes).into()))
                    })
                    .or_else(|| {
                        // A native link with a retained graph may only need
                        // the stamped index and verified object. Load the
                        // metadata on first use even without an open handle.
                        (backing_file.is_some()
                            || (self.file_backed_mir && read == ArchiveRead::SplitObjects))
                            .then(|| std::sync::Arc::new(ArchiveBytes::new()))
                    })?;
                Some(Resolved {
                    path: path.to_owned(),
                    bytes,
                    objects: None,
                    backing_file,
                    index: entry.index.clone(),
                    manifest: entry.manifest.clone(),
                })
            };
            if cacheable && let Some(artifact) = reuse() {
                let artifact = finish(&mut file, artifact)?;
                if let Some(backing) = &artifact.backing_file
                    && let Some(entry) = retained_metadata()
                        .lock()
                        .expect("retained metadata cache poisoned")
                        .get_mut(&before)
                {
                    entry.reload = std::sync::Arc::downgrade(&artifact.bytes);
                    entry.backing_file = std::sync::Arc::downgrade(backing);
                }
                return Ok(artifact);
            }
            let (archive, bytes) = ArchiveIndex::read_metadata(&mut file, length)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            let mut index = ArtifactIndex::from_framing(archive, &bytes, ArchiveRead::Metadata)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            index.deferred_stamp = cacheable.then_some(before);
            let manifest = manifest_from_view(index.view(&bytes))?;
            let artifact = finish(
                &mut file,
                Resolved {
                    path: path.to_owned(),
                    bytes: std::sync::Arc::new(Ok(std::sync::Arc::new(bytes)).into()),
                    objects: None,
                    backing_file: None,
                    index: std::sync::Arc::new(index),
                    manifest,
                },
            )?;
            if cacheable {
                // The initial check already verified this settled dependency.
                // Keep its small freshness record for the first edit.
                if self.cold_check.get().is_some()
                    && !artifact.manifest.linkable
                    && cached_freshness(path, before).is_none()
                    && let Ok(view) = artifact.view()
                    && let Ok(bytes) = view.section(2)
                    && let Ok(snapshot) = Snapshot::from_bytes(bytes)
                {
                    let fresh = std::sync::Arc::new(FreshArtifact {
                        manifest: artifact.manifest.clone(),
                        snapshot: Some(snapshot),
                        hir: view.checked_hir(),
                    });
                    remember_freshness(path, before, &fresh);
                }
                let mut entries = retained_metadata()
                    .lock()
                    .expect("retained metadata cache poisoned");
                if entries.len() >= 512 {
                    entries.retain(|_, entry| {
                        entry.bytes.strong_count() != 0
                            || entry.reload.strong_count() != 0
                            || entry.backing_file.strong_count() != 0
                    });
                    if entries.len() >= 512 {
                        entries.clear();
                    }
                }
                // Do not keep the bytes or a descriptor alive just for the index.
                entries.insert(
                    before,
                    RetainedMetadata {
                        bytes: std::sync::Arc::downgrade(artifact.read_bytes()?),
                        reload: std::sync::Arc::downgrade(&artifact.bytes),
                        backing_file: artifact
                            .backing_file
                            .as_ref()
                            .map(std::sync::Arc::downgrade)
                            .unwrap_or_default(),
                        index: artifact.index.clone(),
                        manifest: artifact.manifest.clone(),
                    },
                );
            }
            return Ok(artifact);
        }
        let cacheable = before.settled() && managed;
        if let Some(artifact) = ahead.filter(|_| cacheable) {
            return Ok(artifact);
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(io_error)?;
        if Stamp::of(&file.metadata().map_err(io_error)?) != before {
            return Err(format!("{} changed while reading", path.display()));
        }
        if !cacheable {
            return Resolved::new(path.to_owned(), bytes)
                .map_err(|error| format!("{}: {error}", path.display()));
        }

        let indexes = self
            .indexes
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(previous) = indexes.get(path).filter(|entry| entry.stamp == before) {
            return Ok(Resolved {
                path: path.to_owned(),
                bytes: std::sync::Arc::new(Ok(std::sync::Arc::new(bytes)).into()),
                objects: None,
                backing_file: None,
                index: previous.index.clone(),
                manifest: previous.manifest.clone(),
            });
        }
        // Independent workers can validate different artifacts in parallel.
        drop(indexes);
        let artifact = Resolved::new(path.to_owned(), bytes)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        self.remember_index(
            path,
            before,
            artifact.index.clone(),
            artifact.manifest.clone(),
        );
        Ok(artifact)
    }

    fn remember_index(
        &self,
        path: &std::path::Path,
        stamp: Stamp,
        index: std::sync::Arc<ArtifactIndex>,
        manifest: Manifest,
    ) {
        self.indexes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(
                path.to_owned(),
                StampedIndex {
                    stamp,
                    index,
                    manifest,
                },
            );
    }

    pub fn read(&self, path: &std::path::Path) -> Result<std::sync::Arc<FreshArtifact>, String> {
        use std::io::Read;

        if let Some(slot) = &self.staged_archive
            && let Some(archive) = slot.lock().expect("staged archive cache poisoned").as_mut()
            && let Some(artifact) = archive.validate(path)
        {
            return Ok(artifact);
        }
        // An unsettled dependency can be reread by every downstream job.
        // Compare all bytes outside the lock before using the writer's proof.
        if let Some(entries) = self.rebound.get() {
            let saved = entries
                .lock()
                .expect("rebound archive cache poisoned")
                .get(path)
                .cloned();
            if let Some(saved) = saved
                && staged_archive::same_bytes(path, &saved.bytes).unwrap_or(false)
            {
                return Ok(saved.artifact.clone());
            }
        }
        if let Some(validation) = &self.validation
            && let Some(cached) = validation
                .lock()
                .expect("check validation cache poisoned")
                .get(path)
        {
            return Ok(cached.artifact.clone());
        }
        let known = || {
            let metadata = std::fs::metadata(path).ok()?;
            let stamp = metadata.is_file().then(|| Stamp::of(&metadata))?;
            let settled = stamp.settled();
            let artifact = if settled {
                cached_freshness(path, stamp)
            } else {
                Moment::of(stamp).and_then(|moment| OBSERVED.get(moment))
            }?;
            self.remember_validation(path, stamp, settled, &artifact);
            Some(artifact)
        };
        if let Some(artifact) = known() {
            return Ok(artifact);
        }
        static READERS: Readers = Readers::new();
        let _reader = READERS.enter(path);
        if let Some(artifact) = known() {
            return Ok(artifact);
        }
        let read_error = |error| format!("cannot read {}: {error}", path.display());
        let mut file = std::fs::File::open(path).map_err(read_error)?;
        let metadata = file.metadata().map_err(read_error)?;
        let before = Stamp::of(&metadata);
        let cacheable = metadata.is_file() && before.settled();
        let moment = metadata.is_file().then_some(before).and_then(Moment::of);
        if cacheable && let Some(artifact) = cached_freshness(path, before) {
            self.remember_validation(path, before, true, &artifact);
            return Ok(artifact);
        }
        let record = self
            .output_directory
            .as_ref()
            .filter(|root| cacheable && path.starts_with(root))
            .map(|_| fresh_record::path(path));
        // Only archives with native objects can use ordinary file sync. A
        // fresh process checks both checksums before trusting those archives.
        let cached = record
            .as_ref()
            .and_then(|record| {
                flib::time("freshness record lookup", || {
                    fresh_record::read(record, before)
                })
            })
            .filter(|artifact| !self.verify_disk_archives || !artifact.manifest.linkable);
        let mut staged = None;
        let artifact = if let Some(cached) = cached {
            if before != Stamp::of(&file.metadata().map_err(read_error)?) {
                return Err(format!("{} changed while reading", path.display()));
            }
            cached
        } else if self.verify_disk_archives && self.validation.is_some() {
            let (archive, bytes) = ArchiveIndex::read_metadata(&mut file, metadata.len())
                .map_err(|error| format!("{}: {error}", path.display()))?;
            let index = ArtifactIndex::from_framing(archive, &bytes, ArchiveRead::Metadata)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            let checksum = flib::time("archive object verification", || {
                index.archive.object_digest(&mut file)
            })
            .map_err(read_error)?;
            if checksum != index.linkage.object_checksum {
                return Err(format!(
                    "{}: flux artifact object checksum mismatch; rebuild the artifact",
                    path.display()
                ));
            }
            let view = index.view(&bytes);
            let manifest = manifest_from_view(view)?;
            let snapshot_bytes = view.section(2)?;
            let snapshot = Snapshot::from_bytes(snapshot_bytes).ok();
            let hir = view.checked_hir();
            if before != Stamp::of(&file.metadata().map_err(read_error)?) {
                return Err(format!("{} changed while reading", path.display()));
            }
            if !manifest.linkable
                && let Some(record) = record
            {
                fresh_record::record(
                    &record,
                    before,
                    view.section(1)?,
                    snapshot_bytes,
                    false,
                    hir.as_ref(),
                );
            }
            FreshArtifact {
                manifest,
                snapshot,
                hir,
            }
        } else {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).map_err(read_error)?;
            let parallel = !cacheable
                && std::env::var_os("FLUX_EXPERIMENT_PARALLEL_ARCHIVE_CHECKSUM").is_some();
            let index = ArtifactIndex::decode_full(&bytes, parallel)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            let view = index.view(&bytes);
            let manifest = manifest_from_view(view)?;
            let snapshot_bytes = view.section(2)?;
            let snapshot = Snapshot::from_bytes(snapshot_bytes).ok();
            let hir = view.checked_hir();
            let after = Stamp::of(&file.metadata().map_err(read_error)?);
            if before != after {
                return Err(format!("{} changed while reading", path.display()));
            }
            let staged_object = index.archive.object_range().cloned();
            if let Some(record) = record {
                if !self.verify_disk_archives || !manifest.linkable {
                    fresh_record::record(
                        &record,
                        before,
                        view.section(1)?,
                        snapshot_bytes,
                        manifest.linkable,
                        hir.as_ref(),
                    );
                }
                self.remember_index(path, before, std::sync::Arc::new(index), manifest.clone());
            }
            if self.staged_archive.is_some()
                && bytes.len() <= staged_archive::MAX_BYTES
                && let Some(object) = staged_object
            {
                staged = Some((bytes, object));
            }
            FreshArtifact {
                manifest,
                snapshot,
                hir,
            }
        };
        let artifact = std::sync::Arc::new(artifact);
        if cacheable {
            remember_freshness(path, before, &artifact);
        }
        if let Some((bytes, object)) = staged
            && let Some(slot) = &self.staged_archive
            && let Some(archive) = slot.lock().expect("staged archive cache poisoned").as_mut()
        {
            archive.remember(path, &artifact, bytes, object);
        }
        if let Some(moment) = moment {
            OBSERVED.insert(moment, artifact.clone());
        }
        if cacheable || moment.is_some() {
            self.remember_validation(path, before, cacheable, &artifact);
        }
        Ok(artifact)
    }

    fn remember_validation(
        &self,
        path: &std::path::Path,
        stamp: Stamp,
        settled: bool,
        artifact: &std::sync::Arc<FreshArtifact>,
    ) {
        if let Some(validation) = &self.validation {
            validation
                .lock()
                .expect("check validation cache poisoned")
                .insert(
                    path.to_owned(),
                    StampedArtifact {
                        stamp,
                        settled,
                        artifact: artifact.clone(),
                    },
                );
        }
    }

    pub(crate) fn dependencies(
        &self,
        paths: &[std::path::PathBuf],
        known: &[[u8; 32]],
        dependency_files: Option<&[&std::path::Path]>,
    ) -> Result<DependencyIdentities, String> {
        let (artifacts, roots) = resolve_with(
            paths,
            known,
            dependency_files,
            |path| self.read(path),
            |artifact| &artifact.manifest,
        )?;
        Ok(DependencyIdentities::collect(
            artifacts.iter().map(|artifact| &artifact.manifest),
            roots,
        ))
    }
}

impl FreshArtifact {
    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref()
    }

    pub(crate) fn library_identity(&self) -> ([u8; 32], [u8; 32]) {
        (self.manifest.hash, self.manifest.content)
    }

    pub(crate) fn dependency_hashes(&self) -> &[[u8; 32]] {
        &self.manifest.dependencies
    }

    pub fn matches_content(&self, content: [u8; 32]) -> bool {
        self.manifest.content == content
    }

    pub fn is_fresh(
        &self,
        configuration: &[u8],
        dependencies: &[[u8; 32]],
        environment: Option<&std::collections::BTreeMap<String, String>>,
        capability: Capability,
    ) -> Result<bool, String> {
        if capability == Capability::Object && !self.manifest.linkable {
            return Ok(false);
        }
        self.snapshot.as_ref().map_or(Ok(false), |snapshot| {
            snapshot.is_fresh(configuration, dependencies, environment)
        })
    }
}

fn validate_linkage(
    artifact: ArtifactView<'_>,
    object_hash: impl FnOnce() -> Option<[u8; 32]>,
) -> Result<Linkage, String> {
    let section = artifact
        .index
        .metadata
        .section_range(9)
        .ok_or("missing flux metadata section 9")?;
    let mut d = Decoder::new(&artifact.metadata_bytes()[section.clone()]);
    let abi = u32::decode(&mut d).map_err(|e| e.to_string())?;
    if abi != 2 {
        return Err(format!(
            "unsupported flux linkage ABI {abi}; expected 2; rebuild the artifact"
        ));
    }
    let target = String::decode(&mut d).map_err(|e| e.to_string())?;
    if target != artifact_target()? {
        return Err("flux artifact target mismatch; rebuild the artifact".into());
    }
    let checksum = Option::<Vec<u8>>::decode(&mut d).map_err(|e| e.to_string())?;
    let requirements = d.blob().map_err(|e| e.to_string())?;
    let end = section.start + d.position();
    let namespace = if d.remaining() == 0 {
        None
    } else {
        Some(decode_hash(&mut d)?)
    };
    d.finish().map_err(|e| e.to_string())?;
    let object_checksum = match (checksum, artifact.has_object()) {
        (None, false) => None,
        (Some(checksum), true)
            if checksum.len() == 32
                && object_hash().is_none_or(|hash| checksum.as_slice() == hash) =>
        {
            let checksum = checksum
                .try_into()
                .expect("validated object checksum length");
            Some(checksum)
        }
        _ => return Err("flux artifact object checksum mismatch; rebuild the artifact".into()),
    };
    Ok(Linkage {
        namespace,
        object_checksum,
        requirements: end - requirements.len()..end,
        requirements_digest: *blake3::hash(requirements).as_bytes(),
    })
}

/// The length of an encoded instance list.
fn requirement_count(bytes: &[u8]) -> Result<usize, String> {
    let count = bytes
        .first_chunk()
        .ok_or("invalid object requirement list")?;
    Ok(u32::from_le_bytes(*count) as usize)
}

fn decode_requirements(
    items: &ItemTree,
    bytes: &[u8],
    ids: IdMap,
) -> Result<(Vec<flux_ty::Instance>, IdMap), String> {
    let mut decoder = Decoder::with_ids(bytes, ids);
    let instances = Vec::<flux_ty::Instance>::decode(&mut decoder).map_err(|e| e.to_string())?;
    decoder.finish().map_err(|e| e.to_string())?;
    validate_required_instances(items, &instances)?;
    Ok((instances, decoder.ids))
}

fn validate_required_instances(
    items: &ItemTree,
    instances: &[flux_ty::Instance],
) -> Result<(), String> {
    for instance in instances {
        let function = items
            .functions
            .get(instance.function)
            .ok_or("invalid object requirement function")?;
        let owner_count = match function.owner {
            Some(flux_hir::Owner::Impl(id)) => items.impls[id].generics.len(),
            Some(flux_hir::Owner::Trait(id)) => 1 + items.traits[id].generics.len(),
            None => 0,
        };
        let count = function.generics.len() + owner_count;
        if instance.args.len() != count
            || instance
                .args
                .iter()
                .any(|ty| ty.has_params() || ty.has_infer() || ty.has_error())
        {
            return Err("invalid concrete object requirement".into());
        }
    }
    Ok(())
}
