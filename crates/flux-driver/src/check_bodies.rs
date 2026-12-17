//! Inference and checked MIR for the last source crate compiled by the daemon.

#[path = "check_bodies/relocate.rs"]
mod relocate;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use flux_hir::flib::{CrateIndices, Encode, Encoder, IdMap, Positions};
use flux_hir::{
    Bodies, Body, CollectedSource, Const, CrateId, Diagnostic, Expr, FileId, Function,
    FunctionBodies, FunctionId, Hir, ItemTree, SourceDb, SourceFile,
};
use flux_mir::{FileMir, PanicStrategy, imported::ImportedMir};
use flux_syntax::ast::{AstNode, Fn as AstFn};
use flux_syntax::{NodeId, TextRange};
use flux_ty::{ClosureOwner, FunctionInference, InferenceResult, Signatures, Ty, TypedFile};

use crate::semantic;
use flux_metadata::flib::digest;

static LAST: Mutex<Option<Arc<Snapshot>>> = Mutex::new(None);

pub(super) fn retains(source: &Path) -> bool {
    LAST.lock()
        .expect("function check cache poisoned")
        .as_ref()
        .is_some_and(|snapshot| snapshot.source == source)
}

/// A changed source is enough to rebuild. Unchanged sources still need the
/// archive's normal freshness proof.
pub(super) fn built_source_changed(source: &Path, output: &Path) -> bool {
    let file = LAST
        .lock()
        .expect("function check cache poisoned")
        .as_ref()
        .filter(|snapshot| snapshot.source == source)
        .and_then(|snapshot| {
            let build = snapshot.build.lock().expect("checked build cache poisoned");
            let build = build.as_ref().filter(|build| build.output == output)?;
            build
                .sources
                .iter()
                .find(|(id, file)| {
                    build
                        .edited_source
                        .map_or(file.path == source, |edited| *id == edited)
                })
                .map(|(_, file)| file.clone())
        });
    file.is_some_and(|file| {
        std::fs::read_to_string(&file.path)
            .is_ok_and(|text| text.strip_prefix('\u{feff}').unwrap_or(&text) != file.text())
    })
}

pub(super) fn clear() {
    crate::session::reset(&LAST);
}

pub(super) fn entry_count() -> usize {
    LAST.lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .map_or(0, |snapshot| snapshot.results.len())
}

struct Entry {
    hidden: Vec<Option<Ty>>,
    inferred: Arc<InferenceResult>,
}

struct CheckedMir {
    key: [u8; 32],
    bodies: BTreeMap<FunctionId, (TextRange, Arc<flux_mir::CheckedFunction>)>,
}

#[derive(Clone)]
struct CheckedDeclarations {
    key: [u8; 32],
    imports: Weak<ImportedMir>,
    /// Only source checking supplies the signatures before body inference.
    signatures: Option<Arc<Signatures>>,
}

struct Snapshot {
    source: PathBuf,
    context: [u8; 32],
    signatures: Option<[u8; 32]>,
    functions: FunctionBodies,
    constants: Bodies<Const>,
    results: BTreeMap<FunctionId, Arc<Entry>>,
    mir: Option<CheckedMir>,
    declarations: Option<CheckedDeclarations>,
    lowered: Option<LoweredSources>,
    build: Mutex<Option<CheckedBuild>>,
}

struct LoweredSources {
    imports: Weak<ImportedMir>,
    files: BTreeMap<FileId, Arc<SourceFile>>,
    nodes: Vec<(FunctionId, FileId, NodeId)>,
}

impl LoweredSources {
    fn retain(hir: &Hir, imports: Weak<ImportedMir>) -> Self {
        let mut files = BTreeMap::new();
        let mut nodes = Vec::new();
        for (id, _) in hir.bodies.iter() {
            let function = &hir.items.functions[id];
            let file = function.loc.file;
            if let Some(source) = hir.items.files.get(&file)
                && source.expansion_of.is_none()
            {
                files.entry(file).or_insert_with(|| source.clone());
                nodes.push((id, file, function.node));
            }
        }
        Self {
            imports,
            files,
            nodes,
        }
    }
}

