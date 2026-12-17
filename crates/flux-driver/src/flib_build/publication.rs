//! Link the executable or publish the library after native compilation.
use super::*;

pub(super) struct Publication<'a> {
    pub input: &'a SourceInput,
    pub output: &'a Path,
    pub hir: &'a flux_hir::Hir,
    pub own: flux_hir::CrateId,
    pub own_indices: &'a flux_hir::flib::CrateIndices,
    pub dependencies: &'a [semantic::Dependency],
    pub configuration: &'a [u8],
    pub hash: [u8; 32],
    pub macro_freshness: MacroFreshness,
}

pub(super) struct ExecutableOutput<'a> {
    pub target: flux_codegen::Target,
    pub options: BuildOptions,
    pub effective_native: &'a flux_codegen::NativeLink,
    pub native_ahead: Option<&'a crate::native_link::Ahead>,
    pub dependency_objects: &'a [(PathBuf, semantic::ObjectBytes)],
    pub object: Option<&'a [Vec<u8>]>,
    pub linked: Option<LinkedExecutable>,
    pub imported_symbols: Option<[u8; 32]>,
    pub own_files: Option<Option<Vec<crate::backend_units::ObjectFile>>>,
    /// The link's inputs when it read an object of shared instances.
    pub kept: Option<shared_instances::Kept>,
    pub demand_objects: Option<crate::artifact_cache::DemandObjects>,
}

pub(super) struct LibraryOutput<'a> {
    pub destination: &'a Path,
    pub publish: Option<(&'a PublishMetadata<'a>, bool)>,
    pub object: Option<Vec<Vec<u8>>>,
    pub pipeline_sections: Option<semantic::CheckedSections>,
    pub stream_archive: bool,
    pub save_build: bool,
    pub check_cache: bool,
    pub checked_dependencies: &'a [u8],
    pub freshness: Option<&'a Snapshot>,
    pub typed: &'a flux_ty::TypedFile,
    pub mir: &'a flux_mir::FileMir,
    pub published: [u8; 32],
    pub object_requirements: Vec<flux_ty::Instance>,
    pub function_summary: &'a std::sync::OnceLock<Option<flux_mir::imported::FunctionSummary>>,
    pub native_namespace: Option<[u8; 32]>,
}

#[derive(Default)]
pub(super) struct RetainedSections {
    pub declarations: semantic::EncodedDeclarations,
    pub requirements: Option<semantic::EncodedRequirements>,
    pub mir_groups: Option<semantic::EncodedMirGroups>,
}

