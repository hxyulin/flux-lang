//! Builds an addition against the unchanged consumer archives.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use crate::build::{SourceInput, Timings};
use crate::flib::semantic::{CheckedArtifacts, FreshArtifacts};
use crate::flib_build::addition_relink::{self, Replacement};
use crate::flib_build::{ExternalLibraries, PipelinedLibrary, ProjectedRoot};
use crate::{BuildOptions, CrateType};

use super::{ExecutableCaches, Request, check_graph, compile_request_pipelined};

pub(super) struct LibraryGraph {
    requests: BTreeMap<usize, Request>,
    options: BuildOptions,
    artifacts: Arc<CheckedArtifacts>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build<'a>(
    sources: &[SourceInput],
    root: usize,
    output: &Path,
    directory: &Path,
    requests: &BTreeMap<usize, Request>,
    options: BuildOptions,
    native: &flux_codegen::NativeLink,
    jobs: usize,
    dependency_files: &(impl Fn(usize) -> Result<Vec<&'a Path>, String> + Sync),
) -> Result<Option<ExitCode>, String> {
    use crate::flib_build::freshness_configuration;

    let mut timings = Timings::new(options.timings, "addition build elapsed");
    let workers = jobs.min(requests.len().div_ceil(8)).max(1);
    let Some((graph, edited, proof)) = timings.time("checked addition proof", || {
        check_graph::for_build(requests, workers)
    }) else {
        return Ok(None);
    };
    let added = &proof.added;
    let checked = &proof.producer_sources;
    let validation = FreshArtifacts::for_check_validation(output.parent().unwrap_or(directory));
    if edited == root {
        let binary = &requests[&root];
        let files = dependency_files(root)?;
        let Ok((config, dependencies, _)) = freshness_configuration(
            &sources[root],
            options,
            ExternalLibraries {
                externs: &binary.externs,
                dependency_files: Some(&files),
                cache: Some(&validation),
            },
            CrateType::Bin,
            native,
            false,
            &validation,
        ) else {
            return Ok(None);
        };
        let Some(prefix) = added
            .baseline
            .clone()
            .with_edit(&added.path, added.prefix_digest)
        else {
            return Ok(None);
        };
        if let Some(libraries) = timings.time("validate native library graph", || {
            validate_libraries(
                sources,
                edited,
                requests,
                options,
                workers,
                &graph,
                &validation,
                dependency_files,
            )
        })? && libraries.lacks_name(&added.name, workers)
            && libraries.is_current(workers)
            && graph.current(workers)
            && validation.validation_is_current()
            && crate::backend_workers::with_limit(jobs, || {
                crate::artifact_cache::refresh_checked_addition(
                    output,
                    &prefix,
                    (&added.path, added.digest),
                    &config,
                    &dependencies,
                    sources[root].environment.as_ref(),
                )
            })?
        {
            for request in requests.values() {
                request.replay_warnings();
            }
            eprintln!("Reused {} after adding {}", binary.name, added.name);
            return Ok(Some(ExitCode::SUCCESS));
        }
        return Ok(None);
    }
    if !requests[&edited].library
        || requests[&edited].metadata_only
        || !options.jit
        || crate::flib_build::whole_program(native, options)
    {
        return Ok(None);
    }

    let files = dependency_files(edited)?;
    let request = &requests[&edited];
    let producer = &request.output;
    let producer_deps = ExternalLibraries {
        externs: &request.externs,
        dependency_files: Some(&files),
        cache: Some(&validation),
    };
    let Some(old) = validation.read(producer).ok() else {
        return Ok(None);
    };
    let Some(old_sources) = old.snapshot() else {
        return Ok(None);
    };
    let Ok((configuration, dependencies, _)) = freshness_configuration(
        &sources[edited],
        options,
        producer_deps,
        CrateType::Lib,
        &Default::default(),
        false,
        &validation,
    ) else {
        return Ok(None);
    };
    if !old_sources
        .matches_request(
            &configuration,
            &dependencies,
            sources[edited].environment.as_ref(),
        )
        .unwrap_or(false)
        || !added.baseline.same_sources(
            old_sources,
            added
                .prior_body
                .map(|digest| (added.path.as_path(), digest)),
        )
    {
        if options.timings {
            eprintln!("addition relink declined the built producer revision");
        }
        return Ok(None);
    }

    let Some(library_proof) = timings.time("validate native library graph", || {
        validate_libraries(
            sources,
            edited,
            requests,
            options,
            workers,
            &graph,
            &validation,
            dependency_files,
        )
    })?
    else {
        return Ok(None);
    };
    let binary = &requests[&root];
    let root_files = dependency_files(root)?;
    let Ok((config, dependencies, published)) = freshness_configuration(
        &sources[root],
        options,
        ExternalLibraries {
            externs: &binary.externs,
            dependency_files: Some(&root_files),
            cache: Some(&validation),
        },
        CrateType::Bin,
        native,
        false,
        &validation,
    ) else {
        return Ok(None);
    };
    let Ok(Some(prior)) = crate::artifact_cache::relinkable(
        output,
        &config,
        &dependencies,
        published,
        sources[root].environment.as_ref(),
    ) else {
        if options.timings {
            eprintln!("addition relink did not find executable objects");
        }
        return Ok(None);
    };
    if !prior
        .relink
        .dependencies
        .iter()
        .all(|path| root_files.contains(&path.as_path()))
        || !prior.relink.dependencies.contains(producer)
        || !prior.snapshot.same_sources(&proof.executable_sources, None)
    {
        return Ok(None);
    }
    let finish = |status| {
        for (&index, request) in requests {
            if index != edited {
                request.replay_warnings();
            }
        }
        eprintln!(
            "{status} {} after adding {}::{}",
            binary.name, request.name, added.name
        );
        Some(ExitCode::SUCCESS)
    };
    // A producer already built from the checked prefix contributes exactly
    // the same code. Its old executable is sufficient for this closed graph.
    if let Some(prefix) = &added.prefix
        && checked.same_sources(
            old_sources,
            Some((&added.path, crate::flib::digest(prefix.as_bytes()))),
        )
        && checked.observed_inputs_current()
        && graph.current(workers)
        && validation.validation_is_current()
        && library_proof.is_current(workers)
        && timings.time("native graph name proof", || {
            library_proof.lacks_name(&added.name, workers)
        })
        && crate::artifact_cache::ensure_fresh(
            output,
            &config,
            &dependencies,
            sources[root].environment.as_ref(),
        )?
    {
        return Ok(finish("Reused"));
    }

    let scratch = super::super::fetch::Temporary::with_prefix(directory, "addition-link")?;
    let archive = scratch.0.join("producer.flib");
    let mut projected = None;
    let mut compile_prefix = |jobs| {
        if let Some(prefix) = &added.prefix {
            let projection = ProjectedRoot {
                source: prefix,
                physical: added.digest,
                result: &mut projected,
            };
            if timings.time("compile checked prefix", || {
                compile_replacement(
                    request,
                    &validation,
                    &files,
                    &archive,
                    jobs,
                    Some(projection),
                )
            }) != Ok(true)
            {
                projected = None;
            } else if options.timings && projected.is_some() {
                eprintln!("compiled checked prefix for {}", request.name);
            }
        }
    };
    let lacks_name = || library_proof.lacks_name(&added.name, workers);
    if workers > 1 && added.prefix.is_some() && crate::artifact_cache::native_split_enabled() {
        if !std::thread::scope(|scope| {
            let proof = scope.spawn(|| library_proof.lacks_name(&added.name, 1));
            compile_prefix(jobs - 1);
            proof.join().expect("addition name worker panicked")
        }) {
            return Ok(None);
        }
    } else {
        if !lacks_name() {
            return Ok(None);
        }
        compile_prefix(jobs);
    }
    let actual;
    let (compiled, replacement) = if let Some(projected) = &projected {
        (&projected.sources, Replacement::Projected(projected))
    } else {
        if !timings.time("compile replacement archive", || {
            compile_replacement(request, &validation, &files, &archive, jobs, None)
        })? {
            return Ok(Some(ExitCode::FAILURE));
        }
        actual = validation
            .read(&archive)
            .ok()
            .and_then(|artifact| artifact.snapshot().cloned());
        let Some(compiled) = &actual else {
            return Ok(None);
        };
        (compiled, Replacement::Archive(&archive))
    };
    if !checked.same_sources(compiled, None) {
        if options.timings {
            eprintln!("addition relink declined the compiled revision");
        }
        return Ok(None);
    }

    let executable = scratch.0.join("executable");
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let native_projection = projected.as_ref().and_then(|projected| {
        timings.time("relink projected native function", || {
            addition_relink::native_projection(
                output,
                &executable,
                options,
                native,
                &prior,
                producer,
                projected,
            )
        })
    });
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let projected_native = native_projection.is_some();
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    let projected_native = false;
    if !projected_native
        && !timings.time("validate compiled revision", || {
            compiled.observed_inputs_current()
                && graph.current(workers)
                && validation.validation_is_current()
        })
    {
        return Ok(None);
    }
    if !projected_native
        && !crate::backend_workers::with_limit(jobs, || {
            addition_relink::link(
                &sources[root],
                &executable,
                options,
                native,
                prior.relink,
                producer,
                replacement,
                &validation,
            )
        })
        .unwrap_or_else(|error| {
            if options.timings {
                eprintln!("addition relink declined: {error}");
            }
            false
        })
    {
        return Ok(None);
    }
    if !timings.time("validate before publishing", || {
        Ok::<_, String>(
            graph.current(workers)
                && validation.validation_is_current()
                && library_proof.is_current(workers)
                && compiled.observed_inputs_current()
                && prior.snapshot.is_fresh(
                    &config,
                    &dependencies,
                    sources[root].environment.as_ref(),
                )?,
        )
    })? {
        return Ok(None);
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if native_projection.is_some_and(|published| !published.current_at(output)) {
        return Ok(None);
    }
    if std::fs::rename(&executable, output).is_err() {
        return Ok(None);
    }
    // The dependent archives still describe the old interface. Preserve the
    // published libraries and executable record for ordinary builds.
    Ok(finish("Relinked"))
}

#[allow(clippy::too_many_arguments)]
fn validate_libraries<'a>(
    sources: &[SourceInput],
    edited: usize,
    requests: &BTreeMap<usize, Request>,
    options: BuildOptions,
    workers: usize,
    graph: &check_graph::Graph,
    validation: &FreshArtifacts,
    dependency_files: &(impl Fn(usize) -> Result<Vec<&'a Path>, String> + Sync),
) -> Result<Option<Arc<CheckedArtifacts>>, String> {
    use crate::flib_build::is_fresh_with_capability;
    // An addition to the executable leaves all library artifacts unchanged.
    // Retain the verified library graph for the next addition even when the
    // executable uses a JIT image or an ordinary native link.
    let cache = !requests[&edited].library || crate::artifact_cache::native_split_enabled();
    if cache {
        let cached = graph
            .libraries
            .lock()
            .expect("addition library cache poisoned")
            .as_ref()
            .filter(|previous| previous.requests == *requests && previous.options == options)
            .map(|previous| previous.artifacts.clone());
        if let Some(cached) = cached
            && requests
                .values()
                .filter(|request| request.library && request.macros.is_some())
                .all(|request| request.source().is_ok())
            && cached.is_current(workers)
        {
            if options.timings {
                eprintln!("reused addition library freshness proof");
            }
            return Ok(Some(cached));
        }
    }
    let all_libraries = || requests.iter().filter(|(_, request)| request.library);
    let verify = |index| {
        let request: &Request = &requests[&index];
        let files = dependency_files(index)?;
        Ok::<_, String>(
            is_fresh_with_capability(
                &sources[index],
                &request.output,
                options,
                ExternalLibraries {
                    externs: &request.externs,
                    dependency_files: Some(&files),
                    cache: Some(validation),
                },
                CrateType::Lib,
                request.metadata_only,
                validation,
            )
            .unwrap_or(false),
        )
    };
    let candidates: Vec<_> = all_libraries()
        .filter_map(|(&index, _)| (index != edited).then_some(index))
        .collect();
    let verify_chunk = |chunk: &[usize]| -> Result<bool, String> {
        for &index in chunk {
            if !verify(index)? {
                return Ok(false);
            }
        }
        Ok(true)
    };
    let fresh = if workers > 1 && cache {
        std::thread::scope(|scope| {
            let mut chunks = candidates.chunks(candidates.len().div_ceil(workers).max(1));
            let first = chunks.next().unwrap_or_default();
            let helpers: Vec<_> = chunks
                .map(|chunk| scope.spawn(move || verify_chunk(chunk)))
                .collect();
            let mut fresh = verify_chunk(first)?;
            for helper in helpers {
                fresh &= helper
                    .join()
                    .expect("addition library freshness worker panicked")?;
            }
            Ok::<_, String>(fresh)
        })?
    } else {
        verify_chunk(&candidates)?
    };
    if !fresh {
        if options.timings {
            eprintln!("addition relink declined the built library graph");
        }
        return Ok(None);
    }
    let Some(library_proof) = validation.checked_artifacts(
        all_libraries().map(|(_, request)| request.output.as_path()),
        all_libraries()
            .filter(|&(&index, _)| index != edited)
            .map(|(_, request)| request.output.as_path()),
    ) else {
        return Ok(None);
    };

    let library_proof = Arc::new(library_proof);
    if !library_proof.is_current(workers) {
        return Ok(None);
    }
    if cache {
        *graph
            .libraries
            .lock()
            .expect("addition library cache poisoned") = Some(LibraryGraph {
            requests: requests.clone(),
            options,
            artifacts: library_proof.clone(),
        });
    }
    Ok(Some(library_proof))
}

fn compile_replacement(
    request: &Request,
    artifacts: &FreshArtifacts,
    files: &[&Path],
    output: &Path,
    jobs: usize,
    projected_root: Option<ProjectedRoot<'_>>,
) -> Result<bool, String> {
    compile_request_pipelined(
        request,
        artifacts,
        Some(files),
        &request.externs,
        Some(PipelinedLibrary {
            directory: output
                .parent()
                .expect("replacement archive has a staging directory"),
            output,
            publish: None,
            sync_cache: false,
            transient: true,
            projected_root,
        }),
        jobs,
        ExecutableCaches::default(),
    )
}