pub(super) struct CheckedBuild {
    configuration: [u8; 32],
    output: PathBuf,
    edited_source: Option<FileId>,
    sources: Vec<(FileId, Arc<SourceFile>)>,
    typed: TypedFile,
    mir: FileMir,
    artifacts: BuildArtifacts,
}

pub(super) struct BuildArtifacts {
    pub code: Option<flux_codegen::LibraryCode>,
    pub native_roots: Option<flux_codegen::NativeRootPlan>,
    pub imported_roots: Option<flux_mir::imported::RequiredRoots>,
    pub requirements: Option<semantic::EncodedRequirements>,
    pub mir_groups: Option<semantic::EncodedMirGroups>,
    pub interface: Option<semantic::LibraryInterface>,
    pub declarations: semantic::EncodedDeclarations,
}

pub(super) struct RecheckedBuild {
    pub function: FunctionId,
    pub archive_mir: bool,
    pub typed: TypedFile,
    pub mir: FileMir,
    pub edit: Option<flux_codegen::LibraryEdit>,
    pub native_edit: Option<(flux_codegen::NativeRootPlan, Box<flux_mir::Body>)>,
    pub imported_roots: Option<flux_mir::imported::RequiredRoots>,
    pub sections: semantic::PriorSections,
    pub interface: Option<semantic::LibraryInterface>,
}

enum BodyEdit {
    Recheck,
    Argument(super::check_delta::ArgumentEdit),
}

impl CheckedBuild {
    pub(super) fn retain(
        hir: &Hir,
        files: &[u32],
        configuration: [u8; 32],
        (output, edited_source): (&Path, Option<FileId>),
        typed: TypedFile,
        mir: FileMir,
        artifacts: BuildArtifacts,
    ) -> Option<Self> {
        if mir.shared_builtin_mir().is_none()
            || !typed.warnings.is_empty()
            || !mir.warnings.is_empty()
            || !super::check_delta::cacheable(hir, files)
        {
            return None;
        }
        let sources = files
            .iter()
            .map(|&raw| {
                let id = FileId(raw);
                Some((id, hir.items.files.get(&id)?.clone()))
            })
            .collect::<Option<_>>()?;
        Some(Self {
            configuration,
            output: output.to_owned(),
            edited_source,
            sources,
            typed,
            mir,
            artifacts,
        })
    }

    fn edited_source(&self, hir: &Hir, id: FunctionId) -> Option<BodyEdit> {
        let function = &hir.items.functions[id];
        let changed = function.loc.file;
        let current = hir.items.files.get(&changed)?;
        let (_, source) = self.sources.iter().find(|(file, _)| *file == changed)?;
        if current.expansion_of.is_some() || current.parse.root().text_range().start() != 0 {
            return None;
        }
        let new = AstFn::cast(current.parse.tree().node(function.node))?;
        let block = new.body()?.syntax().text_range();
        let before = source.text();
        let after = current.text();
        let (from, to) = super::check_delta::change_range(before, after)?;
        if from < block.start() as usize
            || to > block.end() as usize
            || !before.as_bytes()[from..to].is_ascii()
            || !after.as_bytes()[from..to].is_ascii()
            || self.sources.iter().any(|(file, source)| {
                *file != changed
                    && hir
                        .items
                        .files
                        .get(file)
                        .is_none_or(|current| current.text() != source.text())
            })
        {
            return None;
        }
        let old = source
            .parse
            .root()
            .descendants()
            .filter_map(AstFn::cast)
            .find(|old| old.syntax().text_range() == new.syntax().text_range())?;
        if old.body()?.syntax().text_range() != block {
            return None;
        }
        if self.artifacts.native_roots.is_some()
            && !hir.items.crates[hir.items.main_crate().0 as usize].expanded_host_macros()
            && let Some(args) = super::check_delta::runtime_arguments(hir, &self.mir, id, old)
            && let Some(edit) = super::check_delta::SourceEdit::between(before, after)
            && let Some(argument) = args.iter().find_map(|arg| arg.edit(after, edit))
        {
            return Some(BodyEdit::Argument(argument));
        }
        (super::check_delta::ordinary_syntax(new) && super::check_delta::ordinary_syntax(old))
            .then_some(BodyEdit::Recheck)
    }
}

