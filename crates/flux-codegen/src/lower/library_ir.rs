//! Ownership of one debug library's lowered module between consecutive edits.

use std::sync::Arc;

use flux_hir::flib::{Encoder, Error, Positions};
use flux_ty_ir::type_identity::DefinitionOrdinals;

use super::*;

type LocationEnds = FxHashMap<flux_hir::FileId, u32>;

pub(super) fn include_locations(
    ends: &mut LocationEnds,
    locations: impl IntoIterator<Item = (flux_hir::FileId, u32)>,
) {
    for (file, offset) in locations {
        let end = ends.entry(file).or_default();
        *end = (*end).max(offset);
    }
}

pub(super) fn take_location_ends(ctx: &mut Ctx<'_>) -> LocationEnds {
    let mut ends = std::mem::take(&mut ctx.location_ends);
    include_locations(&mut ends, ctx.locations.keys().copied());
    ends
}

/// Tests whether a concrete runtime closure could use its source positions.
pub fn closure_source_positions(items: &flux_hir::ItemTree) -> impl Fn(&Body) -> bool + '_ {
    use flux_hir::Intrinsic;

    let tracked = std::cell::LazyCell::new(|| {
        items
            .functions
            .values()
            .filter(|f| f.track_caller)
            .map(|f| f.name)
            .collect::<FxHashSet<_>>()
    });
    move |body: &Body| {
        !body.inline_constants.is_empty()
            || body
                .blocks
                .values()
                .any(|block| match &block.terminator.kind {
                    TerminatorKind::Assert { .. } => true,
                    TerminatorKind::Drop { .. } => tracked.contains(&flux_intern::sym::drop),
                    TerminatorKind::Call { func, .. } => {
                        let callee = &items.functions[*func];
                        match callee.intrinsic {
                            // Monomorphization can replace these with calls that
                            // pass a location from the original terminator.
                            Some(
                                Intrinsic::BoxCallOnce
                                | Intrinsic::SizedDispatch
                                | Intrinsic::CallerLocation,
                            ) => true,
                            Some(Intrinsic::DropInPlace) => {
                                tracked.contains(&flux_intern::sym::drop)
                            }
                            _ => {
                                callee.track_caller
                                    || matches!(callee.owner, Some(Owner::Trait(_)))
                                        && tracked.contains(&callee.name)
                            }
                        }
                    }
                    TerminatorKind::CallIndirect { .. }
                    | TerminatorKind::Goto(_)
                    | TerminatorKind::SwitchInt { .. }
                    | TerminatorKind::Return
                    | TerminatorKind::UnwindResume
                    | TerminatorKind::UnwindTerminate
                    | TerminatorKind::Unreachable => false,
                })
    }
}

/// Code from a successful split build and the instance collection it used.
pub struct LibraryCode {
    module: Box<Module>,
    collection: Arc<flux_mir::mono::Collected>,
    plan: Option<crate::PartitionPlan>,
    ordinals: Option<DefinitionOrdinals>,
    location_ends: LocationEnds,
    analysis: Option<LibraryAnalysis>,
}

#[derive(Clone, Copy)]
pub(super) struct AnalysisKey {
    pub(super) context: [u8; 32],
    pub(super) digest: [u8; 32],
}

impl AnalysisKey {
    /// The checked edit certifies every body except the one it supplies.
    pub(super) fn after_edit(
        self,
        context: [u8; 32],
        edit: &LibraryEdit,
        mir: &FileMir,
        encode: impl Fn(&Body, &mut Encoder) -> Result<(), Error>,
    ) -> Option<Self> {
        if context != self.context {
            return None;
        }
        let encode_body = |body| {
            let mut e = Encoder::new();
            e.positions = Positions::Omitted;
            encode(body, &mut e)?;
            Ok::<_, Error>(e.into_bytes())
        };
        let current = mir.bodies.get(edit.function)?;
        (encode_body(&edit.old_body).ok()? == encode_body(current).ok()?).then_some(self)
    }
}

pub(super) struct LibraryAnalysis {
    pub(super) reachability: AnalysisKey,
    pub(super) collection: AnalysisKey,
    pub(super) direct_requirements: Option<Box<[Instance]>>,
}

