//! The instances that an unoptimized executable shares with any program
//! that has the same dependencies, compiled into an object of their own.
//!
//! The object holds what the dependencies' objects require and what the
//! executable uses without naming its own crate. An edit of the executable
//! links it again and compiles only what depends on the executable's crate.
//!
//! In a workspace it has two parts. One names only packages from a registry
//! or a Git repository and the compiler's own libraries. An edit of a library
//! in the workspace makes the other part again and keeps this one.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::{
    BuildOptions, DependencyState, ExecutableLink, LinkedExecutable, compile_executable_object,
    dependencies, library_units, link_executable, native_function_symbols, prepare_semantics,
    probe_specialization_imports, semantic, specialization_crates, specialization_object,
    undefined_symbols, with_executable_inputs,
};
use crate::backend_workers as workers;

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

/// Identifies the code of every instance that names only immutable packages.
/// An executable without a package that an edit can change has no such part.
pub(super) fn registry_key(
    dependencies: &semantic::DependencyInputs,
    options: BuildOptions,
) -> Option<[u8; 32]> {
    let mut checksums = dependencies.immutable_contents()?;
    if checksums.is_empty() {
        checksums = crate::builtins::payload_checksum()?.to_vec();
    }
    specialization_object::Registry::key(&checksums, options)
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

/// A dependency graph that instances can be lowered from.
type LoadedGraph = (
    DependencyState,
    flux_ty::flib::LoadedTypes,
    flux_mir::imported::ImportedMir,
);

/// The dependency graph that the instances are lowered from.
pub(super) enum Graph {
    /// It loads on a thread of its own.
    Loading(std::thread::JoinHandle<Result<LoadedGraph, String>>),
    /// It loads when it is needed, from the part that a library already
    /// loaded.
    Waiting(Option<Box<semantic::ImportPrefix>>),
}

impl Graph {
    /// Starts the load if this job or the crate graph has a slot for it. It
    /// goes on from `prefix`, the part that a library already loaded.
    pub(super) fn start(
        dependencies: &Arc<semantic::DependencyInputs>,
        prefix: Option<semantic::ImportPrefix>,
        strategy: flux_syntax::PanicStrategy,
        defer_closures: bool,
    ) -> Self {
        // The last crate of a graph has all slots, so none is idle.
        let own = workers::limit().get();
        let slot = (own == 1).then(|| workers::borrow(Duration::ZERO));
        if let Some(None) = slot {
            return Self::Waiting(prefix.map(Box::new));
        }
        let dependencies = dependencies.clone();
        let load = move || {
            let _slot = slot;
            let _strategy = crate::builtins::strategy_scope(strategy)?;
            workers::with_limit((own / 2).max(1), || {
                workers::with_idle_slots(Duration::ZERO, || {
                    load(&dependencies, prefix, defer_closures)
                })
            })
        };
        (std::thread::Builder::new())
            .stack_size(8 * 1024 * 1024)
            .spawn(load)
            .map_or(Self::Waiting(None), Self::Loading)
    }

    fn finish(
        self,
        dependencies: &semantic::DependencyInputs,
        defer_closures: bool,
    ) -> Result<LoadedGraph, String> {
        let prefix = match self {
            Self::Loading(thread) => match thread.join() {
                Ok(Ok(graph)) => return Ok(graph),
                _ => None,
            },
            Self::Waiting(prefix) => prefix.map(|prefix| *prefix),
        };
        load(dependencies, prefix, defer_closures)
    }
}

fn load(
    dependencies: &semantic::DependencyInputs,
    prefix: Option<semantic::ImportPrefix>,
    defer_closures: bool,
) -> Result<LoadedGraph, String> {
    let defer = dependencies::defers_dependency_mir();
    let mut state = if let Some(prefix) = prefix {
        prefix.load_suffix(dependencies, defer, defer_closures)
    } else {
        let state = DependencyState::new()?;
        if defer_closures {
            state.load_deferred_inputs(dependencies, false, true, None)
        } else {
            state.load_inputs(dependencies, false, defer, false, None)
        }
    }?;
    let (types, imported) = prepare_semantics(&mut state)?;
    Ok((state, types, imported))
}

pub(super) struct Inputs<'a> {
    pub cache: specialization_object::Cache,
    pub dependencies: &'a semantic::DependencyInputs,
    pub graph: Graph,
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
                    edited: None,
                    visit_native: false,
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
        let (state, types, imported) =
            (inputs.graph).finish(inputs.dependencies, inputs.defer_closures)?;
        if state.items.counts() != inputs.dependency_counts {
            return Err("the dependency graph changed during the build".to_owned());
        }
        let mut required = imported.required_instances().to_vec();
        required.extend(shared);
        let imported = (imported.with_required_instances(required)).map_err(|e| e.to_string())?;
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
    let parts = Parts {
        native: &native,
        live: live.as_ref(),
        compilation: inputs.compilation,
        optimization,
    };
    let registry = registry_key(inputs.dependencies, link.options).map(|key| {
        let kept = timings.time("registry instance read", || {
            specialization_object::Registry::read(link.output, key)
        });
        (key, kept)
    });
    let lowered = parts.lower(state, &types, &mut imported, registry, timings)?;
    let free = move || drop((imported, types));
    if workers::limit().get() > 1 {
        // Freeing the graph takes about as long as compiling the instances.
        std::thread::spawn(free);
    } else {
        free();
    }
    let mut object = lowered.compile(
        &inputs.cache,
        link.output,
        (
            link.target,
            link.options.object_options(),
            library_units(link.options)?,
        ),
        timings,
    )?;
    let output = link.output;
    let result = link_executable(
        ExecutableLink {
            specialization: Some(&object),
            ..link
        },
        timings,
    )
    // The next build starts without the parts that did not fit.
    .inspect_err(|_| object.discard(output))?;
    object.publish(output, timings);
    let kept = Kept {
        objects,
        files,
        shared: Some(object.revisions().1),
    };
    Ok((result, kept))
}