pub(super) struct CheckedBodies {
    source: PathBuf,
    context: [u8; 32],
    signatures: Option<[u8; 32]>,
    results: BTreeMap<FunctionId, Arc<Entry>>,
    mir: Option<CheckedMir>,
    declarations: Option<CheckedDeclarations>,
    lowering_imports: Option<Weak<ImportedMir>>,
}

impl CheckedBodies {
    pub(super) fn save(self, hir: &mut Hir, build: Option<CheckedBuild>) {
        let build = build.filter(|_| self.declarations.is_some());
        let argument_only = self
            .declarations
            .as_ref()
            .is_some_and(|declarations| declarations.signatures.is_none())
            && build
                .as_ref()
                .is_some_and(|build| build.artifacts.native_roots.is_some());
        if self.signatures.is_none() && !argument_only {
            return;
        }
        let lowered = self
            .lowering_imports
            .map(|imports| LoweredSources::retain(hir, imports));
        let (functions, constants) = hir.take_bodies();
        let old = LAST
            .lock()
            .expect("function check cache poisoned")
            .replace(Arc::new(Snapshot {
                source: self.source,
                context: self.context,
                signatures: self.signatures,
                functions,
                constants,
                results: self.results,
                mir: if build.is_some() { None } else { self.mir },
                declarations: self.declarations,
                lowered,
                build: Mutex::new(build),
            }));
        drop(old);
    }
}

pub(super) struct Cache<'a> {
    hir: &'a Hir,
    indices: &'a CrateIndices,
    source: &'a Path,
    context: [u8; 32],
    ids: IdMap,
    signatures: Option<[u8; 32]>,
    opaque_slots: Vec<(FunctionId, u32)>,
    previous: Option<Arc<Snapshot>>,
    // Functions with block items cannot reuse inference in isolation.
    // Keep their snapshot private to the native argument proof.
    argument_candidate: Option<Arc<Snapshot>>,
    results: BTreeMap<FunctionId, Arc<Entry>>,
    reused: usize,
    mir: Option<CheckedMir>,
    declaration_inputs: Option<([u8; 32], Weak<ImportedMir>)>,
    declarations: Option<CheckedDeclarations>,
    lowering_imports: Option<Weak<ImportedMir>>,
}

pub(super) struct Inputs<'a> {
    pub(super) dependency_checksums: &'a [u8],
    pub(super) settings: (bool, PanicStrategy),
    pub(super) source: &'a Path,
    pub(super) declarations: Option<([u8; 32], Weak<ImportedMir>)>,
}

pub(super) struct BodyContext {
    context: [u8; 32],
    ids: IdMap,
    ranges: Vec<u8>,
}

impl BodyContext {
    pub(super) fn new(
        items: &ItemTree,
        own: CrateId,
        indices: &CrateIndices,
        dependencies: &[semantic::Dependency],
        settings: (bool, PanicStrategy),
        dependency_checksums: &[u8],
        track_ranges: bool,
    ) -> Option<Self> {
        let mut e = Encoder::with_ids(semantic::artifact_ids(indices, own, dependencies).ok()?);
        e.positions = Positions::Omitted;
        // The item archive binds the expanded source, cfg, environment and
        // aliases. These settings also select the checker and MIR behavior.
        settings.encode(&mut e).ok()?;
        std::env::current_dir().ok()?.encode(&mut e).ok()?;
        dependency_checksums.encode(&mut e).ok()?;
        // Inference results use process-local IDs. A canonical archive
        // alone does not distinguish two allocations of the same items.
        for (_, raw) in indices.tables() {
            raw.encode(&mut e).ok()?;
        }
        indices.source_ranges.encode(&mut e).ok()?;
        let ranges = if track_ranges {
            flux_hir::flib::write_items_with_omitted_ranges(items, own, indices, &mut e).ok()?
        } else {
            flux_hir::flib::write_items_with_indices(items, own, indices, &mut e).ok()?;
            Vec::new()
        };
        let ids = std::mem::take(&mut e.ids);
        let context = digest(&e.into_bytes());
        Some(Self {
            context,
            ids,
            ranges,
        })
    }

