//! The instances that an unoptimized executable shares with any program
//! that has the same dependencies, compiled into an object of their own.
//!
//! The object holds what the dependencies' objects require and what the
//! executable uses without naming its own crate. An edit of the executable
//! links it again and compiles only what depends on the executable's crate.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use super::{
    DependencyState, ExecutableLink, LinkedExecutable, compile_executable_object, dependencies,
    library_units, link_executable, native_function_symbols, prepare_semantics,
    probe_specialization_imports, semantic, specialization_crates, specialization_object,
    undefined_symbols, with_executable_inputs,
};

/// An executable that compiles this many shared instances again and again is
/// due for an object that has them.
const MAX_REPEATED_INSTANCES: usize = 256;

/// Identifies the code of every instance that the kept object can hold. A
/// published hash covers the generic bodies and the closures of its crate, so
/// a private edit of an unoptimized library leaves the object usable.
pub(super) fn checksums(dependencies: &semantic::DependencyInputs) -> Option<Vec<u8>> {
    let checksums = dependencies.identities();
    if checksums.is_empty() {
        // Without dependencies the instances come from the built-ins.
        return crate::builtins::payload_checksum().map(|builtins| builtins.to_vec());
    }
    Some(checksums)
}

/// What linking the executable again needs beside the dependencies.
pub(super) struct Kept {
    pub objects: Vec<Vec<u8>>,
    /// Where the backend cached them, if it did.
    pub files: Option<Vec<crate::backend_units::ObjectFile>>,
    /// The digest of the object of shared instances.
    pub shared: Option<[u8; 32]>,
}

/// Whether the kept object lacks so much that the next build replaces it.
pub(super) fn outgrown(module: &flux_codegen::LoweredCrate) -> bool {
    module.repeated_instances() > MAX_REPEATED_INSTANCES
}

/// The dependency graph that the instances are lowered from, loading on a
/// thread of its own.
pub(super) struct Graph(std::thread::JoinHandle<Result<DependencyState, String>>);

impl Graph {
    /// Starts the load if the crate graph has an idle slot.
    pub(super) fn start(
        dependencies: &Arc<semantic::DependencyInputs>,
        strategy: flux_syntax::PanicStrategy,
        defer_closures: bool,
    ) -> Option<Self> {
        let slot = crate::backend_workers::borrow(Duration::ZERO)?;
        let dependencies = dependencies.clone();
        let load = move || {
            let _slot = slot;
            let _strategy = crate::builtins::strategy_scope(strategy)?;
            crate::backend_workers::with_idle_slots(Duration::ZERO, || {
                load(&dependencies, defer_closures)
            })
        };
        (std::thread::Builder::new())
            .stack_size(8 * 1024 * 1024)
            .spawn(load)
            .ok()
            .map(Self)
    }

    fn finish(self) -> Option<DependencyState> {
        self.0.join().ok()?.ok()
    }
}

fn load(
    dependencies: &semantic::DependencyInputs,
    defer_closures: bool,
) -> Result<DependencyState, String> {
    let state = DependencyState::new()?;
    if defer_closures {
        state.load_deferred_inputs(dependencies, false, true, None)
    } else {
        let defer = dependencies::defers_dependency_mir();
        state.load_inputs(dependencies, false, defer, false, None)
    }
}

pub(super) struct Inputs<'a> {
    pub cache: specialization_object::Cache,
    pub dependencies: &'a semantic::DependencyInputs,
    /// The graph of `dependencies`, if it was started early.
    pub graph: Option<Graph>,
    /// The items before the executable's own: the instances name them.
    pub dependency_counts: flux_hir::ItemCounts,
    /// Compiles only what the linked executable reaches.
    pub live_only: bool,
    pub defer_closures: bool,
    pub compilation: flux_codegen::Compilation<'a>,
    pub codegen: (
        &'a flux_hir::Hir,
        &'a flux_ty::TypedFile,
        &'a flux_mir::FileMir,
    ),
}