impl LibraryCode {
    /// Whether a source edit starting at `offset` may change a location
    /// already materialized in this library.
    pub fn uses_locations_at_or_after(&self, file: flux_hir::FileId, offset: u32) -> bool {
        self.location_ends
            .get(&file)
            .is_some_and(|&end| end >= offset)
    }
}

/// A validated edit whose only changed checked body is an ordinary function.
pub struct LibraryEdit {
    pub previous: LibraryCode,
    pub function: FunctionId,
    pub old_body: Box<Body>,
}

impl LibraryEdit {
    pub(super) fn analysis(&self) -> Option<&LibraryAnalysis> {
        self.previous.analysis.as_ref()
    }

    /// The one body that may differ from a successful build of this collection.
    pub(super) fn changed_function(
        &self,
        collection: &Arc<flux_mir::mono::Collected>,
    ) -> Option<FunctionId> {
        // The collection binds the interface, closure and constant inputs,
        // raw IDs, and exact dependencies. The caller proved the body edit.
        Arc::ptr_eq(&self.previous.collection, collection).then_some(self.function)
    }

    pub(super) fn take_ordinals(
        &mut self,
        collection: &Arc<flux_mir::mono::Collected>,
    ) -> Option<DefinitionOrdinals> {
        self.changed_function(collection)?;
        self.previous.ordinals.take()
    }
}

pub(crate) struct LibraryLowering {
    pub(super) collection: Arc<flux_mir::mono::Collected>,
    pub(super) edit: Option<crate::PartitionEdit>,
    pub(super) plan: Option<crate::PartitionPlan>,
    pub(super) ordinals: Option<DefinitionOrdinals>,
    pub(super) location_ends: LocationEnds,
    pub(super) analysis: Option<LibraryAnalysis>,
}

impl LibraryLowering {
    pub(super) fn retain_ordinals(&mut self, symbols: &Symbols<'_>) {
        self.ordinals = symbols.definitions.borrow_mut().take_ordinals(1024 * 1024);
    }
}

impl LoweredCrate {
    pub fn take_partition_edit(&mut self) -> Option<crate::PartitionEdit> {
        self.library.as_mut()?.edit.take()
    }

    pub fn retain_partition(&mut self, partition: crate::PartitionPlan) {
        if let Some(library) = &mut self.library {
            library.plan = Some(partition);
        }
    }

    /// A single-unit backend optimizes its input in place. Preserve the
    /// unmodified module for the next edit and compile a private copy.
    pub fn retain_library_code(&mut self) -> Option<LibraryCode> {
        let code = self.take_library_code()?;
        self.module = (*code.module).clone();
        Some(code)
    }

    /// Whether a split library needs the original definitions after compilation.
    pub fn can_retain_library_code(&self) -> bool {
        let Some(library) = &self.library else {
            return false;
        };
        // A split executable can contain thousands of small generic
        // instances. Keep the same limit on total IR values in both cases.
        let max_functions = if self.native_roots.is_some() && library.plan.is_some() {
            16_384
        } else {
            8192
        };
        self.module.functions.len() <= max_functions
            && self.call_hints.last.is_empty()
            && self.call_hints.unwrap.is_empty()
            && self
                .module
                .functions
                .iter()
                .map(Function::num_values)
                .sum::<usize>()
                <= 1_000_000
    }

    /// Give the backend the definitions. A later edit must never use the
    /// empty replacement module as its starting point, even on a full hit.
    pub fn take_module_for_units(&mut self) -> Module {
        self.library = None;
        std::mem::take(&mut self.module)
    }

    /// Moves the original module out after the backend compiled its units.
    pub fn take_library_code(&mut self) -> Option<LibraryCode> {
        let retain = self.can_retain_library_code();
        let library = self.library.take().filter(|_| retain)?;
        Some(LibraryCode {
            module: Box::new(std::mem::take(&mut self.module)),
            collection: library.collection,
            plan: library.plan,
            ordinals: library.ordinals,
            location_ends: library.location_ends,
            analysis: library.analysis,
        })
    }
}

pub(super) struct Replacement {
    pub(super) module: Module,
    pub(super) edit: Option<crate::PartitionEdit>,
    pub(super) location_ends: LocationEnds,
    pub(super) direct_requirements: Option<Box<[Instance]>>,
}