    pub(super) fn lower(
        &self,
        collected: CollectedSource,
        db: &SourceDb,
        workers: usize,
        source: &Path,
        imports: &Weak<ImportedMir>,
    ) -> (Hir, usize) {
        let previous = LAST
            .lock()
            .expect("function check cache poisoned")
            .as_ref()
            .filter(|old| old.source == source && old.context == self.context)
            .cloned();
        if let Some(previous) = &previous
            && let Some(lowered) = &previous.lowered
            && lowered.imports.ptr_eq(imports)
        {
            let matching_files: BTreeSet<_> = lowered
                .files
                .iter()
                .filter_map(|(&id, old)| {
                    let file = collected.items.files.get(&id)?;
                    file.shares_physical_parse(old).then_some(id)
                })
                .collect();
            return collected.lower_reusing(db, workers, &previous.functions, |id, function| {
                let file = function.loc.file;
                matching_files.contains(&file)
                    && lowered
                        .nodes
                        .binary_search(&(id, file, function.node))
                        .is_ok()
            });
        }
        (collected.lower_with_workers(db, workers), 0)
    }
}

impl<'a> Cache<'a> {
    pub(super) fn new(
        hir: &'a Hir,
        own: CrateId,
        indices: &'a CrateIndices,
        dependencies: &[semantic::Dependency],
        inputs: Inputs<'a>,
        prepared: Option<(BodyContext, Weak<ImportedMir>)>,
    ) -> Option<Self> {
        let (prepared, lowering_imports) = prepared.unzip();
        let BodyContext {
            context,
            ids,
            mut ranges,
        } = prepared.or_else(|| {
            BodyContext::new(
                &hir.items,
                own,
                indices,
                dependencies,
                inputs.settings,
                inputs.dependency_checksums,
                inputs.declarations.is_some(),
            )
        })?;
        let previous = LAST
            .lock()
            .expect("function check cache poisoned")
            .as_ref()
            .filter(|snapshot| snapshot.context == context)
            .cloned();
        let (previous, argument_candidate) = match previous {
            Some(previous) if !same_body_dependencies(&previous, hir) => {
                (None, inputs.declarations.is_some().then_some(previous))
            }
            previous => (previous, None),
        };
        let declaration_inputs = inputs.declarations.map(|(identity, imports)| {
            // The context binds the records, their ownership ranges and the
            // imported inputs. Add the byte ranges in record order to also
            // distinguish declaration positions.
            ranges.extend_from_slice(&identity);
            ranges.extend_from_slice(&context);
            (digest(&ranges), imports)
        });
        Some(Self {
            hir,
            indices,
            source: inputs.source,
            context,
            ids,
            signatures: None,
            opaque_slots: Vec::new(),
            previous,
            argument_candidate,
            results: BTreeMap::new(),
            reused: 0,
            mir: None,
            declaration_inputs,
            declarations: None,
            lowering_imports,
        })
    }

    pub(super) fn reused(&self) -> usize {
        self.reused
    }

    fn previous_signatures(&self) -> Option<&Arc<Signatures>> {
        let (key, imports) = self.declaration_inputs.as_ref()?;
        let old = self.previous.as_ref()?.declarations.as_ref()?;
        // The same retained dependencies also prove their raw IDs and their
        // signature-level constant inputs.
        if old.key == *key && old.imports.ptr_eq(imports) {
            old.signatures.as_ref()
        } else {
            None
        }
    }

    pub(super) fn reused_signatures(&self) -> bool {
        self.previous_signatures().is_some()
    }