/// Builds the executable and the object of its shared instances.
pub(super) fn build(
    inputs: Inputs<'_>,
    link: ExecutableLink<'_, impl AsRef<[u8]>>,
    timings: &mut crate::build::Timings,
) -> Result<(LinkedExecutable, Kept), String> {
    let native = native_function_symbols(link.dependencies)?;
    let optimization = link.options.object_options().optimization;
    let (hir, typed, mir) = inputs.codegen;
    let none = HashSet::new();
    let mut module = timings
        .time_lowering(|parts| {
            flux_codegen::lower_native_object(
                hir,
                typed,
                mir,
                flux_codegen::Compilation {
                    required_instances: &[],
                    ..inputs.compilation
                },
                flux_codegen::NativeDefinitions {
                    dependencies: &native,
                    specializations: Some(&none),
                    specialization_roots: None,
                    shared: flux_codegen::SharedDefinitions::Defer,
                },
                optimization,
                Some(parts),
            )
        })
        .map_err(|_| "cannot lower executable")?;
    let shared = std::mem::take(&mut module.required_instances);
    let (objects, files, _) =
        compile_executable_object(&mut module, link.target, link.output, link.options, timings)?;
    drop(module);
    let link = ExecutableLink {
        objects: &objects,
        ..link
    };
    let live = (inputs.live_only)
        .then(|| {
            let mut live = timings.time("specialization probe link", || {
                with_executable_inputs(&link, |inputs| {
                    probe_specialization_imports(inputs, link.native)
                })
            })?;
            // The probe leaves out what only the deferred instances reach, and
            // they can call back into the executable's own objects.
            let own = undefined_symbols(objects.iter().map(AsRef::as_ref))?;
            live.extend(
                own.iter()
                    .filter_map(|name| name.strip_prefix('_'))
                    .map(str::to_owned),
            );
            Ok::<_, String>(live)
        })
        .transpose()?;

    // The instances are lowered without the executable's crate, so that
    // nothing of it can reach an object that outlives an edit.
    let (state, types, mut imported) = timings.time("shared instance dependency IR", || {
        let mut state = match inputs.graph.and_then(Graph::finish) {
            Some(state) => state,
            None => load(inputs.dependencies, inputs.defer_closures)?,
        };
        if state.items.counts() != inputs.dependency_counts {
            return Err("the dependency graph changed during the build".to_owned());
        }
        state.required_instances.extend(shared);
        let (types, imported) = prepare_semantics(&mut state)?;
        Ok((state, types, imported))
    })?;
    if imported.required_instances().is_empty() {
        let result = link_executable(link, timings)?;
        let kept = Kept {
            objects,
            files,
            shared: None,
        };
        return Ok((result, kept));
    }
    let (hashes, crates) = specialization_crates(&state);
    let lowered = specialization_object::lower_dependencies(
        (state.items, &types, &mut imported),
        &native,
        live.as_ref(),
        flux_codegen::Compilation {
            kind: flux_codegen::OutputKind::DependencySpecializations,
            crate_hashes: &hashes,
            imported: &crates,
            required_functions: &[],
            required_instances: &[],
            ..inputs.compilation
        },
        optimization,
        timings,
    )
    .ok_or("cannot lower shared instances")?;
    drop((imported, types));
    let mut object = (inputs.cache)
        .compile_lowered(
            lowered,
            link.output,
            (
                link.target,
                link.options.object_options(),
                library_units(link.options)?,
            ),
            timings,
        )
        .ok_or("cannot compile shared instances")?;
    let output = link.output;
    let result = link_executable(
        ExecutableLink {
            specialization: Some(&object),
            ..link
        },
        timings,
    )?;
    object.publish(output, timings);
    let kept = Kept {
        objects,
        files,
        shared: Some(object.revisions().1),
    };
    Ok((result, kept))
}