/// The instances that an executable and its dependencies share, lowered in
/// the two parts of the kept object.
pub(super) struct Lowered {
    module: flux_codegen::LoweredCrate,
    registry: Option<RegistryPart>,
}

enum RegistryPart {
    Kept(specialization_object::Registry),
    /// The key, the instances, and what both lowerings followed.
    New([u8; 32], Box<flux_codegen::LoweredCrate>, Vec<String>),
}

impl Lowered {
    pub(super) fn compile(
        self,
        cache: &specialization_object::Cache,
        output: &Path,
        policy: (
            flux_codegen::Target,
            flux_codegen::ObjectOptions,
            std::num::NonZeroUsize,
        ),
        timings: &mut crate::build::Timings,
    ) -> Result<specialization_object::Specializations, String> {
        let registry = match self.registry {
            None => None,
            Some(RegistryPart::Kept(registry)) => Some(registry),
            Some(RegistryPart::New(key, module, followed)) => Some(
                specialization_object::Registry::compile(
                    key,
                    (*module, &followed),
                    output,
                    policy,
                    timings,
                )
                .ok_or("cannot compile the shared instances of registry packages")?,
            ),
        };
        cache
            .compile_lowered(self.module, registry.as_ref(), output, policy, timings)
            .ok_or_else(|| "cannot compile shared instances".to_owned())
    }
}

/// How the instances of a kept object are lowered.
pub(super) struct Parts<'a> {
    /// What the dependencies' own objects define.
    pub native: &'a HashSet<String>,
    /// The functions that the linked executable reaches, if only those are
    /// compiled.
    pub live: Option<&'a HashSet<String>>,
    /// The options of the executable. The graph replaces its crates.
    pub compilation: flux_codegen::Compilation<'a>,
    pub optimization: flux_codegen::ObjectOptimization,
}