    /// Archive MIR has passed checking with the final signatures. Keep the
    /// declaration key for argument edits that leave those signatures intact.
    pub(super) fn retain_promoted_arguments(&mut self) -> bool {
        let Some((key, imports)) = &self.declaration_inputs else {
            return false;
        };
        self.declarations = Some(CheckedDeclarations {
            key: *key,
            imports: imports.clone(),
            signatures: None,
        });
        true
    }

    /// Releases the old generated code before a verified, incompatible edit
    /// starts preparing new native code for the same output.
    pub(super) fn release_stale_build(&self, output: &Path) -> bool {
        let stale = LAST
            .lock()
            .expect("function check cache poisoned")
            .as_ref()
            .filter(|snapshot| snapshot.source == self.source && snapshot.context != self.context)
            .cloned();
        let Some(stale) = stale else {
            return false;
        };
        let build = stale
            .build
            .lock()
            .expect("checked build cache poisoned")
            .take_if(|build| build.output == output);
        build.is_some()
    }

    pub(super) fn reuse_build(
        &mut self,
        configuration: [u8; 32],
        imports: &ImportedMir,
    ) -> Option<RecheckedBuild> {
        let previous = self
            .previous
            .as_ref()
            .or(self.argument_candidate.as_ref())?;
        let (key, imports_key) = self.declaration_inputs.as_ref()?;
        let mut declarations = previous.declarations.as_ref()?.clone();
        if !declarations.imports.ptr_eq(imports_key) {
            return None;
        }
        let archive_mir = declarations.signatures.is_none();
        let same_ranges = declarations.key == *key;
        let mut stored = previous.build.lock().expect("checked build cache poisoned");
        let baseline = stored
            .as_ref()
            .filter(|old| old.configuration == configuration)?;
        let (id, moved, edit) = if same_ranges {
            let mut changes = self.hir.bodies.iter().filter(|(id, body)| {
                !previous.functions.shares(*id, &self.hir.bodies)
                    && previous.functions.get(*id) != Some(*body)
            });
            let (id, _) = changes.next()?;
            if changes.next().is_some() {
                return None;
            }
            (id, None, baseline.edited_source(self.hir, id)?)
        } else {
            declarations.signatures.as_ref()?;
            self.previous.as_ref()?;
            let moved = relocate::Relocation::prove(baseline, self.hir, self.indices, previous)?;
            (moved.function, Some(moved), BodyEdit::Recheck)
        };
        let (body, source_map) = self.hir.bodies.get(id)?;
        let function = &self.hir.items.functions[id];
        if !super::check_delta::eligible(self.hir, function) {
            return None;
        }
        match edit {
            BodyEdit::Argument(_) => {
                if !previous.constants.iter().eq(self.hir.const_bodies())
                    || previous.functions.iter().count() != self.hir.bodies.iter().count()
                    || &previous.functions.get(id)?.1 != source_map
                    || !super::check_delta::cacheable(self.hir, &self.indices.files)
                {
                    return None;
                }
            }
            // Reusing a build keeps the narrower rule it was proved under:
            // no block of the edited function has a module.
            BodyEdit::Recheck
                if archive_mir
                    || self.previous.is_none()
                    || body.block_modules.iter().next().is_some()
                    || !ordinary(&self.hir.items, function, body) =>
            {
                return None;
            }
            BodyEdit::Recheck => {}
        }
        let mut build = stored.take()?;
        drop(stored);
        let relocated = if let Some(moved) = &moved {
            let relocated = moved.apply(self.hir, self.indices, &mut build, &mut declarations)?;
            declarations.key = *key;
            relocated
        } else {
            Default::default()
        };
        let reuse_mir_tail = build.artifacts.mir_groups.is_some()
            && std::env::var_os("FLUX_EXPERIMENT_REUSE_MIR_TAIL").is_some();
        let (old_body, same_closures) = if let BodyEdit::Argument(argument) = edit {
            let old = argument.apply(
                build.mir.bodies.get_mut(id)?,
                &previous.functions.get(id)?.0,
                body,
                source_map,
            )?;
            (old, true)
        } else {
            let result =
                flux_ty::infer_body(&self.hir.items, &build.typed.sigs, id, body, source_map);
            let old = build.typed.bodies.get(id)?;
            if !old.reusable()
                || old.deferred_pats
                || !old.new_arg_tys.is_empty()
                || !old.missing_lens.is_empty()
                || !flux_ty::inference_references(&self.hir.items, old)
                    .eq(flux_ty::inference_references(&self.hir.items, &result))
            {
                return None;
            }
            build.typed.bodies.insert(id, Arc::new(result));
            let checked = flux_mir::checked_isolated_function(
                self.hir,
                &build.typed,
                id,
                imports,
                &build.mir,
            )?;
            let same_closures = (build.artifacts.code.is_some()
                || build.artifacts.native_roots.is_some()
                || build.artifacts.interface.is_some()
                || reuse_mir_tail)
                && checked.unchanged_closures(&build.mir, id);
            let old_body = checked.replace(&self.hir.items, &mut build.mir, id)?;
            (old_body, same_closures)
        };
        self.signatures = previous.signatures;
        self.declarations = Some(declarations);
        self.results = previous
            .results
            .iter()
            .filter(|(function, _)| **function != id)
            .map(|(&id, result)| (id, result.clone()))
            .collect();
        // Both proofs preserve source line positions. Only executable
        // builds can use the argument edit, so a published library still
        // requires the isolated function and closure checks.
        let items = &self.hir.items;
        let new_body = &build.mir.bodies[id];
        let same_references = old_body.callees() == new_body.callees()
            && old_body.object_methods(items) == new_body.object_methods(items);
        let interface = build.artifacts.interface.filter(|previous| {
            moved.as_ref().is_none_or(|edit| {
                previous
                    .source_ends
                    .as_deref()
                    .is_some_and(|ends| edit.keeps_interface_locations(items, ends))
            }) && same_closures
                && !super::instantiated(items, id)
                && same_references
        });
        let mut declarations = build.artifacts.declarations;
        if relocated.regions_changed {
            declarations.signatures = None;
        }
        // The replacement rules exclude promotions and coroutines in the
        // edited body. Calls and object methods account for its summary rows.
        if !same_references {
            declarations.summary = None;
        }
        Some(RecheckedBuild {
            function: id,
            archive_mir,
            typed: build.typed,
            mir: build.mir,
            native_edit: build
                .artifacts
                .native_roots
                .filter(|_| moved.is_none() && same_closures)
                .map(|roots| (roots, Box::new(old_body.clone()))),
            // The same retained imports and source declarations still resolve
            // their references to the same concrete functions and instances.
            imported_roots: build.artifacts.imported_roots.filter(|_| same_ranges),
            edit: build
                .artifacts
                .code
                .filter(|code| {
                    same_closures && moved.as_ref().is_none_or(|edit| edit.keeps_locations(code))
                })
                .map(|previous| flux_codegen::LibraryEdit {
                    previous,
                    function: id,
                    old_body: Box::new(old_body),
                }),
            // The declaration cache proves the same local and dependency IDs,
            // so the encoded artifact references still use the same map.
            sections: semantic::PriorSections {
                requirements: build.artifacts.requirements,
                mir: build.artifacts.mir_groups.map(|previous| {
                    let mut changed = relocated.functions;
                    changed.insert(id);
                    let changed_closures = reuse_mir_tail.then(|| {
                        let mut changed = relocated.closure_functions;
                        if !same_closures {
                            changed.insert(id);
                        }
                        changed
                    });
                    semantic::MirGroupEdit {
                        previous,
                        changed,
                        changed_closures,
                    }
                }),
                declarations,
            },
            interface,
        })
    }