impl Publication<'_> {
    pub(super) fn finish_executable(
        self,
        code: ExecutableOutput<'_>,
        timings: &mut crate::build::Timings,
    ) -> Result<(), String> {
        let Self {
            input,
            output,
            hir,
            own,
            own_indices,
            dependencies,
            configuration,
            hash,
            macro_freshness,
        } = self;
        let ExecutableOutput {
            target,
            options,
            effective_native,
            native_ahead,
            dependency_objects,
            object,
            linked,
            imported_symbols,
            own_files,
            kept,
            demand_objects,
        } = code;
        let LinkedExecutable {
            warnings,
            native: native_inputs,
            output_digest,
        } = match linked {
            Some(result) => result,
            None => link_executable(
                ExecutableLink {
                    output,
                    target,
                    name: &input.name,
                    options,
                    native: effective_native,
                    dependencies: dependency_objects,
                    objects: object.expect("executable compilation emits an object"),
                    specialization: None,
                    image_revisions: None,
                    native_ahead,
                },
                timings,
            )?,
        };
        for warning in warnings {
            eprintln!("warning: {warning}");
        }
        // As `freshness_configuration` lists them for an executable.
        let dependency_hashes = executable_dependency_hashes(dependencies);
        let freshness = timings.time("executable source snapshot", || {
            Snapshot::capture_with_indices(
                &hir.items,
                own,
                own_indices,
                configuration,
                &dependency_hashes,
                macro_freshness,
            )
        })?;
        let (own_files, object, shared) = match &kept {
            Some(kept) => (
                Some(kept.files.clone()),
                Some(kept.objects.as_slice()),
                kept.shared,
            ),
            None => (own_files, object, None),
        };
        let relink = || {
            let files = own_files.filter(|_| !options.optimized())?;
            let symbols = match imported_symbols {
                Some(symbols) => symbols,
                None => dependency_symbols(dependency_objects, None).ok()?,
            };
            relink_inputs(
                output,
                files,
                object,
                dependency_objects,
                &hir.items.native_libraries,
                symbols,
                shared,
            )
        };
        let (relink, output_digest) = timings.time("executable relink inputs", || {
            if kept.is_none() || crate::backend_workers::limit().get() == 1 {
                return (relink(), output_digest);
            }
            // Read the dependencies' symbols while this thread reads the
            // executable for its record.
            std::thread::scope(|scope| {
                let helper = std::thread::Builder::new().spawn_scoped(scope, relink);
                let digest =
                    output_digest.or_else(|| crate::artifact_cache::hash_file(output).ok());
                let relink = helper
                    .ok()
                    .and_then(|helper| helper.join().expect("relink input reader panicked"));
                (relink, digest)
            })
        });
        timings.time("executable freshness record", || {
            crate::artifact_cache::record(
                output,
                output_digest,
                freshness.as_ref(),
                hash,
                native_inputs,
                relink,
                demand_objects,
            )
        })?;
        Ok(())
    }

    pub(super) fn finish_library(
        self,
        code: LibraryOutput<'_>,
        timings: &mut crate::build::Timings,
    ) -> Result<RetainedSections, String> {
        let Self {
            hir,
            own,
            own_indices,
            dependencies,
            hash,
            ..
        } = self;
        let LibraryOutput {
            destination,
            publish,
            object,
            pipeline_sections,
            stream_archive,
            save_build,
            check_cache,
            checked_dependencies,
            freshness,
            typed,
            mir,
            published,
            object_requirements,
            function_summary,
            native_namespace,
        } = code;
        let mut retained = RetainedSections::default();
        timings.time("final library archive", || {
            let pack = |objects: Option<Vec<Vec<u8>>>| {
                objects
                    .map(crate::flib::pack_objects)
                    .transpose()
                    .map_err(|e| e.to_string())
            };
            if let Some(mut sections) = pipeline_sections {
                let archive = if stream_archive {
                    let early = publish
                        .filter(|_| {
                            std::env::var_os("FLUX_EXPERIMENT_EARLY_ARCHIVE_METADATA").is_some()
                        })
                        .map(|(publish, sync_cache)| {
                            let announce =
                                move || publish(PipelineMetadata::StagedArchive(destination));
                            (announce, sync_cache)
                        });
                    sections.write_streamed_archive(
                        destination,
                        object.as_deref(),
                        freshness,
                        checked_dependencies,
                        early.as_ref().map(|(notify, sync_cache)| {
                            crate::flib::semantic::ArchivePublication {
                                announce: notify,
                                sync_cache: *sync_cache,
                            }
                        }),
                    )?;
                    None
                } else {
                    Some(sections.archive(pack(object)?, freshness, checked_dependencies)?)
                };
                retained.mir_groups = sections.take_mir_groups();
                if save_build
                    && std::env::var_os("FLUX_EXPERIMENT_REUSE_ENCODED_DECLARATIONS").is_some()
                {
                    retained.declarations = sections.take_declarations();
                }
                if save_build && std::env::var_os("FLUX_EXPERIMENT_OBJECT_REQUIREMENTS").is_some() {
                    retained.requirements = sections.retain_requirements(object_requirements);
                } else {
                    drop(sections);
                }
                match archive {
                    Some(archive) if check_cache && crate::flib::use_check_cache_sync() => {
                        let bytes = archive.encode().map_err(|e| e.to_string())?;
                        crate::flib::write_check_cache(destination, &bytes)
                    }
                    Some(archive) => archive.write_atomic(destination),
                    None => Ok(()),
                }
            } else {
                let checked = CheckedCrate {
                    items: &hir.items,
                    sigs: &typed.sigs,
                    mir,
                    krate: own,
                    hash: published,
                    content: hash,
                    dependencies,
                    immutable: is_immutable(self.input, dependencies),
                    object: pack(object)?,
                    required_instances: &object_requirements,
                    freshness,
                };
                let bytes = write_checked_with_indices(
                    checked,
                    own_indices,
                    checked_dependencies,
                    function_summary,
                    native_namespace,
                )?;
                if check_cache {
                    crate::flib::write_check_cache(destination, &bytes)
                } else {
                    crate::flib::write_atomic(destination, &bytes)
                }
            }
            .map_err(|e| format!("cannot write {}: {e}", destination.display()))
        })?;
        Ok(retained)
    }
}