impl Parts<'_> {
    /// Lowers what the objects of the dependencies in `state` require. With
    /// `registry`, the instances that name no package of the workspace get a
    /// part of their own under that key, unless it is the kept one.
    pub(super) fn lower(
        &self,
        state: DependencyState,
        types: &flux_ty::flib::LoadedTypes,
        imported: &mut flux_mir::imported::ImportedMir,
        registry: Option<([u8; 32], Option<specialization_object::Registry>)>,
        timings: &mut crate::build::Timings,
    ) -> Result<Lowered, String> {
        let (hashes, crates) = specialization_crates(&state);
        let workspace: Vec<_> = (state.dependencies.iter())
            .filter(|dependency| !dependency.immutable)
            .map(|dependency| dependency.krate)
            .collect();
        let compilation = flux_codegen::Compilation {
            kind: flux_codegen::OutputKind::DependencySpecializations,
            crate_hashes: &hashes,
            imported: &crates,
            required_functions: &[],
            required_instances: &[],
            ..self.compilation
        };
        let definitions = flux_codegen::NativeDefinitions {
            dependencies: self.native,
            specializations: None,
            specialization_roots: self.live,
            shared: flux_codegen::SharedDefinitions::Compile,
            edited: None,
            visit_native: false,
        };
        let mut graph = specialization_object::Graph::new((state.items, types, imported), &hashes)
            .ok_or("cannot identify the crates of shared instances")?;
        self.lower_parts(
            &mut graph,
            (definitions, compilation),
            &workspace,
            registry,
            timings,
        )
        .ok_or_else(|| "cannot lower shared instances".to_owned())
    }
    fn lower_parts(
        &self,
        graph: &mut specialization_object::Graph<'_>,
        (definitions, compilation): (
            flux_codegen::NativeDefinitions<'_>,
            flux_codegen::Compilation<'_>,
        ),
        workspace: &[flux_hir::CrateId],
        registry: Option<([u8; 32], Option<specialization_object::Registry>)>,
        timings: &mut crate::build::Timings,
    ) -> Option<Lowered> {
        let mut lower = |instances: Option<&[_]>,
                         definitions: flux_codegen::NativeDefinitions<'_>| {
            graph.lower(
                instances,
                definitions,
                compilation,
                self.optimization,
                timings,
            )
        };
        let Some((key, kept)) = registry else {
            let module = lower(None, definitions)?;
            return Some(Lowered {
                module,
                registry: None,
            });
        };
        if let Some(kept) = kept {
            let missing = self.live.map(|live| {
                (live.iter())
                    .filter(|name| !kept.settled().contains(*name))
                    .cloned()
                    .collect()
            });
            let module = lower(
                None,
                flux_codegen::NativeDefinitions {
                    specializations: Some(kept.settled()),
                    specialization_roots: missing.as_ref(),
                    shared: flux_codegen::SharedDefinitions::Kept,
                    edited: Some(workspace),
                    ..definitions
                },
            )?;
            if !outgrown(&module) {
                return Some(Lowered {
                    module,
                    registry: Some(RegistryPart::Kept(kept)),
                });
            }
        }
        let mut module = lower(
            None,
            flux_codegen::NativeDefinitions {
                specializations: Some(&HashSet::new()),
                shared: flux_codegen::SharedDefinitions::Defer,
                edited: Some(workspace),
                ..definitions
            },
        )?;
        let shared = std::mem::take(&mut module.required_instances);
        if shared.is_empty() {
            return Some(Lowered {
                module,
                registry: None,
            });
        }
        let mut registry = lower(
            Some(&shared),
            flux_codegen::NativeDefinitions {
                specialization_roots: None,
                edited: Some(workspace),
                visit_native: self.live.is_some(),
                ..definitions
            },
        )?;
        let mut followed = std::mem::take(&mut module.followed);
        followed.append(&mut registry.followed);
        followed.sort_unstable();
        followed.dedup();
        Some(Lowered {
            module,
            registry: Some(RegistryPart::New(key, Box::new(registry), followed)),
        })
    }
}