    /// The signature tables after body-dependent lengths and auto traits.
    pub(super) fn mir_key(&self, sigs: &Signatures) -> Option<[u8; 32]> {
        self.signatures?;
        let mut e = Encoder::with_ids(self.ids.clone());
        e.positions = Positions::Omitted;
        // The full initial signatures already matched at an inference hit.
        // These are the tables that later inference and auto-trait proofs
        // extend before MIR building.
        sigs.array_lens.encode(&mut e).ok()?;
        sigs.arg_tys.encode(&mut e).ok()?;
        sigs.hidden.encode(&mut e).ok()?;
        let mut witnesses: Vec<_> = sigs.coroutine_witnesses.iter().collect();
        witnesses.sort_unstable_by_key(|(id, _)| {
            let owner = match id.owner {
                ClosureOwner::Function(id) => (false, id.into_raw()),
                ClosureOwner::Const(id) => (true, id.into_raw()),
            };
            (owner, id.index)
        });
        witnesses.len().encode(&mut e).ok()?;
        for (id, fields) in witnesses {
            id.encode(&mut e).ok()?;
            fields.encode(&mut e).ok()?;
        }
        Some(digest(&e.into_bytes()))
    }

    fn previous_mir(
        &self,
        key: &[u8; 32],
        id: FunctionId,
    ) -> Option<&Arc<flux_mir::CheckedFunction>> {
        let previous = self.previous.as_ref()?;
        // Sharing the inference entry proves the body, its source map, and
        // the initial type state matched. MIR also reads the final signatures.
        if !Arc::ptr_eq(previous.results.get(&id)?, self.results.get(&id)?) {
            return None;
        }
        let mir = previous.mir.as_ref()?;
        let (range, body) = mir.bodies.get(&id)?;
        (mir.key == *key && *range == self.hir.items.functions[id].def_range).then_some(body)
    }

