//! Select a lowering strategy once the linker has ruled out complete reuse.
use super::*;

pub(super) struct NativeCodegenContext<'a> {
    pub mode: &'a CompileMode,
    pub output: &'a Path,
    pub hir: &'a flux_hir::Hir,
    pub typed: &'a flux_ty::TypedFile,
    pub mir: &'a flux_mir::FileMir,
    pub own: flux_hir::CrateId,
    pub own_indices: &'a flux_hir::flib::CrateIndices,
    pub objects: &'a [(PathBuf, semantic::ObjectBytes)],
    pub dependencies: &'a [semantic::Dependency],
    pub configuration: &'a [u8],
    pub identities: &'a [(flux_hir::CrateId, [u8; 32])],
    pub partitioned_program: bool,
    pub stored_summaries: Option<&'a crate::backend_units::StoredSummaries>,
}

pub(super) struct NativeCodegenOutput {
    pub lowered: Result<flux_codegen::LoweredCrate, Vec<flux_hir::Diagnostic>>,
    pub symbols: Option<[u8; 32]>,
}

/// Keep backend diagnostics separate from driver errors so the caller
/// can retry unavailable archived MIR with a fresh source compilation.
pub(super) fn lower_native(
    context: NativeCodegenContext<'_>,
    compilation: Option<flux_codegen::Compilation<'_>>,
    library_reachability: Option<&flux_codegen::LibraryReachability<'_>>,
    library_edit: Option<flux_codegen::LibraryEdit>,
    timings: &mut crate::build::Timings,
) -> Result<NativeCodegenOutput, String> {
    let NativeCodegenContext {
        mode,
        output,
        hir,
        typed,
        mir,
        own,
        own_indices,
        objects,
        dependencies,
        configuration,
        identities,
        partitioned_program,
        stored_summaries,
    } = context;
    let CompileMode {
        link_dependency_objects,
        units,
        options,
        ..
    } = *mode;
    let mut imported_symbols = None;
    let lowered = if units.get() == 1
        && link_dependency_objects
        && !objects.is_empty()
        && native_cutoff_enabled()
    {
        let mut defined = std::collections::HashSet::new();
        let symbols = timings.time("native dependency symbols", || {
            dependency_symbols(objects, Some(&mut defined))
        })?;
        imported_symbols = Some(symbols);
        let compilation = compilation.expect("separate executable has native requirements");
        let lower = |parts: Option<&mut flux_codegen::LoweringTimings>| {
            flux_codegen::lower_native_object(
                hir,
                typed,
                mir,
                compilation,
                flux_codegen::NativeDefinitions {
                    dependencies: &defined,
                    specializations: None,
                    specialization_roots: None,
                    shared: flux_codegen::SharedDefinitions::Compile,
                    edited: None,
                    visit_native: false,
                },
                options.object_options().optimization,
                parts,
            )
        };
        if options.timings {
            timings.time_lowering(|parts| lower(Some(parts)))
        } else {
            lower(None)
        }
    } else if let Some(compilation) = compilation
        && units.get() > 1
    {
        if options.timings {
            timings.time_lowering(|parts| {
                flux_codegen::lower_partitioned_crate(hir, typed, mir, compilation, Some(parts))
            })
        } else {
            flux_codegen::lower_partitioned_crate(hir, typed, mir, compilation, None)
        }
    } else {
        let optimization = options.object_options().optimization;
        // An unoptimized whole program keeps a summary of each lowered
        // instance, and lowers again only what an edit reaches.
        let summaries = crate::backend_units::SummaryMode::requested()?;
        let reuse = if partitioned_program
            && !options.optimized()
            && summaries != crate::backend_units::SummaryMode::Off
        {
            let checked = CheckedCrate {
                items: &hir.items,
                sigs: &typed.sigs,
                mir,
                krate: own,
                hash: flux_codegen::COVERED,
                content: flux_codegen::COVERED,
                dependencies,
                immutable: false,
                object: None,
                required_instances: &[],
                freshness: None,
            };
            Some(program_inputs(
                &checked,
                own_indices,
                output,
                configuration,
                identities,
            )?)
        } else {
            None
        };
        let stored = || stored_summaries?.take();
        let min_instances = crate::backend_units::summarized_instances(units)?;
        let body = (reuse.as_ref()).map(|inputs| |instance| inputs.bodies.of(instance));
        let reuse =
            (reuse.as_ref().zip(body.as_ref())).map(|(inputs, body)| flux_codegen::ProgramReuse {
                program: inputs.program,
                environment: inputs.environment,
                rows: &inputs.rows,
                first_rows: crate::crate_rows::first_rows(&hir.items),
                body,
                stored: &stored,
                min_instances,
                fresh: false,
                verify: summaries == crate::backend_units::SummaryMode::Verify,
            });
        let shared = if partitioned_program && options.release() {
            shared_lowering(&hir.items, options, own, dependencies, identities)?
        } else {
            None
        };
        let lower = |parts: Option<&mut flux_codegen::LoweringTimings>| {
            if let Some(shared) = shared {
                flux_codegen::lower_shared_program(
                    hir,
                    typed,
                    mir,
                    identities,
                    optimization,
                    parts,
                    shared,
                )
            } else if partitioned_program {
                flux_codegen::lower_program(
                    hir,
                    typed,
                    mir,
                    identities,
                    optimization,
                    parts,
                    reuse.as_ref(),
                )
            } else if let Some(inputs) = library_reachability {
                flux_codegen::lower_with_library_roots(
                    hir,
                    typed,
                    mir,
                    compilation.expect("a separate library has a compilation"),
                    inputs,
                    library_edit,
                    parts,
                )
            } else {
                flux_codegen::lower_with_optimization(
                    hir,
                    typed,
                    mir,
                    compilation,
                    optimization,
                    parts,
                )
            }
        };
        if options.timings {
            timings.time_lowering(|parts| lower(Some(parts)))
        } else {
            timings.time("mono + keel lowering", || lower(None))
        }
    };
    Ok(NativeCodegenOutput {
        lowered,
        symbols: imported_symbols,
    })
}

