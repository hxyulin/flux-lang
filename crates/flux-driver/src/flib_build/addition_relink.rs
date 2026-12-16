//! Relinks an executable with a validated replacement library.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use object::{Object, ObjectSymbol, SymbolKind};

use super::{
    BuildOptions, ExecutableLink, ProjectedLibrary, SourceInput, dependency_symbols,
    link_executable, semantic, specialization_object,
};

pub enum Replacement<'a> {
    Archive(&'a Path),
    Projected(&'a ProjectedLibrary),
}

#[allow(clippy::too_many_arguments)]
pub fn link(
    input: &SourceInput,
    output: &Path,
    options: BuildOptions,
    native: &flux_codegen::NativeLink,
    old: crate::artifact_cache::Relink,
    producer: &Path,
    replacement: Replacement<'_>,
    artifacts: &semantic::FreshArtifacts,
) -> Result<bool, String> {
    let mut timings = crate::build::Timings::new(options.timings, "addition relink elapsed");
    let Some(own) = timings.time("read executable objects", || {
        crate::artifact_cache::read_relink_objects(&old.objects)
    }) else {
        return Ok(false);
    };
    let Some(effective_native) = effective_native(options, native, &old) else {
        return Ok(false);
    };
    let shared = match old.shared {
        Some(payload) => match specialization_object::read_linked(output, payload) {
            Some(object) => Some(object),
            None => return Ok(false),
        },
        None => None,
    };

    let (linked, range, checksums) = timings.time("read native archives", || {
        let read = semantic::ArchiveRead::SplitObjects;
        let mut prefetched = artifacts.prefetch(&old.dependencies, &[], read);
        let mut linked = Vec::new();
        let mut range = None;
        let mut checksums = Vec::with_capacity(old.dependencies.len());
        for path in &old.dependencies {
            let artifact = prefetched
                .remove(path.as_path())
                .unwrap_or_else(|| artifacts.read_resolved(path, read))?;
            let begin = linked.len();
            linked.extend(
                artifact
                    .native_objects()?
                    .into_iter()
                    .map(|bytes| (path.clone(), bytes)),
            );
            if path == producer {
                range = Some((begin..linked.len(), artifact.native_namespace()));
            }
            checksums.push(artifact.native_checksum());
        }
        Ok::<_, String>((linked, range, checksums.into_iter().collect()))
    })?;
    let Some((range, Some(namespace))) = range else {
        return Ok(false);
    };
    if !timings.time("verify dependency symbol set", || {
        verify_dependency_symbols(&linked, checksums, old.symbols)
    })? {
        return Ok(false);
    }
    let archived;
    let objects = match replacement {
        Replacement::Archive(path) => {
            let artifact = artifacts.read_resolved(path, semantic::ArchiveRead::SplitObjects)?;
            if artifact.native_namespace() != Some(namespace) {
                return Ok(false);
            }
            archived = artifact.native_objects()?;
            archived.iter().map(AsRef::as_ref).collect::<Vec<_>>()
        }
        Replacement::Projected(projected) => {
            if projected.namespace != namespace {
                return Ok(false);
            }
            projected.objects.iter().map(Vec::as_slice).collect()
        }
    };
    let before = linked[range.clone()]
        .iter()
        .map(|(_, bytes)| bytes.as_ref());
    let verified = timings.time("verify replacement symbols", || {
        let (old_defs, _) = symbols(before)?;
        let (new_defs, _) = symbols(objects.iter().copied())?;
        // Keep every existing definition. The rest of the graph only needs
        // inspecting if a new definition could collide with its symbols.
        if old_defs
            .iter()
            .any(|(name, shape)| new_defs.get(name) != Some(shape))
        {
            return Some(false);
        }
        if old_defs.len() == new_defs.len() {
            return Some(true);
        }
        let (defined, needed) = symbols(linked.iter().map(|(_, bytes)| bytes.as_ref()))?;
        let shared = (shared.as_ref())
            .map(|object| crate::flib::unpack_objects(object.bytes()))
            .transpose()
            .ok()?
            .unwrap_or_default();
        let own = own.iter().map(Vec::as_slice).chain(shared);
        let (own_symbols, own_needed) = symbols(own)?;
        Some(
            new_defs
                .keys()
                .filter(|name| !old_defs.contains_key(*name))
                .all(|name| {
                    !defined.contains_key(name)
                        && !needed.contains(name)
                        && !own_symbols.contains_key(name)
                        && !own_needed.contains(name)
                }),
        )
    });
    if verified != Some(true) {
        return Ok(false);
    }
    let mut refs: Vec<_> = linked
        .iter()
        .map(|(path, bytes)| (path.clone(), bytes.as_ref()))
        .collect();
    refs.splice(
        range,
        objects
            .into_iter()
            .map(|bytes| (producer.to_owned(), bytes)),
    );
    let result = link_executable(
        ExecutableLink {
            output,
            target: flux_codegen::Target::host().ok_or("unsupported host target")?,
            name: &input.name,
            options,
            native: &effective_native,
            dependencies: &refs,
            objects: &own,
            specialization: shared.as_ref(),
            image_revisions: None,
            native_ahead: None,
        },
        &mut timings,
    )?;
    for warning in result.warnings {
        eprintln!("warning: {warning}");
    }
    Ok(true)
}

fn effective_native(
    options: BuildOptions,
    native: &flux_codegen::NativeLink,
    old: &crate::artifact_cache::Relink,
) -> Option<flux_codegen::NativeLink> {
    let mut effective_native = options.native_link(native);
    for (name, kind) in &old.libraries {
        let kind = match kind {
            0 => flux_hir::NativeKind::Dylib,
            1 => flux_hir::NativeKind::Static,
            2 => flux_hir::NativeKind::Framework,
            _ => return None,
        };
        effective_native.add_library(flux_hir::NativeLibrary {
            name: flux_intern::Symbol::intern(name),
            kind,
        });
    }
    Some(effective_native)
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub fn native_projection(
    output: &Path,
    staged: &Path,
    options: BuildOptions,
    native: &flux_codegen::NativeLink,
    prior: &crate::artifact_cache::RelinkCandidate,
    producer: &Path,
    projected: &ProjectedLibrary,
) -> Option<crate::artifact_cache::native_split::Published> {
    let crate::artifact_cache::NativeInputs::NativeSplit(previous) = &prior.native else {
        return None;
    };
    if !options.jit || options.optimized() {
        return None;
    }
    let _strategy = crate::builtins::strategy_scope(options.panic_strategy).ok()?;
    let native = effective_native(options, native, &prior.relink)?;
    crate::artifact_cache::native_split::project(
        output,
        staged,
        &prior.relink,
        previous,
        &native,
        producer,
        &projected.objects,
    )
}

struct Verified {
    checksums: Vec<[u8; 32]>,
    symbols: [u8; 32],
}

// Keep only the last addition graph. Reads above authenticate every
// object member before this cache can identify it by its checksum.
static LAST: std::sync::Mutex<Option<Verified>> = std::sync::Mutex::new(None);
pub(super) fn clear() {
    crate::session::reset(&LAST);
}

fn verify_dependency_symbols(
    linked: &[(std::path::PathBuf, semantic::ObjectBytes)],
    checksums: Option<Vec<[u8; 32]>>,
    expected: [u8; 32],
) -> Result<bool, String> {
    let Some(checksums) = checksums else {
        return Ok(dependency_symbols(linked, None)? == expected);
    };
    let mut last = LAST.lock().expect("addition symbol cache poisoned");
    if let Some(previous) = last.as_ref()
        && previous.checksums == checksums
    {
        return Ok(previous.symbols == expected);
    }
    let symbols = dependency_symbols(linked, None)?;
    *last = Some(Verified { checksums, symbols });
    Ok(symbols == expected)
}

type Definitions<'a> = BTreeMap<&'a str, (SymbolKind, bool)>;

fn symbols<'a>(
    objects: impl IntoIterator<Item = &'a [u8]>,
) -> Option<(Definitions<'a>, BTreeSet<&'a str>)> {
    let mut defined = BTreeMap::new();
    let mut needed = BTreeSet::new();
    for bytes in objects {
        let object = object::File::parse(bytes).ok()?;
        for symbol in object.symbols().filter(|symbol| !symbol.is_local()) {
            let name = symbol.name().ok()?;
            if symbol.is_undefined() {
                needed.insert(name);
            } else {
                defined.insert(name, (symbol.kind(), symbol.is_weak()));
            }
        }
    }
    Some((defined, needed))
}
