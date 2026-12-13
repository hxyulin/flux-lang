//! Validate a library change against the last successful executable request.
//! Keep the previous library on disk so its consumers never see metadata
//! from a graph they have not checked.

use std::path::Path;
use std::process::ExitCode;

use crate::flib::semantic::{Capability, FreshArtifacts};
use crate::flib_build::{self, ArtifactOutput, ExternalLibraries, unused_exports};
use crate::{BuildOptions, CrateType};

use super::Request;

pub(super) fn try_reuse(
    producer: (&Request, &[&Path]),
    consumer: (&Request, &[&Path]),
    directory: &Path,
    options: BuildOptions,
    jobs: usize,
) -> Result<Option<ExitCode>, String> {
    let ((library, inputs), (binary, files)) = (producer, consumer);
    if library.macros.is_some()
        || !library.library
        || library.metadata_only != binary.check
        || !binary
            .externs
            .iter()
            .any(|(_, path)| path == &library.output)
    {
        return Ok(None);
    }
    let cache = FreshArtifacts::for_check_validation(directory);
    let Ok(old) = cache.read(&library.output) else {
        return Ok(None);
    };
    let Some(baseline) = old.snapshot() else {
        return Ok(None);
    };
    let source = library.source()?;
    let libraries = ExternalLibraries {
        externs: &library.externs,
        dependency_files: Some(inputs),
        cache: Some(&cache),
    };
    let Ok((config, deps, _)) = flib_build::freshness_configuration(
        &source,
        options,
        libraries,
        CrateType::Lib,
        &library.native.link(),
        binary.check,
        &cache,
    ) else {
        return Ok(None);
    };
    let Some((path, text, digest)) =
        baseline.edited_input(&config, &deps, source.environment.as_ref(), None)
    else {
        return Ok(None);
    };
    if !std::env::current_dir().is_ok_and(|cwd| cwd.join(&source.file) == path) {
        return Ok(None);
    }
    let Some((content, name)) = unused_exports::independent(
        &binary.output,
        binary.check,
        &old,
        path,
        &text,
        source.edition,
    ) else {
        return Ok(None);
    };

    // The old graph must still describe this exact client. Validate native
    // inputs and the executable itself on builds, just like an ordinary hit.
    let root = binary.source()?;
    let libs = ExternalLibraries {
        externs: &binary.externs,
        dependency_files: Some(files),
        cache: Some(&cache),
    };
    let Ok((config, deps, _)) = flib_build::freshness_configuration(
        &root,
        options,
        libs,
        CrateType::Bin,
        &binary.native.link(),
        binary.check,
        &cache,
    ) else {
        return Ok(None);
    };
    let current = || -> Result<bool, String> {
        if binary.check {
            Ok(cache.read(&binary.output).is_ok_and(|artifact| {
                artifact.matches_content(content)
                    && artifact
                        .is_fresh(
                            &config,
                            &deps,
                            root.environment.as_ref(),
                            Capability::Metadata,
                        )
                        .unwrap_or(false)
            }))
        } else {
            crate::artifact_cache::ensure_fresh_revision(
                &binary.output,
                &config,
                &deps,
                root.environment.as_ref(),
                Some(content),
            )
        }
    };
    if !current()? || !cache.validation_is_current() {
        return Ok(None);
    }

    let mut snapshot = None;
    let action = if binary.check {
        "Checking"
    } else {
        "Compiling"
    };
    eprintln!("{action} {}", library.name);
    if !crate::backend_workers::with_limit(jobs, || {
        flib_build::compile_native_pipelined(
            &source,
            ArtifactOutput {
                path: &library.output,
                pipeline: None,
                specializations: None,
                check: binary.check,
                stale_source: true,
                unpublished_snapshot: Some(&mut snapshot),
                checked_artifact: None,
            },
            options,
            CrateType::Lib,
            binary.check,
            libraries,
            &library.native.link(),
        )
    })? {
        return Ok(Some(ExitCode::FAILURE));
    }
    if !snapshot.is_some_and(|new| new.matches_edit(baseline.clone(), path, digest))
        || !current()?
        || !cache.validation_is_current()
    {
        return Ok(None);
    }
    binary.replay_warnings();
    eprintln!(
        "Reused {} after checking unused {}::{name}",
        binary.name, library.name
    );
    Ok(Some(ExitCode::SUCCESS))
}
