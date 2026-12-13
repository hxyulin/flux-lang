//! Validates the dependency inputs of a native specialization and its probe.

use std::collections::HashSet;

use object::read::macho::{MachHeader, MachOFile64};
use object::{Architecture, LittleEndian, Object, ObjectKind, ObjectSection, SectionKind};

use super::{DependencyInputs, Resolved};

impl Resolved {
    pub(crate) fn metadata_checksum(&self) -> [u8; 32] {
        self.index.metadata.checksum()
    }

    /// The producer is recompiled from a verified single-function edit.
    /// Every other changed archive must keep its semantic rows and object.
    pub(crate) fn specialization_invariants(&self, producer: bool) -> Option<[u8; 32]> {
        let mut digest = blake3::Hasher::new();
        digest.update(&self.native_namespace()?);
        if !producer {
            digest.update(&super::experimental_section_digest(self)?);
            digest.update(&self.native_checksum()?);
        }
        digest.update(&self.requirements().ok()?);
        Some(digest.finalize().into())
    }
}

pub(crate) struct SpecializationInputs {
    pub code: [u8; 32],
    pub link: [u8; 32],
    pub graph: DependencyInputs,
    /// The last library's ordinary function bodies are absent from this
    /// key. Publish it only if lowering left that function table untouched.
    pub requires_unread_leaf: bool,
}

impl DependencyInputs {
    pub(crate) fn previous_checksums(
        &self,
        mut previous: impl FnMut(&Resolved) -> Option<[u8; 32]>,
    ) -> Option<Vec<u8>> {
        let checksums = self
            .artifacts
            .iter()
            .map(&mut previous)
            .collect::<Option<Vec<_>>>()?;
        Some(Self::graph_checksums(checksums.into_iter()))
    }

    /// The last archive can be omitted from the executable probe key only
    /// when no other library depends on it or specializes its code.
    pub(crate) fn entry_prefix(&self, leaf: [u8; 32]) -> Option<Vec<u8>> {
        let (last, prefix) = self.artifacts.split_last()?;
        if prefix.is_empty()
            || last.manifest.hash != leaf
            || !last.manifest.linkable
            || prefix
                .iter()
                .any(|a| a.manifest.dependencies.contains(&leaf))
            || last.requirements().ok()?.as_ref() != 0u32.to_le_bytes()
        {
            return None;
        }
        Some(Self::graph_checksums(
            prefix.iter().map(|a| a.index.metadata.checksum()),
        ))
    }

    /// A library referenced only by the executable and without outstanding
    /// instances contributes no roots or templates to dependency specialization.
    /// Exclude it from the actual lowering graph as well as the code key.
    /// The executable still checks its interface and links its objects.
    pub(crate) fn specialization_inputs(&self) -> Option<SpecializationInputs> {
        let referenced: HashSet<_> = self
            .artifacts
            .iter()
            .flat_map(|artifact| artifact.manifest.dependencies.iter().copied())
            .collect();
        let mut code = blake3::Hasher::new();
        let mut link = blake3::Hasher::new();
        code.update(b"flux-specialization-dependencies-v2");
        link.update(b"flux-specialization-link-inputs-v1");
        code.update(&flux_metadata::builtins::payload_checksum()?);
        link.update(&flux_metadata::builtins::payload_checksum()?);
        let mut artifacts = Vec::new();
        let mut requires_unread_leaf = false;
        for (index, artifact) in self.artifacts.iter().enumerate() {
            let interface = artifact.manifest.hash;
            let leaf = !referenced.contains(&interface) && artifact.manifest.linkable;
            let requirements = if leaf {
                Some(artifact.requirements().ok()?)
            } else {
                None
            };
            // The length of the encoded instance vector is a u32.
            let independent = requirements
                .as_deref()
                .is_some_and(|bytes| bytes == 0u32.to_le_bytes());
            // When no library can be dropped, the last one may still ask
            // only for instances from earlier libraries or the builtins.
            // Keep it in the graph. Include its complete instance request,
            // native definitions and relocations alongside the interface
            // (items, signatures, templates, closures and constants).
            let shape = if independent {
                leaf_link_digest(artifact)
            } else if let Some(request) = requirements.as_deref()
                && index + 1 == self.artifacts.len()
                && artifacts.len() == index
                && std::env::var_os("FLUX_EXPERIMENT_UNREAD_SPECIALIZATIONS").is_some()
            {
                let summary = artifact.view().ok()?.section(6).ok()?;
                if summary.is_empty() {
                    return None;
                }
                let shape = leaf_link_digest(artifact)?;
                code.update(b"flux-unread-specialization-functions-v1");
                code.update(&interface);
                code.update(&artifact.native_namespace().unwrap_or(interface));
                code.update(&shape);
                code.update(blake3::hash(summary).as_bytes());
                code.update(request);
                requires_unread_leaf = true;
                Some(shape)
            } else {
                code.update(&artifact.index.metadata.checksum());
                None
            };
            let path = artifact.path.as_os_str().as_encoded_bytes();
            link.update(&(path.len() as u64).to_le_bytes());
            link.update(path);
            if let Some(shape) = shape {
                link.update(&[1]);
                link.update(&shape);
            } else {
                link.update(&[0]);
                link.update(&artifact.native_checksum()?);
            }
            if !independent {
                artifacts.push(artifact.clone());
            }
        }
        (requires_unread_leaf || artifacts.len() < self.artifacts.len()).then(|| {
            SpecializationInputs {
                code: *code.finalize().as_bytes(),
                link: *link.finalize().as_bytes(),
                requires_unread_leaf,
                // No source externs are resolved in this graph. The retained
                // libraries supply their own complete list of required instances.
                graph: DependencyInputs {
                    artifacts,
                    roots: Vec::new(),
                },
            }
        })
    }
}