    pub(super) fn reuse_mir(
        &self,
        key: &[u8; 32],
        id: FunctionId,
    ) -> Option<flux_mir::CheckedFunction> {
        self.previous_mir(key, id).map(|body| (**body).clone())
    }

    pub(super) fn retain_mir(&mut self, key: [u8; 32], mir: &flux_mir::FileMir) {
        let bodies = self
            .results
            .iter()
            .filter_map(|(&id, entry)| {
                let types = &entry.inferred;
                if !types.missing_lens.is_empty() || !types.new_arg_tys.is_empty() {
                    return None;
                }
                let body = if let Some(body) = self.previous_mir(&key, id) {
                    body.clone()
                } else {
                    Arc::new(flux_mir::CheckedFunction::retain(mir, id, types)?)
                };
                Some((id, (self.hir.items.functions[id].def_range, body)))
            })
            .collect();
        self.mir = Some(CheckedMir { key, bodies });
    }

    pub(super) fn finish(self) -> (CheckedBodies, IdMap) {
        let Self {
            source,
            context,
            signatures,
            results,
            mir,
            declarations,
            ids,
            lowering_imports,
            ..
        } = self;
        let checked = CheckedBodies {
            source: source.to_owned(),
            context,
            signatures,
            results,
            mir,
            declarations,
            lowering_imports,
        };
        (checked, ids)
    }
}