/// How the executables of one build share the instances of their libraries.
/// `0` turns that off, and `verify` lowers them in each executable and
/// compares them.
const SHARED_VARIABLE: &str = "FLUX_SHARED_LOWERING";

/// What an executable has in common with the others that can share lowered
/// instances with it. `None` if it shares nothing.
fn shared_lowering(
    items: &flux_hir::ItemTree,
    options: BuildOptions,
    own: flux_hir::CrateId,
    dependencies: &[semantic::Dependency],
    identities: &[(flux_hir::CrateId, [u8; 32])],
) -> Result<Option<flux_codegen::SharedLowering>, String> {
    let verify = match std::env::var(SHARED_VARIABLE).as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("1") => false,
        Ok("0") => return Ok(None),
        Ok("verify") => true,
        _ => return Err(format!("{SHARED_VARIABLE} must be `0`, `1` or `verify`")),
    };
    // Every other crate needs an identity here.
    if dependencies.len() + 1 != items.crates.len() {
        return Ok(None);
    }
    let mut e = Encoder::new();
    let encode = |result: Result<(), flux_hir::flib::Error>| result.map_err(|e| e.to_string());
    encode("flux-shared-lowering-v1".encode(&mut e))?;
    let builtins = crate::builtins::payload_checksum();
    encode(builtins.as_ref().map(|hash| hash.as_slice()).encode(&mut e))?;
    encode(format!("{options:?}").encode(&mut e))?;
    encode(own.0.encode(&mut e))?;
    for dependency in dependencies {
        encode(dependency.krate.0.encode(&mut e))?;
        encode(dependency.content.as_slice().encode(&mut e))?;
    }
    for (krate, identity) in identities.iter().filter(|(krate, _)| *krate != own) {
        encode(krate.0.encode(&mut e))?;
        encode(identity.as_slice().encode(&mut e))?;
    }
    Ok(Some(flux_codegen::SharedLowering {
        environment: crate::flib::digest(&e.into_bytes()),
        verify,
    }))
}