fn leaf_link_digest(artifact: &Resolved) -> Option<[u8; 32]> {
    let objects = artifact.native_objects().ok()?;
    let mut digest = blake3::Hasher::new();
    digest.update(&(objects.len() as u64).to_le_bytes());
    for object in &objects {
        digest.update(&text_relocations(object.as_ref())?);
    }
    Some(*digest.finalize().as_bytes())
}

/// Keeps all the bytes that the arm64 Mach-O linker reads to resolve names
/// and find live code. Ignore only instruction bytes outside relocations;
/// relocation fields can carry in-place addends and must be kept.
fn text_relocations(bytes: &[u8]) -> Option<[u8; 32]> {
    let object = MachOFile64::<LittleEndian>::parse(bytes).ok()?;
    if object.architecture() != Architecture::Aarch64 || object.kind() != ObjectKind::Relocatable {
        return None;
    }
    let endian = object.endian();
    let text = object.section_by_name("__text")?;
    if text.kind() != SectionKind::Text
        || text.segment_name().ok()? != Some("__TEXT")
        || text.macho_section().flags.get(endian) & object::macho::SECTION_TYPE
            != object::macho::S_REGULAR
    {
        return None;
    }
    let (start, length) = text.file_range()?;
    let end = start.checked_add(length)?;
    let commands_end = 32 + u64::from(object.macho_header().sizeofcmds(endian));
    if start < commands_end || end > bytes.len() as u64 {
        return None;
    }
    // The expected layout puts the other input tables after the text. If a
    // table aliases its bytes they cannot be omitted from this fingerprint.
    let mut commands = object.macho_load_commands().ok()?;
    let mut symbols_after_text = false;
    while let Some(command) = commands.next().ok()? {
        if let Some(symbols) = command.symtab().ok()? {
            symbols_after_text = u64::from(symbols.symoff.get(endian)) >= end
                && u64::from(symbols.stroff.get(endian)) >= end;
        }
    }
    if !symbols_after_text
        || object.sections().any(|section| {
            (section.index() != text.index()
                && section
                    .file_range()
                    .is_some_and(|(offset, size)| size > 0 && offset < end))
                || (!section.macho_relocations().is_ok_and(|relocations| {
                    relocations.is_empty()
                        || u64::from(section.macho_section().reloff.get(endian)) >= end
                }))
        })
    {
        return None;
    }
    let mut digest = blake3::Hasher::new();
    digest.update(&start.to_le_bytes());
    digest.update(&length.to_le_bytes());
    digest.update(&bytes[..start as usize]);
    digest.update(&bytes[end as usize..]);
    for relocation in text.macho_relocations().ok()? {
        if relocation.r_scattered(endian, object::macho::CPU_TYPE_ARM64) {
            return None;
        }
        let info = relocation.info(endian);
        let offset = start.checked_add(u64::from(info.r_address))?;
        let limit = offset.checked_add(1 << info.r_length)?;
        if limit > end {
            return None;
        }
        digest.update(&bytes[offset as usize..limit as usize]);
    }
    Some(*digest.finalize().as_bytes())
}