impl FunctionInference for Cache<'_> {
    fn source_signatures(&self) -> Option<Signatures> {
        let mut sigs = (**self.previous_signatures()?).clone();
        sigs.type_ids = sigs.type_ids.fork();
        Some(sigs)
    }

    fn prepare(&mut self, sigs: &Signatures, diagnostics: &[Diagnostic]) {
        let saved = self.previous_signatures().cloned();
        self.signatures = if saved.is_some() {
            self.previous
                .as_ref()
                .and_then(|previous| previous.signatures)
        } else {
            let mut e = Encoder::with_ids(self.ids.clone());
            e.positions = Positions::Omitted;
            sigs.encode_flib(&mut e)
                .ok()
                .map(|()| digest(&e.into_bytes()))
        };
        if diagnostics.is_empty()
            && let Some((key, imports)) = &self.declaration_inputs
        {
            let signatures = saved.unwrap_or_else(|| {
                // Keep the imported layers shared. Freezing could merge them
                // into a private copy of the whole dependency table.
                let mut sigs = sigs.clone();
                sigs.type_ids = sigs.type_ids.fork();
                Arc::new(sigs)
            });
            self.declarations = Some(CheckedDeclarations {
                key: *key,
                imports: imports.clone(),
                signatures: Some(signatures),
            });
        }
        self.opaque_slots = self
            .hir
            .bodies
            .iter()
            .filter_map(|(id, _)| sigs.opaques.get(id).map(|types| (id, types.len() as u32)))
            .flat_map(|(id, count)| (0..count).map(move |slot| (id, slot)))
            .collect();
        if self
            .previous
            .as_ref()
            .is_some_and(|prev| prev.signatures != self.signatures)
        {
            self.previous = None;
        }
    }

    fn retains(&self, id: FunctionId) -> bool {
        // The hidden types are compared when the result is asked for.
        self.signatures.is_some()
            && self.previous.as_ref().is_some_and(|previous| {
                let body = &self.hir.bodies[id];
                previous.results.contains_key(&id)
                    && previous.functions.get(id) == Some(body)
                    && ordinary(&self.hir.items, &self.hir.items.functions[id], &body.0)
            })
    }

    fn infer(
        &mut self,
        id: FunctionId,
        sigs: &Signatures,
        fresh: &dyn Fn() -> InferenceResult,
    ) -> Arc<InferenceResult> {
        let body = &self.hir.bodies[id];
        if self.signatures.is_none()
            || !ordinary(&self.hir.items, &self.hir.items.functions[id], &body.0)
        {
            return Arc::new(fresh());
        }
        let hidden: Vec<_> = self
            .opaque_slots
            .iter()
            .map(|slot| sigs.hidden.get(slot).copied())
            .collect();
        if let Some(previous) = &self.previous
            && previous.functions.get(id) == Some(body)
            && let Some(entry) = previous
                .results
                .get(&id)
                .filter(|entry| entry.hidden == hidden)
        {
            self.results.insert(id, entry.clone());
            self.reused += 1;
            return Arc::clone(&entry.inferred);
        }
        let inferred = Arc::new(fresh());
        if inferred.reusable() {
            self.results.insert(
                id,
                Arc::new(Entry {
                    hidden,
                    inferred: Arc::clone(&inferred),
                }),
            );
        }
        inferred
    }
}

/// A function no other body reads and whose own inference reads no other
/// body. A block gets a module whenever it holds a macro statement, as the
/// macro might declare items. A module that names nothing resolves every
/// name in the enclosing module, exactly as the block would without it.
fn ordinary(items: &ItemTree, function: &Function, body: &Body) -> bool {
    let declares_nothing = |module: flux_hir::ModuleId| {
        items
            .def_map
            .scopes
            .get(module.index())
            .is_some_and(|scope| {
                scope.types.is_empty()
                    && scope.values.is_empty()
                    && scope.macros.is_empty()
                    && scope.anonymous_traits.is_empty()
            })
    };
    !function.is_const
        && !function.is_async
        && function.opaques.is_empty()
        && body.const_blocks.iter().next().is_none()
        && body
            .block_modules
            .iter()
            .all(|(_, &module)| declares_nothing(module))
        && !body
            .exprs
            .values()
            .any(|expr| matches!(expr, Expr::Closure { is_async: true, .. }))
}

fn same_body_dependencies(previous: &Snapshot, hir: &Hir) -> bool {
    // Constant evaluation and coroutine/opaque types can read across function
    // boundaries. Ordinary body edits cannot change those inputs.
    previous.constants.iter().eq(hir.const_bodies())
        && previous
            .functions
            .iter()
            .zip(hir.bodies.iter())
            .all(|((id, old), (current, new))| {
                if id != current {
                    return false;
                }
                let function = &hir.items.functions[id];
                previous.functions.shares(id, &hir.bodies)
                    || (ordinary(&hir.items, function, &old.0)
                        && ordinary(&hir.items, function, &new.0))
                    || old == new
            })
        && previous.functions.iter().count() == hir.bodies.iter().count()
}