pub(super) fn replace<'a>(
    edit: LibraryEdit,
    collection: &Arc<flux_mir::mono::Collected>,
    inputs: Inputs<'a>,
    symbols: &'a Symbols<'a>,
    names: &'a dyn Fn(flux_hir::ConstId) -> String,
    owns: impl FnOnce(Instance) -> bool,
    reuse_symbols: bool,
) -> Option<Replacement> {
    let function = edit.changed_function(collection)?;
    let instance = Instance {
        function,
        args: &[],
    };
    if !owns(instance) {
        return None;
    }
    if !reuse_symbols {
        let fresh = Symbols::new(symbols.naming, symbols.definitions.borrow().fork());
        return replace_function(edit, instance, inputs, &fresh, names);
    }
    // Reuse definition and type lookups. Track the instance names used by
    // each version separately and restore the caller's table on fallback.
    let saved = symbols.instances.take();
    let result = replace_function(edit, instance, inputs, symbols, names);
    symbols.instances.replace(saved);
    result
}

fn replace_function<'a>(
    edit: LibraryEdit,
    instance: Instance,
    inputs: Inputs<'a>,
    symbols: &'a Symbols<'a>,
    names: &'a dyn Fn(flux_hir::ConstId) -> String,
) -> Option<Replacement> {
    let LibraryEdit {
        previous, old_body, ..
    } = edit;
    let current = inputs.mir.bodies.get(instance.function)?;
    let lower = |body: &Body| {
        let body = flux_mir::mono::instance_body(
            inputs.hir,
            &inputs.typed.sigs,
            &inputs.mir.discriminants,
            body,
            &[],
        );
        let mut ctx = Ctx::new(inputs, symbols, names);
        if ctx.has_pointer_wrapper(instance) {
            return None;
        }
        let body = ctx.inline_small(instance, body);
        let code = ctx.function(instance, &body, false);
        if !ctx.generated_functions.is_empty()
            || !ctx.evaluator.failures.is_empty()
            || !ctx.data_errors.is_empty()
            || !ctx.call_hints.last.is_empty()
            || !ctx.call_hints.unwrap.is_empty()
        {
            return None;
        }
        let location_ends = take_location_ends(&mut ctx);
        Some((
            code,
            Effects {
                names: symbols.instances.take(),
                data: ctx.data,
                statics: ctx.pending_statics,
                uses_abort: ctx.uses_abort,
            },
            location_ends,
        ))
    };
    let (old_code, before, _) = lower(&old_body)?;
    let (mut code, after, locations) = lower(current)?;
    if before != after
        || !old_code.callees().eq(code.callees())
        || !old_code.data_symbols().eq(code.data_symbols())
    {
        return None;
    }
    let mut module = *previous.module;
    let index = module
        .functions
        .iter()
        .position(|function| function.name == code.name)?;
    let original = &mut module.functions[index];
    if original.sig != code.sig
        || original.attrs != code.attrs
        || original.personality != code.personality
        || original.local != code.local
        || original.hidden != code.hidden
        || original.weak_odr != code.weak_odr
        || !original
            .callees()
            .map(|(slot, decl)| (slot, &decl.name, &decl.sig))
            .eq(code
                .callees()
                .map(|(slot, decl)| (slot, &decl.name, &decl.sig)))
    {
        return None;
    }
    let partition = previous
        .plan
        .and_then(|plan| plan.edit(index, original, &code));
    // The backend never mutates the retained module. Its declarations
    // and all definition attributes still match, so keep the synchronized
    // attributes on the replacement's confirmed call slots.
    for (slot, decl) in original.callees() {
        code.set_callee_attrs(slot, decl.attrs.clone());
    }
    *original = code;
    let mut location_ends = previous.location_ends;
    include_locations(&mut location_ends, locations);
    inputs
        .mir
        .deferred_error()
        .is_none()
        .then_some(Replacement {
            module,
            edit: partition,
            location_ends,
            // The collection, referenced names, call slots and data symbols
            // matched. The replacement needs the same external instances.
            direct_requirements: previous.analysis.and_then(|a| a.direct_requirements),
        })
}

#[derive(PartialEq, Eq)]
struct Effects {
    names: FxHashMap<Instance, String>,
    data: Vec<DataObject>,
    statics: Vec<flux_hir::ConstId>,
    uses_abort: bool,
}
