//! Native definitions retained by exported interfaces and their MIR templates.
use flux_hir::def_map::{Def, Ns, Resolved};
use flux_hir::flib::{Encode, Encoder, Error, Positions};
use flux_hir::{
    ConstId, CrateId, FunctionId, Hir, ItemTree, ModuleId, Owner, StructId, TraitId, TypeRef,
    Visibility,
};
use flux_mir::drop_parameters::FileDropParameters;
use flux_mir::eval::Value;
use flux_mir::{
    Body, Constant, FileMir, Operand, Place, PlaceTy, Rvalue, StatementKind, TerminatorKind,
};
use flux_ty::{ClosureOwner, Instance, Signatures, Ty, TyKind};
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use std::cell::OnceCell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Mutex;

use super::library_ir::{AnalysisKey, LibraryEdit};

pub(super) mod named;

#[derive(Clone)]
pub(super) struct Roots {
    pub functions: Vec<FunctionId>,
    pub statics: Vec<ConstId>,
}

pub(super) fn same_body_effects(old: &Body, current: &Body) -> bool {
    let encode = |body| {
        let mut encoder = Encoder::new();
        encoder.positions = Positions::Omitted;
        BodyEffects::collect(body).encode(body, &mut encoder)?;
        Ok::<_, Error>(encoder.into_bytes())
    };
    encode(old)
        .ok()
        .zip(encode(current).ok())
        .is_some_and(|(old, current)| old == current)
}

struct CachedRoots {
    key: [u8; 32],
    roots: Roots,
}

static LAST_LIBRARY: Mutex<Option<CachedRoots>> = Mutex::new(None);

/// Reuses roots only when the declarations, exact dependency archives and
/// local effects read by the walk all match.
///
/// `mode` is whether the library leaves out shared instances and whether it
/// inlines them. It decides what `find` and the collection that follows do.
pub(super) fn library_reusing(
    mir: &FileMir,
    inputs: &super::LibraryReachability<'_>,
    mode: (bool, bool),
    edit: Option<&LibraryEdit>,
    timings: bool,
    find: impl FnOnce() -> Roots,
) -> (Roots, bool, Option<AnalysisKey>) {
    let key = library_key(mir, inputs, mode, edit, timings).ok();
    if let Some(key) = key
        && let Some(cached) = LAST_LIBRARY
            .lock()
            .expect("library reachability cache poisoned")
            .as_ref()
            .filter(|cached| cached.key == key.digest)
    {
        return (cached.roots.clone(), true, Some(key));
    }
    let roots = find();
    if let Some(key) = key
        && mir.deferred_error().is_none()
    {
        *LAST_LIBRARY
            .lock()
            .expect("library reachability cache poisoned") = Some(CachedRoots {
            key: key.digest,
            roots: roots.clone(),
        });
    }
    (roots, false, key)
}

fn library_key(
    mir: &FileMir,
    inputs: &super::LibraryReachability<'_>,
    mode: (bool, bool),
    edit: Option<&LibraryEdit>,
    timings: bool,
) -> Result<AnalysisKey, Error> {
    let mut encoder = Encoder::new();
    encoder.positions = Positions::Omitted;
    mode.encode(&mut encoder)?;
    encoder.write(&inputs.interface);
    encoder.blob(inputs.dependencies)?;
    // A build without a separate built-in object borrows only the templates
    // local checking reached. That subset affects the native walk.
    mir.shared_builtin_mir().is_some().encode(&mut encoder)?;
    let builtin_functions = mir.restricted_builtin_functions().map(|functions| {
        let mut functions: Vec<_> = functions.iter().copied().collect();
        functions.sort_unstable();
        functions
    });
    builtin_functions.encode(&mut encoder)?;
    for (_, table) in inputs.indices.tables() {
        table.encode(&mut encoder)?;
    }
    // A consuming library can evaluate instances of imported constants.
    // Include those values since they can name functions through pointers.
    let mut instances = Vec::with_capacity(mir.const_values.instances.len());
    for (instance, value) in &mir.const_values.instances {
        let mut row = Encoder::new();
        row.positions = Positions::Omitted;
        instance.konst.encode(&mut row)?;
        instance.args.encode(&mut row)?;
        value.encode(&mut row)?;
        instances.push(row.into_bytes());
    }
    instances.sort_unstable();
    instances.encode(&mut encoder)?;
    let context = crate::digest::digest(&encoder.into_bytes());
    let encode_body = |body: &Body, e: &mut Encoder| BodyEffects::collect(body).encode(body, e);
    if let Some(key) = edit.and_then(|edit| {
        edit.analysis()?
            .reachability
            .after_edit(context, edit, mir, encode_body)
    }) {
        if timings {
            eprintln!("reused reachability inputs after checking the edited function");
        }
        return Ok(key);
    }

    // The interface covers closure and constant bodies. Ordinary function
    // bodies contribute only what Reach and its ownership analysis read.
    let mut encoder = Encoder::new();
    encoder.positions = Positions::Omitted;
    encoder.write(&context);
    for &id in &inputs.indices.functions {
        let body = mir.bodies.get(FunctionId::from_raw(id));
        body.is_some().encode(&mut encoder)?;
        if let Some(body) = body {
            encode_body(body, &mut encoder)?;
        }
    }
    Ok(AnalysisKey {
        context,
        digest: crate::digest::digest(&encoder.into_bytes()),
    })
}

pub(super) fn library(hir: &Hir, sigs: &Signatures, mir: &FileMir, krate: CrateId) -> Roots {
    let items = &hir.items;
    let is_local = |module: ModuleId| items.modules[module].krate == krate;
    // A re-export-only library has no native roots of its own. Walking
    // foreign templates cannot add a function or static to its object.
    if !items.functions.iter().any(|(_, f)| is_local(f.loc.module))
        && !items
            .consts
            .iter()
            .any(|(_, c)| c.is_static.is_some() && is_local(c.loc.module))
    {
        return Roots {
            functions: Vec::new(),
            statics: Vec::new(),
        };
    }
    let has_local_impls = items.impls.iter().any(|(_, imp)| is_local(imp.module));
    let mut reach = Reach::new(hir, sigs, mir, krate);
    for (id, function) in hir.items.functions.iter() {
        if !function.is_extern
            && function.link_name.is_some()
            && hir.items.modules[function.loc.module].krate == krate
        {
            reach.function(id, true);
        }
    }
    let mut modules = vec![hir.items.module_of(krate)];
    let mut seen = FxHashSet::default();
    while let Some(module) = modules.pop() {
        if !seen.insert(module) {
            continue;
        }
        let scope = &hir.items.def_map.scopes[module.index()];
        for binding in scope
            .types
            .values()
            .chain(scope.values.values())
            .chain(scope.anonymous_traits.iter())
        {
            if binding.vis != Visibility::Public {
                continue;
            }
            let owner = match binding.def {
                Def::Module(module) => {
                    if is_local(module) {
                        modules.push(module);
                    }
                    continue;
                }
                Def::Function(f) => items.functions[f].loc.module,
                Def::Const(c) | Def::Static(c) => items.consts[c].loc.module,
                Def::Struct(s) | Def::Variant(s, _) => items.structs[s].loc.module,
                Def::Trait(t) => items.traits[t].loc.module,
                Def::TypeAlias(a) => items.type_aliases[a].loc.module,
                Def::Macro(_) | Def::Primitive(_) => continue,
            };
            // A foreign binding can discover native definitions in this
            // crate only through impl selection. Leave actual references
            // from local signatures and bodies to the ordinary traversal.
            if is_local(owner) || has_local_impls {
                reach.definition(binding.def);
            }
        }
    }
    Ty::with_substitution_cache(|| reach.finish())
}

/// Collection finds the functions of an executable from its entry point. Only
/// the statics are roots of their own, and as in rustc they all are.
pub(super) fn executable_statics(items: &ItemTree) -> Roots {
    let krate = items.main_crate();
    Roots {
        functions: Vec::new(),
        statics: items
            .consts
            .iter()
            .filter(|(_, c)| c.is_static.is_some() && items.modules[c.loc.module].krate == krate)
            .map(|(id, _)| id)
            .collect(),
    }
}

pub(super) fn executable(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    required: &[FunctionId],
    native_leaf: Option<&dyn Fn(flux_mir::mono::Instance) -> bool>,
) -> Roots {
    let krate = hir.items.main_crate();
    let mut reach = Reach::new(hir, sigs, mir, krate);
    reach.native_leaf = native_leaf;
    for (id, f) in hir.items.functions.iter() {
        if (f.name.as_str() == hir.items.entry_function_name(hir.items.main_crate())
            && f.loc.module == hir.items.module_of(krate)
            && f.owner.is_none())
            || (!f.is_extern
                && f.link_name.is_some()
                && hir.items.modules[f.loc.module].krate == krate)
        {
            reach.function(id, true);
        }
    }
    for &id in required {
        reach.function(id, true);
    }
    Ty::with_substitution_cache(|| reach.finish())
}

type Context = (ClosureOwner, flux_ty::GenericArgs);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum CallbackAnchor {
    Closure(flux_ty::ClosureId),
    Function(FunctionId),
}

fn callback_anchors(args: flux_ty::GenericArgs) -> Vec<CallbackAnchor> {
    let mut pending = args.to_vec();
    let mut visited = FxHashSet::default();
    let mut anchors = Vec::new();
    let mut seen = FxHashSet::default();
    while let Some(ty) = pending.pop() {
        if !visited.insert(ty) {
            continue;
        }
        let anchor = match ty.kind() {
            TyKind::Closure(id, _) => Some(CallbackAnchor::Closure(id)),
            TyKind::FnDef(def) => Some(CallbackAnchor::Function(def.function)),
            _ => None,
        };
        if let Some(anchor) = anchor
            && seen.insert(anchor)
        {
            anchors.push(anchor);
        }
        pending.extend(ty.children());
    }
    anchors
}

struct Template {
    context: Context,
    runtime: bool,
    ancestors: Vec<Context>,
}

#[derive(Clone, Copy)]
struct CallbackContext {
    args: flux_ty::GenericArgs,
    receiver: TypeShape,
}

/// The operations whose types can change native reachability, in the order
/// the template walk applies them. The source body provides locals and values.
struct BodyEffects<'a> {
    constants: Vec<flux_ty::ConstInstance>,
    inline_constants: usize,
    operations: Vec<BodyEffect<'a>>,
    local_types: OnceCell<Vec<Ty>>,
}

enum BodyEffect<'a> {
    Call(FunctionId, flux_ty::GenericArgs),
    Drop(&'a Place),
    Indirect(&'a [Operand]),
    Unsize(&'a Operand, Ty),
    Pointer(FunctionId, flux_ty::GenericArgs),
}

impl<'a> BodyEffects<'a> {
    fn collect(body: &'a Body) -> Self {
        let mut constants: Vec<_> = body
            .inline_constants
            .iter()
            .flat_map(Body::const_items)
            .collect();
        let inline_constants = constants.len();
        let mut operations = Vec::new();
        for block in body.blocks.values() {
            match &block.terminator.kind {
                TerminatorKind::Call {
                    func, generic_args, ..
                } => {
                    operations.push(BodyEffect::Call(*func, generic_args));
                }
                TerminatorKind::Drop { place, .. } => operations.push(BodyEffect::Drop(place)),
                TerminatorKind::CallIndirect { args, .. } => {
                    operations.push(BodyEffect::Indirect(args))
                }
                _ => {}
            }
            for statement in &block.statements {
                if let StatementKind::Assign(_, Rvalue::Unsize(op, to)) = &statement.kind {
                    operations.push(BodyEffect::Unsize(op, *to));
                }
            }
            let operands = block
                .statements
                .iter()
                .filter_map(|s| match &s.kind {
                    StatementKind::Assign(_, r) => Some(r),
                    _ => None,
                })
                .flat_map(Rvalue::operands)
                .chain(block.terminator.kind.operands());
            for op in operands {
                match op {
                    Operand::Const(
                        Constant::Item { id, args, .. } | Constant::ItemRef { id, args, .. },
                    ) => {
                        constants.push(flux_ty::ConstInstance { konst: *id, args });
                    }
                    Operand::Const(Constant::Static { id, .. }) => {
                        constants.push(flux_ty::ConstInstance {
                            konst: *id,
                            args: &[],
                        });
                    }
                    Operand::Const(Constant::Fn { function, args, .. }) => {
                        operations.push(BodyEffect::Pointer(*function, args));
                    }
                    _ => {}
                }
            }
        }
        Self {
            constants,
            inline_constants,
            operations,
            local_types: OnceCell::new(),
        }
    }

    fn function_item_types(&self, body: &Body) -> impl Iterator<Item = Ty> + '_ {
        self.local_types
            .get_or_init(|| {
                let mut seen = FxHashSet::default();
                body.locals
                    .values()
                    .rev()
                    .map(|local| local.ty)
                    .filter(|ty| {
                        (ty.has_function_items() || ty.has_params() || ty.has_aliases_or_opaques())
                            && seen.insert(*ty)
                    })
                    .collect()
            })
            // Keep the last occurrence of each input so the LIFO walk keeps
            // its order even when different types normalize to the same type.
            .iter()
            .rev()
            .copied()
    }

    fn encode(&self, body: &Body, encoder: &mut Encoder) -> Result<(), Error> {
        flux_mir::mono::encode_reachability_local_types(body, encoder)?;
        self.inline_constants.encode(encoder)?;
        self.constants.len().encode(encoder)?;
        for constant in &self.constants {
            constant.konst.encode(encoder)?;
            constant.args.encode(encoder)?;
        }
        self.operations.len().encode(encoder)?;
        for operation in &self.operations {
            match *operation {
                BodyEffect::Call(function, args) => (0u8, function, args).encode(encoder)?,
                BodyEffect::Drop(place) => {
                    (1u8, body.locals[place.local].ty, &place.projection).encode(encoder)?;
                }
                BodyEffect::Unsize(operand, to) => {
                    (2u8, to).encode(encoder)?;
                    match operand {
                        Operand::Copy(place) | Operand::Move(place) => {
                            (false, body.locals[place.local].ty, &place.projection)
                                .encode(encoder)?;
                        }
                        Operand::Const(constant) => (true, constant).encode(encoder)?,
                    }
                }
                BodyEffect::Pointer(function, args) => (3u8, function, args).encode(encoder)?,
                // The library drop table follows ownership of indirect arguments.
                BodyEffect::Indirect(args) => (4u8, args).encode(encoder)?,
            }
        }
        body.promoted.encode(encoder)
    }
}

struct Reach<'a> {
    hir: &'a Hir,
    items: &'a ItemTree,
    sigs: &'a Signatures,
    mir: &'a FileMir,
    krate: CrateId,
    native_leaf: Option<&'a dyn Fn(flux_mir::mono::Instance) -> bool>,
    functions: FxHashSet<FunctionId>,
    const_functions: FxHashSet<(FunctionId, flux_ty::GenericArgs)>,
    runtime_functions: FxHashSet<(FunctionId, flux_ty::GenericArgs)>,
    work: Vec<Template>,
    drop_parameters: OnceCell<FileDropParameters<'a>>,
    current: Vec<Context>,
    constants: FxHashSet<(ConstId, flux_ty::GenericArgs)>,
    statics: FxHashSet<ConstId>,
    types: FxHashSet<(Ty, bool)>,
    exposed: FxHashSet<StructId>,
    opaque: FxHashSet<StructId>,
    opaque_traits: FxHashMap<TraitId, Vec<Ty>>,
    callback_bounds: FxHashMap<TraitId, Vec<flux_ty::Predicate>>,
    callback_requests: FxHashSet<Context>,
    callback_subjects: FxHashMap<Ty, Option<usize>>,
    seen_callback_contexts: FxHashSet<(TraitId, flux_ty::GenericArgs)>,
    callback_contexts: FxHashMap<(TraitId, Option<CallbackAnchor>), Vec<CallbackContext>>,
    growth: GrowthCache,
    dropped: FxHashSet<StructId>,
    traits: FxHashSet<TraitId>,
    impls: FxHashSet<flux_hir::ImplId>,
    drop_impls: FxHashSet<flux_hir::ImplId>,
    aliases: FxHashSet<flux_hir::TypeAliasId>,
    // Inputs are immutable for this traversal. Keep top-level normalization
    // separate from recursive erasure, which deliberately treats aliases as
    // unknown even when an independent closed occurrence can normalize.
    normalized_templates: std::cell::RefCell<FxHashMap<Ty, Ty>>,
    erased_templates: std::cell::RefCell<FxHashMap<Ty, Ty>>,
    symbolic_calls: FxHashMap<(FunctionId, flux_ty::GenericArgs, bool), Vec<Context>>,
    symbolic_constants: FxHashMap<flux_ty::ConstInstance, Vec<Context>>,
    closures: OnceCell<FxHashMap<ClosureOwner, Vec<&'a Body>>>,
    // This walk borrows each body for its lifetime, including lazy imports.
    body_effects: FxHashMap<*const Body, Rc<BodyEffects<'a>>>,
    parameter_contexts: FxHashMap<ClosureOwner, (flux_ty::GenericArgs, flux_ty::GenericArgs)>,
}

impl<'a> Reach<'a> {
    fn new(hir: &'a Hir, sigs: &'a Signatures, mir: &'a FileMir, krate: CrateId) -> Self {
        let mut reach = Self {
            hir,
            items: &hir.items,
            sigs,
            mir,
            krate,
            native_leaf: None,
            closures: OnceCell::new(),
            body_effects: FxHashMap::default(),
            parameter_contexts: FxHashMap::default(),
            functions: FxHashSet::default(),
            const_functions: FxHashSet::default(),
            runtime_functions: FxHashSet::default(),
            work: Vec::new(),
            drop_parameters: OnceCell::new(),
            current: Vec::new(),
            constants: FxHashSet::default(),
            statics: FxHashSet::default(),
            types: FxHashSet::default(),
            exposed: FxHashSet::default(),
            opaque: FxHashSet::default(),
            opaque_traits: FxHashMap::default(),
            callback_bounds: FxHashMap::default(),
            callback_requests: FxHashSet::default(),
            callback_subjects: FxHashMap::default(),
            seen_callback_contexts: FxHashSet::default(),
            callback_contexts: FxHashMap::default(),
            growth: GrowthCache::default(),
            dropped: FxHashSet::default(),
            traits: FxHashSet::default(),
            impls: FxHashSet::default(),
            drop_impls: FxHashSet::default(),
            aliases: FxHashSet::default(),
            normalized_templates: Default::default(),
            erased_templates: Default::default(),
            symbolic_calls: FxHashMap::default(),
            symbolic_constants: FxHashMap::default(),
        };
        for (id, konst) in hir.items.consts.iter() {
            if (konst.used || konst.export_symbol.is_some()) && reach.own(konst.loc.module) {
                reach.konst(id);
            }
        }
        reach
    }

    fn closure_bodies(&self, owner: ClosureOwner) -> Option<Vec<&'a Body>> {
        self.closures
            .get_or_init(|| {
                let mut closures: FxHashMap<_, Vec<_>> = FxHashMap::default();
                for ((id, _), body) in &self.mir.closures {
                    closures.entry(id.owner).or_default().push(body);
                }
                if let Some(suite) = self.mir.shared_builtin_mir() {
                    for ((id, _), body) in &suite.closures {
                        if matches!(id.owner, ClosureOwner::Function(_)) {
                            closures.entry(id.owner).or_default().push(body);
                        }
                    }
                }
                closures
            })
            .get(&owner)
            .cloned()
    }

    fn own(&self, module: ModuleId) -> bool {
        self.items.modules[module].krate == self.krate
    }

    fn definition(&mut self, def: Def) {
        match def {
            Def::Function(f) => self.interface_function(f),
            Def::Const(c) | Def::Static(c) => {
                if let Some(&ty) = self.sigs.consts.get(c) {
                    self.expose(ty, true);
                }
                self.konst(c);
            }
            Def::Struct(s) | Def::Variant(s, _) => self.expose_struct(s, true),
            Def::Trait(t) => self.expose_trait(t),
            Def::TypeAlias(a) if self.aliases.insert(a) => {
                let alias = &self.items.type_aliases[a];
                self.written(alias.loc.module, &alias.ty);
                for param in &alias.generics.params {
                    if let Some((ty, _)) = &param.default {
                        self.written(alias.loc.module, ty);
                    }
                }
                for p in &alias.generics.predicates {
                    self.written(alias.loc.module, &p.ty);
                    self.path(alias.loc.module, &p.bound.path);
                }
            }
            _ => {}
        }
    }

    fn path(&mut self, module: ModuleId, path: &flux_hir::Path) {
        if let Some(q) = &path.qself {
            self.written(module, &q.ty);
            if let Some(trait_) = &q.trait_ {
                self.path(module, trait_);
            }
        }
        if let Ok(Resolved::Def(def)) = self.items.resolve(module, path, Ns::Types) {
            self.definition(def);
        }
        for args in path.args.iter().flatten() {
            self.arguments(module, args);
        }
    }

    fn arguments(&mut self, module: ModuleId, args: &flux_hir::GenericArgs) {
        for ty in &args.types {
            self.written(module, ty);
        }
        for binding in &args.bindings {
            self.written(module, &binding.ty);
            if let Some(args) = &binding.args {
                self.arguments(module, args);
            }
        }
    }

    fn written(&mut self, module: ModuleId, ty: &TypeRef) {
        match ty {
            TypeRef::Path(path) => self.path(module, path),
            TypeRef::Tuple(types) => {
                for ty in types {
                    self.written(module, ty);
                }
            }
            TypeRef::Ptr { pointee, .. }
            | TypeRef::Ref { pointee, .. }
            | TypeRef::Slice(pointee) => self.written(module, pointee),
            TypeRef::Array { elem, .. } => self.written(module, elem),
            TypeRef::FnPtr { params, ret, .. } => {
                for ty in params {
                    self.written(module, ty);
                }
                self.written(module, ret);
            }
            TypeRef::Dyn(object) => {
                for bound in &object.bounds {
                    self.path(module, &bound.path);
                }
            }
            TypeRef::ImplTrait(opaque) => {
                for bound in &opaque.bounds {
                    self.path(module, &bound.path);
                }
            }
            _ => {}
        }
    }

    fn trait_ref(&mut self, trait_ref: flux_ty::TraitRef) {
        self.expose_trait(trait_ref.trait_);
        for &ty in trait_ref.args {
            self.expose(ty, true);
        }
    }

    fn predicate(&mut self, bound: &flux_ty::Predicate) {
        self.expose(bound.self_ty, true);
        self.trait_ref(bound.trait_ref);
    }

    fn projection(&mut self, projection: &flux_ty::Projection) {
        self.expose(Ty::alias(projection.alias), true);
        self.expose(projection.ty, true);
    }

    fn interface_function(&mut self, f: FunctionId) {
        if let Some(sig) = self.sigs.fns.get(f) {
            for &ty in sig.params.iter().chain([&sig.ret]) {
                self.expose(ty, true);
            }
        }
        if let Some(bounds) = self.sigs.fn_predicates.get(f) {
            for bound in bounds {
                self.predicate(bound);
            }
        }
        if let Some(projections) = self.sigs.fn_projections.get(f) {
            for projection in projections {
                self.projection(projection);
            }
        }
        self.function(f, true);
    }

    fn expose(&mut self, ty: Ty, full: bool) {
        if !self.types.insert((ty, full)) {
            return;
        }
        match ty.kind() {
            TyKind::Adt(adt, _) => self.expose_struct(adt.strukt, full),
            TyKind::Dynamic(object) => self.expose_trait(object.trait_),
            TyKind::Alias(alias) => self.expose_trait(alias.trait_),
            TyKind::Opaque(opaque) => {
                let hidden = self
                    .sigs
                    .hidden
                    .get(&(opaque.function, opaque.index))
                    .copied();
                if let Some(bounds) = self
                    .sigs
                    .opaques
                    .get(opaque.function)
                    .and_then(|b| b.get(opaque.index as usize))
                {
                    for bound in &bounds.predicates {
                        self.trait_ref(bound.trait_ref);
                        if let Some(hidden) = hidden
                            && matches!(bound.self_ty.kind(), TyKind::Param(p) if p.index as usize == opaque.args.len())
                        {
                            for t in flux_solve::objects::supertraits_of(
                                self.items,
                                bound.trait_ref.trait_,
                            ) {
                                self.opaque_traits.entry(t).or_default().push(hidden);
                            }
                        }
                    }
                    for projection in &bounds.projections {
                        self.projection(projection);
                    }
                }
                if let Some(hidden) = hidden {
                    self.expose(hidden, false);
                }
            }
            TyKind::FnDef(def) => self.function(def.function, true),
            _ => {}
        }
        for ty in ty.children() {
            self.expose(ty, full);
        }
    }

    fn expose_struct(&mut self, s: StructId, full: bool) {
        // A genuinely private nominal type cannot be used downstream, even
        // when a public signature leaks it. Opaque hidden types use the
        // separate trait-only path below.
        if full
            && self.own(self.items.structs[s].loc.module)
            && self.items.structs[s].loc.vis != Visibility::Public
        {
            return;
        }
        let changed = if full {
            self.exposed.insert(s)
        } else {
            self.opaque.insert(s)
        };
        if !changed {
            return;
        }
        self.drop_struct(s);
        if !full {
            return;
        }
        if let Some(bounds) = self.sigs.struct_predicates.get(s) {
            for bound in bounds {
                self.predicate(bound);
            }
        }
        if let Some(projections) = self.sigs.struct_projections.get(s) {
            for projection in projections {
                self.projection(projection);
            }
        }
        let strukt = &self.items.structs[s];
        for param in &strukt.generics.params {
            if let Some((ty, _)) = &param.default {
                self.written(strukt.loc.module, ty);
            }
        }
        for (&(strukt, _), &function) in &self.items.ctor_fns {
            let data = &self.items.structs[s];
            if strukt == s
                && (data.is_enum() || data.fields.iter().all(|f| f.vis == Visibility::Public))
            {
                self.interface_function(function);
            }
        }
        let strukt = &self.items.structs[s];
        let mut fields = strukt.fields.iter().collect::<Vec<_>>();
        if let Some(variants) = &strukt.variants {
            fields = variants.iter().flat_map(|v| v.fields.iter()).collect();
        }
        if let Some(types) = self.sigs.structs.get(s) {
            for (&ty, field) in types.iter().zip(fields) {
                if strukt.is_enum() || field.vis == Visibility::Public {
                    self.expose(ty, true);
                }
            }
        }
    }

    fn expose_trait(&mut self, t: TraitId) {
        if !self.traits.insert(t) {
            return;
        }
        for &f in &self.items.traits[t].functions {
            self.interface_function(f);
        }
        for &c in &self.items.traits[t].consts {
            self.konst(c);
        }
        if let Some(sig) = self.sigs.traits.get(t) {
            for &sup in &sig.supertraits {
                self.trait_ref(sup);
            }
            for &ty in sig.defaults.iter().flatten() {
                self.expose(ty, true);
            }
            for &(_, bound) in &sig.type_bounds {
                self.trait_ref(bound);
            }
            for projection in sig.implied.iter().chain(sig.header_projections.iter()) {
                self.projection(projection);
            }
        }
    }

    fn drop_struct(&mut self, s: StructId) {
        if !self.dropped.insert(s) {
            return;
        }
        if let Some(types) = self.sigs.structs.get(s) {
            for &ty in *types {
                self.drop_type(ty);
            }
        }
    }

    fn drop_type(&mut self, ty: Ty) {
        match ty.kind() {
            TyKind::Adt(adt, args) => {
                if flux_solve::is_lang_struct(self.items, adt.strukt, "manually_drop") {
                    return;
                }
                self.drop_struct(adt.strukt);
                if let Some(imp) = flux_solve::traits::drop_impl(self.items, self.sigs, adt.strukt)
                {
                    let args = Ty::list(&self.implementation_args(imp, Ty::list(&[ty])));
                    for &f in &self.items.impls[imp].functions {
                        self.function_args(f, args, true);
                    }
                }
                if flux_solve::traits::needs_drop(self.items, self.sigs, &[], ty) {
                    for &arg in args {
                        self.drop_type(arg);
                    }
                }
            }
            TyKind::Tuple(types) => {
                for &ty in types {
                    self.drop_type(ty);
                }
            }
            TyKind::Array(elem, _) => self.drop_type(elem),
            TyKind::Closure(_, args) => {
                for &ty in flux_ty::ClosureArgs::split(args).upvar_types() {
                    self.drop_type(ty);
                }
            }
            TyKind::Opaque(opaque) => {
                if let Some(&ty) = self.sigs.hidden.get(&(opaque.function, opaque.index)) {
                    self.drop_type(ty);
                }
            }
            _ => {}
        }
    }

    fn parameters(items: &ItemTree, owner: ClosureOwner) -> flux_ty::GenericArgs {
        let names = match owner {
            ClosureOwner::Function(f) => flux_ty::generic_names(
                items,
                items.functions[f].owner,
                &items.functions[f].generics,
            ),
            ClosureOwner::Const(c) => {
                flux_ty::generic_names(items, items.consts[c].owner, &flux_hir::Generics::default())
            }
        };
        Ty::list(
            &names
                .into_iter()
                .enumerate()
                .map(|(i, name)| Ty::param(i as u32, name))
                .collect::<Vec<_>>(),
        )
    }

    fn enqueue(&mut self, owner: ClosureOwner, args: flux_ty::GenericArgs, runtime: bool) {
        // A symbolic invocation contributes its concrete callback contracts in
        // `call`, before this point. Inspect its parametric body once, rather
        // than constructing every producer/consumer adapter combination.
        // Closed invocations retain their precise instance selection.
        let (args, key) = if args.is_empty() || args.iter().any(|ty| ty.has_params()) {
            *self.parameter_contexts.entry(owner).or_insert_with(|| {
                let args = Self::parameters(self.items, owner);
                (args, template_key(args))
            })
        } else {
            (args, args)
        };
        // Recursive generic templates are legal before instantiation. Stop a
        // growing symbolic cycle; concrete mono still diagnoses invalid uses.
        if self
            .current
            .iter()
            .any(|&(old, previous)| old == owner && self.growth.grows(previous, args))
        {
            return;
        }
        // Equivalent parameter renamings describe the same symbolic body.
        // Keep original arguments in the work item for substitution and use
        // the canonical form only to deduplicate analysis contexts.
        let changed = match owner {
            ClosureOwner::Function(f) if runtime => self.runtime_functions.insert((f, key)),
            ClosureOwner::Function(f) => self.const_functions.insert((f, key)),
            ClosureOwner::Const(c) => self.constants.insert((c, key)),
        };
        if changed {
            self.work.push(Template {
                context: (owner, args),
                runtime,
                ancestors: self.current.clone(),
            });
        }
    }

    fn function(&mut self, f: FunctionId, runtime: bool) {
        self.function_args(f, &[], runtime);
    }

    fn function_args(&mut self, f: FunctionId, args: flux_ty::GenericArgs, runtime: bool) {
        if runtime
            && self
                .native_leaf
                .is_some_and(|leaf| leaf(flux_mir::mono::Instance { function: f, args }))
        {
            return;
        }
        if runtime && self.own(self.items.functions[f].loc.module) {
            self.functions.insert(f);
        }
        self.enqueue(ClosureOwner::Function(f), args, runtime);
    }

    fn konst(&mut self, c: ConstId) {
        self.konst_args(c, &[]);
    }

    fn konst_args(&mut self, c: ConstId, args: flux_ty::GenericArgs) {
        if self.own(self.items.consts[c].loc.module) && self.items.consts[c].is_static.is_some() {
            self.statics.insert(c);
        }
        self.enqueue(ClosureOwner::Const(c), args, false);
    }

    fn implementation_args(&self, imp: flux_hir::ImplId, wanted: flux_ty::GenericArgs) -> Vec<Ty> {
        let normalized: Vec<_> = wanted
            .iter()
            .map(|&ty| {
                let result = flux_solve::traits::normalize(self.items, self.sigs, &[], ty);
                if result.has_error() { ty } else { result }
            })
            .collect();
        let wanted = Ty::list(&normalized);
        let owner = &self.items.impls[imp].generics;
        let mut bindings = vec![None; owner.len()];
        if let (Some(&pattern), Some(&actual)) = (self.sigs.impls.get(imp), wanted.first()) {
            let _ = flux_solve::traits::match_ty(pattern, actual, &mut bindings);
        }
        if let Some(header) = self.sigs.impl_traits.get(imp) {
            for (&pattern, &actual) in header.args.iter().zip(wanted.iter().skip(1)) {
                let _ = flux_solve::traits::match_ty(pattern, actual, &mut bindings);
            }
        }
        owner
            .params
            .iter()
            .enumerate()
            .map(|(i, param)| bindings[i].unwrap_or_else(|| Ty::param(i as u32, param.name)))
            .collect()
    }

    fn constant_reference(&mut self, c: flux_ty::ConstInstance) {
        self.callback_contracts(ClosureOwner::Const(c.konst), c.args);
        self.konst_args(c.konst, c.args);
        if !c.args.iter().any(|ty| ty.has_params()) {
            let resolved = flux_solve::traits::resolve_const(self.items, self.sigs, c);
            self.konst_args(resolved.konst, resolved.args);
        } else if matches!(self.items.consts[c.konst].owner, Some(Owner::Trait(_))) {
            self.symbolic_constants
                .entry(c)
                .or_insert(self.current.clone());
            self.symbolic_constant(c);
        }
    }

    fn symbolic_constant(&mut self, c: flux_ty::ConstInstance) {
        let Some(Owner::Trait(t)) = self.items.consts[c.konst].owner else {
            return;
        };
        for &imp in self.items.trait_impls.get(&t).into_iter().flatten() {
            if let (Some(&self_ty), Some(&wanted)) = (self.sigs.impls.get(imp), c.args.first()) {
                if matches!(
                    wanted.kind(),
                    TyKind::Param(_) | TyKind::Alias(_) | TyKind::Opaque(_)
                ) {
                    // An unknown receiver can select this crate's native
                    // helpers. Foreign implementations are instantiated by
                    // the downstream concrete caller, rather than expanding
                    // every foreign adapter around an unknown parameter.
                    if !self.own(self.items.impls[imp].module) || !self.call_available(self_ty, t) {
                        continue;
                    }
                }
                if !self.template_matches(self_ty, wanted) {
                    continue;
                }
            }
            if !self.trait_arguments_match(imp, c.args) {
                continue;
            }
            for &target in &self.items.impls[imp].consts {
                if self.items.consts[target].name == self.items.consts[c.konst].name {
                    self.konst_args(target, Ty::list(&self.implementation_args(imp, c.args)));
                }
            }
        }
    }

    fn callback_contracts(&mut self, owner: ClosureOwner, args: flux_ty::GenericArgs) {
        // Declared requirements are immutable. Exposing more types can only
        // make a previously considered callback subject become available.
        if !self.callback_requests.insert((owner, args)) {
            return;
        }
        let bounds = match owner {
            ClosureOwner::Function(id) => {
                flux_solve::traits::predicates_of(self.items, self.sigs, id)
            }
            ClosureOwner::Const(id) => flux_solve::traits::owner_predicates(
                self.items,
                self.sigs,
                self.items.consts[id].owner,
            ),
        };
        let bounds: Vec<_> = bounds.into_iter().map(|bound| bound.subst(args)).collect();
        let mut pending = flux_solve::traits::elaborate(self.sigs, &bounds);
        while let Some(bound) = pending.pop() {
            if !self.callback_subject(bound.self_ty)
                && !bound
                    .trait_ref
                    .args
                    .iter()
                    .any(|&ty| self.callback_subject(ty))
            {
                continue;
            }
            let mut wanted = vec![bound.self_ty];
            wanted.extend_from_slice(bound.trait_ref.args);
            let wanted = Ty::list(&wanted);
            // A previous growth rejection also stays valid because contexts
            // only accumulate. Check both kinds of repeat before scanning.
            if !self
                .seen_callback_contexts
                .insert((bound.trait_ref.trait_, wanted))
            {
                continue;
            }
            // Embedding can skip nodes of the later type, but it cannot
            // replace a function or closure identity in the earlier type.
            // Only visit buckets whose anchor actually appears in this goal.
            let anchors = callback_anchors(wanted);
            let trait_ = bound.trait_ref.trait_;
            let context = self.growth.callback_context(wanted);
            if std::iter::once(None)
                .chain(anchors.iter().copied().map(Some))
                .filter_map(|anchor| self.callback_contexts.get(&(trait_, anchor)))
                .flatten()
                .any(|&old| self.growth.callback_grows(old, context))
            {
                continue;
            }
            let anchor = anchors.into_iter().min_by_key(|&anchor| {
                self.callback_contexts
                    .get(&(trait_, Some(anchor)))
                    .map_or(0, Vec::len)
            });
            self.callback_contexts
                .entry((trait_, anchor))
                .or_default()
                .push(context);
            self.expose_trait(bound.trait_ref.trait_);
            self.callback_bounds
                .entry(bound.trait_ref.trait_)
                .or_default()
                .push(bound);
            // A foreign blanket implementation can introduce callbacks absent
            // from the called function's written bounds. Follow its contract,
            // without instantiating its adapter body in this context.
            let implementations = self
                .items
                .trait_impls
                .get(&bound.trait_ref.trait_)
                .cloned()
                .unwrap_or_default();
            for imp in implementations {
                let Some(&self_ty) = self.sigs.impls.get(imp) else {
                    continue;
                };
                if !self.template_matches(self_ty, bound.self_ty)
                    || !self.trait_arguments_match(imp, wanted)
                {
                    continue;
                }
                if matches!(
                    bound.self_ty.kind(),
                    TyKind::Param(_) | TyKind::Alias(_) | TyKind::Opaque(_)
                ) && !self.own(self.items.impls[imp].module)
                {
                    continue;
                }
                let args = Ty::list(&self.implementation_args(imp, wanted));
                let requirements: Vec<_> = self
                    .sigs
                    .impl_predicates
                    .get(imp)
                    .into_iter()
                    .flatten()
                    .map(|bound| bound.subst(args))
                    .collect();
                pending.extend(flux_solve::traits::elaborate(self.sigs, &requirements));
                let outputs: Vec<_> = self
                    .sigs
                    .impl_types
                    .get(imp)
                    .into_iter()
                    .flatten()
                    .map(|&(_, ty)| ty.subst(args))
                    .collect();
                for output in outputs {
                    self.expose(output, true);
                }
            }
        }
    }

    fn call(&mut self, f: FunctionId, args: flux_ty::GenericArgs, runtime: bool) {
        self.callback_contracts(ClosureOwner::Function(f), args);
        if runtime && args.iter().any(|ty| ty.has_params()) {
            let effects = self
                .drop_parameters
                .get_or_init(|| FileDropParameters::collect(self.items, self.sigs, self.mir))
                .get(f)
                .cloned()
                .unwrap_or_default();
            for index in effects.owned {
                if let Some(&ty) = args.get(index as usize) {
                    self.drop_type(ty);
                }
            }
            let mut pending: Vec<_> = effects
                .projected
                .into_iter()
                .filter_map(|index| args.get(index as usize).copied())
                .collect();
            let mut seen = FxHashSet::default();
            while let Some(ty) = pending.pop() {
                if seen.insert(ty) {
                    self.drop_type(ty);
                    pending.extend(ty.children());
                }
            }
        }
        // Symbolic templates do not provide the concrete bounds required for
        // instance selection. Retain matching implementations conservatively.
        if args.iter().any(|ty| ty.has_params()) {
            self.function_args(f, args, runtime);
            if matches!(self.items.functions[f].owner, Some(Owner::Trait(_))) {
                self.symbolic_calls
                    .entry((f, args, runtime))
                    .or_insert(self.current.clone());
                self.symbolic_call(f, args, runtime);
            }
            return;
        }
        let resolved = flux_solve::traits::resolve_instance(
            self.items,
            self.sigs,
            Instance { function: f, args },
        );
        self.function_args(resolved.function, resolved.args, runtime);
    }

    fn symbolic_call(&mut self, f: FunctionId, args: flux_ty::GenericArgs, runtime: bool) {
        let Some(Owner::Trait(t)) = self.items.functions[f].owner else {
            return;
        };
        for &imp in self.items.trait_impls.get(&t).into_iter().flatten() {
            if let (Some(&self_ty), Some(&wanted)) = (self.sigs.impls.get(imp), args.first()) {
                if matches!(
                    wanted.kind(),
                    TyKind::Param(_) | TyKind::Alias(_) | TyKind::Opaque(_)
                ) {
                    // An unknown receiver can select this crate's native
                    // helpers. Foreign implementations are instantiated by
                    // the downstream concrete caller, rather than expanding
                    // every foreign adapter around an unknown parameter.
                    if !self.own(self.items.impls[imp].module) || !self.call_available(self_ty, t) {
                        continue;
                    }
                }
                if !self.template_matches(self_ty, wanted) {
                    continue;
                }
            }
            if !self.trait_arguments_match(imp, args) {
                continue;
            }
            for &target in &self.items.impls[imp].functions {
                if self.items.functions[target].name == self.items.functions[f].name {
                    let mut bindings = self.implementation_args(imp, args);
                    let header = self.sigs.impl_traits.get(imp).map_or(0, |t| t.args.len());
                    bindings.extend_from_slice(args.get(1 + header..).unwrap_or(&[]));
                    self.function_args(target, Ty::list(&bindings), runtime);
                }
            }
        }
    }

    fn trait_arguments_match(&self, imp: flux_hir::ImplId, wanted: flux_ty::GenericArgs) -> bool {
        self.sigs.impl_traits.get(imp).is_none_or(|header| {
            wanted.len() > header.args.len()
                && header
                    .args
                    .iter()
                    .zip(wanted.iter().skip(1))
                    .all(|(&left, &right)| self.template_matches(left, right))
        })
    }

    fn template_matches(&self, left: Ty, right: Ty) -> bool {
        fn erase_unresolved(ty: Ty, memo: &mut FxHashMap<Ty, Ty>) -> Ty {
            if let Some(&erased) = memo.get(&ty) {
                return erased;
            }
            let erased = match ty.kind() {
                TyKind::Alias(_) | TyKind::Opaque(_) | TyKind::Infer(_) => {
                    Ty::param(u32::MAX, flux_intern::Symbol::intern("_flib"))
                }
                _ => ty.map_children(|child| erase_unresolved(child, memo)),
            };
            memo.insert(ty, erased);
            erased
        }
        let canonical = |ty: Ty| {
            if let Some(&known) = self.normalized_templates.borrow().get(&ty) {
                return known;
            }
            let candidate = flux_solve::traits::normalize(self.items, self.sigs, &[], ty);
            let normalized = if candidate.has_error() { ty } else { candidate };
            let erased = erase_unresolved(normalized, &mut self.erased_templates.borrow_mut());
            self.normalized_templates.borrow_mut().insert(ty, erased);
            erased
        };
        flux_ty_ir::overlap(canonical(left), canonical(right))
    }

    fn callback_available(&self, imp: flux_hir::ImplId, self_ty: Ty, trait_: TraitId) -> bool {
        self.callback_bounds.get(&trait_).is_some_and(|bounds| {
            bounds.iter().any(|bound| {
                self.template_matches(self_ty, bound.self_ty)
                    && self.sigs.impl_traits.get(imp).is_some_and(|header| {
                        header.args.len() == bound.trait_ref.args.len()
                            && header
                                .args
                                .iter()
                                .zip(bound.trait_ref.args)
                                .all(|(&left, &right)| self.template_matches(left, right))
                    })
            })
        })
    }

    fn call_available(&self, ty: Ty, trait_: TraitId) -> bool {
        self.trait_available(ty, trait_)
    }

    fn trait_available(&self, ty: Ty, trait_: TraitId) -> bool {
        self.available(ty)
            || self
                .opaque_traits
                .get(&trait_)
                .is_some_and(|types| types.iter().any(|&hidden| flux_ty_ir::overlap(hidden, ty)))
    }

    fn callback_subject(&mut self, ty: Ty) -> bool {
        let exposed = self.exposed.len();
        if let Some(&seen) = self.callback_subjects.get(&ty)
            && (seen.is_none() || seen == Some(exposed))
        {
            return seen.is_some();
        }
        // Check availability at each nominal node. Walking the children
        // also covers the wrappers that `available` recursively checks.
        let subject = match ty.kind() {
            TyKind::Alias(_) | TyKind::Opaque(_) => true,
            TyKind::Adt(..) if !self.available(ty) => true,
            _ => ty.children().any(|child| self.callback_subject(child)),
        };
        // Exposing a local type can invalidate a positive answer. A type
        // with no such descendants remains available for the whole walk.
        self.callback_subjects
            .insert(ty, subject.then_some(exposed));
        subject
    }

    fn available(&self, ty: Ty) -> bool {
        match ty.kind() {
            TyKind::Adt(adt, _) => {
                !self.own(self.items.structs[adt.strukt].loc.module)
                    || self.exposed.contains(&adt.strukt)
            }
            TyKind::Tuple(types) => types.iter().all(|&ty| self.available(ty)),
            TyKind::Ref(_, ty)
            | TyKind::RawPtr(_, ty)
            | TyKind::Array(ty, _)
            | TyKind::Slice(ty) => self.available(ty),
            _ => true,
        }
    }

    fn body(&mut self, body: &'a Body, args: flux_ty::GenericArgs, runtime: bool) {
        let effects = Rc::clone(
            self.body_effects
                .entry(body)
                .or_insert_with(|| Rc::new(BodyEffects::collect(body))),
        );
        let items = self.items;
        let sigs = self.sigs;
        let symbolic = args.iter().any(|ty| ty.has_params());
        let subst = |ty: Ty| {
            if symbolic {
                ty.subst(args)
            } else {
                flux_solve::traits::instance_ty(items, sigs, ty, args)
            }
        };
        let list = |args: flux_ty::GenericArgs| {
            if args
                .iter()
                .all(|ty| !ty.has_params() && (symbolic || !ty.has_aliases_or_opaques()))
            {
                args
            } else {
                flux_ty_ir::ty::map_list(args, subst)
            }
        };
        let place_ty = |place: &Place| {
            let base = PlaceTy::from(subst(body.locals[place.local].ty));
            place
                .projection
                .iter()
                .fold(base, |ty, &elem| ty.project(elem, sigs))
                .ty
        };
        if runtime {
            let mut types: Vec<_> = effects
                .function_item_types(body)
                // Substitution and normalization can reveal a function item.
                .filter(|ty| {
                    ty.has_function_items()
                        || ty.has_params()
                        || (!symbolic && ty.has_aliases_or_opaques())
                })
                .map(subst)
                .collect();
            let mut seen = FxHashSet::default();
            while let Some(ty) = types.pop() {
                if !ty.has_function_items() || !seen.insert(ty) {
                    continue;
                }
                if let TyKind::FnDef(def) = ty.kind() {
                    self.call(def.function, def.args, true);
                }
                types.extend(ty.children());
            }
        }
        for (index, &c) in effects.constants.iter().enumerate() {
            // With no arguments, the checked inline constant is already closed.
            let constant_args = if args.is_empty() && index < effects.inline_constants {
                c.args
            } else {
                list(c.args)
            };
            self.constant_reference(flux_ty::ConstInstance {
                args: constant_args,
                ..c
            });
        }
        for operation in &effects.operations {
            match *operation {
                BodyEffect::Call(function, raw_args) => {
                    let call_args = list(raw_args);
                    self.call(function, call_args, runtime);
                    // The async helper's poll call only appears after specialization.
                    if items.functions[function].intrinsic
                        == Some(flux_hir::Intrinsic::CoroutineAwait)
                        && let Some(&future) = call_args.first()
                        && let Some(&trait_) = items
                            .lang_traits
                            .get(&flux_intern::Symbol::intern("future_trait"))
                        && let Some(poll) = items.traits[trait_]
                            .function(items, flux_intern::Symbol::intern("poll"))
                    {
                        self.call(poll, Ty::list(&[future]), runtime);
                    }
                }
                BodyEffect::Drop(place) if runtime => self.drop_type(place_ty(place)),
                BodyEffect::Unsize(op, to) if runtime => {
                    let from = match *op {
                        Operand::Copy(ref place) | Operand::Move(ref place) => place_ty(place),
                        Operand::Const(Constant::TyConst { value, ty }) => {
                            Constant::of_ty_const(subst(value), subst(ty)).ty()
                        }
                        Operand::Const(
                            c @ (Constant::FnItem(_)
                            | Constant::Promoted { .. }
                            | Constant::Inline { .. }
                            | Constant::Item { .. }
                            | Constant::ItemRef { .. }
                            | Constant::Fn { .. }),
                        ) => subst(c.ty()),
                        Operand::Const(c) => c.ty(),
                    };
                    let to = subst(to);
                    let concrete = super::pointee_of(from)
                        .or_else(|| flux_ty::shared_pointee(items, from))
                        .or_else(|| flux_ty::nonnull_pointee(items, from));
                    let object = super::pointee_of(to)
                        .or_else(|| flux_ty::shared_pointee(items, to))
                        .or_else(|| flux_ty::nonnull_pointee(items, to));
                    if let (Some(concrete), Some(object)) = (concrete, object) {
                        self.vtable(object, concrete);
                    }
                }
                BodyEffect::Pointer(function, ptr_args) => {
                    self.call(function, list(ptr_args), true)
                }
                BodyEffect::Drop(_) | BodyEffect::Unsize(..) | BodyEffect::Indirect(_) => {}
            }
        }
        for value in &body.promoted {
            if args.is_empty() {
                self.value(value);
            } else {
                self.value(&value.map_functions(&|instance| Instance {
                    args: list(instance.args),
                    ..instance
                }));
            }
        }
    }

    fn vtable(&mut self, object: Ty, concrete: Ty) {
        let (concrete, object) =
            flux_solve::object_unsize(self.sigs, concrete, object).unwrap_or((concrete, object));
        if !object.is_dyn() || concrete.is_dyn() {
            return;
        }
        self.drop_type(concrete);
        if object.has_params() || concrete.has_params() {
            if let TyKind::Dynamic(d) = object.kind() {
                for bound in flux_solve::traits::dyn_bounds(self.sigs, object, d) {
                    let mut args = vec![concrete];
                    args.extend_from_slice(bound.trait_ref.args);
                    let args = Ty::list(&args);
                    for &function in &self.items.traits[bound.trait_ref.trait_].functions {
                        self.call(function, args, true);
                    }
                }
            }
            return;
        }
        if let Some(instance) = flux_mir::vtable::drop_entry(self.items, self.sigs, concrete) {
            self.function_args(instance.function, instance.args, true);
        }
        let mut pending = vec![object];
        let mut seen = FxHashSet::default();
        while let Some(object) = pending.pop() {
            if !seen.insert(object) {
                continue;
            }
            for entry in flux_mir::vtable::entries(self.items, self.sigs, object, concrete) {
                match entry {
                    flux_mir::vtable::Entry::Method(instance) => {
                        self.function_args(instance.function, instance.args, true)
                    }
                    flux_mir::vtable::Entry::Super(object) => pending.push(object),
                    flux_mir::vtable::Entry::Null => {}
                }
            }
        }
    }

    fn value(&mut self, value: &Value) {
        for definition in definitions(value) {
            match definition {
                Definition::Function(instance) => self.call(instance.function, instance.args, true),
                Definition::Static(id) => self.konst(id),
                Definition::Vtable { object, concrete } => self.vtable(object, concrete),
            }
        }
    }

    fn discover(&mut self, mut prefetch: impl FnMut(&[Template])) {
        // Only this crate's functions and statics can become roots. Once
        // all of them are present, following more imported templates cannot
        // change the set. Concrete collection still checks each native leaf.
        let local_roots = self.native_leaf.map(|_| {
            let functions = self
                .items
                .functions
                .iter()
                .filter(|(_, f)| self.own(f.loc.module))
                .count();
            let statics = self
                .items
                .consts
                .iter()
                .filter(|(_, c)| c.is_static.is_some() && self.own(c.loc.module))
                .count();
            functions + statics
        });
        loop {
            while let Some(template) = self.work.pop() {
                if local_roots == Some(self.functions.len() + self.statics.len()) {
                    return;
                }
                prefetch(&self.work);
                let (owner, args) = template.context;
                self.current = template.ancestors;
                self.current.push(template.context);
                let mir = self.mir;
                let hir = self.hir;
                let sigs = self.sigs;
                match owner {
                    ClosureOwner::Function(f) => {
                        if let Ok(Some(body)) = mir.function_body(&hir.items, sigs, f) {
                            self.body(body, args, template.runtime);
                        }
                    }
                    ClosureOwner::Const(c) => {
                        if let Ok(Some(value)) =
                            mir.const_values.get_checked(c, args, &hir.items, sigs)
                        {
                            self.value(value);
                        } else if let Some(body) = mir.consts.get(c) {
                            self.body(body, args, false);
                        }
                    }
                }
                if let Some(bodies) = self.closure_bodies(owner) {
                    for body in bodies {
                        self.body(body, args, template.runtime);
                    }
                }
            }
            // Deferred dispatch keeps its original ancestry. Clearing it
            // would restart a growing generic cycle in every fixed-point round.
            let calls: Vec<_> = self
                .symbolic_calls
                .iter()
                .map(|(call, ancestors)| (*call, ancestors.clone()))
                .collect();
            for ((function, args, runtime), ancestors) in calls {
                self.current = ancestors;
                self.symbolic_call(function, args, runtime);
            }
            let constants: Vec<_> = self
                .symbolic_constants
                .iter()
                .map(|(constant, ancestors)| (*constant, ancestors.clone()))
                .collect();
            for (c, ancestors) in constants {
                self.current = ancestors;
                self.symbolic_constant(c);
            }
            self.current.clear();
            let before = (
                self.types.len(),
                self.exposed.len(),
                self.opaque.len(),
                self.dropped.len(),
                self.traits.len(),
            );
            for (id, imp) in self.items.impls.iter() {
                if !self.own(imp.module) {
                    continue;
                }
                let Some(&self_ty) = self.sigs.impls.get(id) else {
                    continue;
                };
                let drop = imp.trait_.is_some_and(|t| {
                    self.items.traits[t]
                        .lang
                        .is_some_and(|name| name.as_str() == "drop")
                });
                let drop_reachable = drop
                    && matches!(self_ty.kind(), TyKind::Adt(adt, _) if self.dropped.contains(&adt.strukt));
                if drop_reachable && self.drop_impls.insert(id) {
                    for &f in &imp.functions {
                        self.function(f, true);
                    }
                }
                let eligible = match imp.trait_ {
                    Some(t) => {
                        (self.trait_available(self_ty, t)
                            || self.callback_available(id, self_ty, t))
                            && (!self.own(self.items.traits[t].loc.module)
                                || self.traits.contains(&t))
                    }
                    None => {
                        matches!(self_ty.kind(), TyKind::Adt(adt, _) if self.exposed.contains(&adt.strukt))
                    }
                };
                if !eligible || !self.impls.insert(id) {
                    continue;
                }
                if let Some(bounds) = self.sigs.impl_predicates.get(id) {
                    for bound in bounds {
                        self.predicate(bound);
                    }
                }
                if let Some(projections) = self.sigs.impl_projections.get(id) {
                    for projection in projections {
                        self.projection(projection);
                    }
                }
                for &f in &imp.functions {
                    if imp.trait_.is_some() || self.items.functions[f].loc.vis == Visibility::Public
                    {
                        self.interface_function(f);
                    }
                }
                for &c in &imp.consts {
                    if imp.trait_.is_some() || self.items.consts[c].loc.vis == Visibility::Public {
                        if let Some(&ty) = self.sigs.consts.get(c) {
                            self.expose(ty, true);
                        }
                        self.konst(c);
                    }
                }
                if let Some(types) = self.sigs.impl_types.get(id) {
                    for &(_, ty) in types {
                        self.expose(ty, true);
                    }
                }
            }
            if self.work.is_empty()
                && before
                    == (
                        self.types.len(),
                        self.exposed.len(),
                        self.opaque.len(),
                        self.dropped.len(),
                        self.traits.len(),
                    )
            {
                break;
            }
        }
    }

    fn finish(mut self) -> Roots {
        if crate::workers::limit().get() > 1
            && std::env::var_os("FLUX_EXPERIMENT_PREFETCH_REACH_MIR").is_some()
        {
            let (items, sigs, mir) = (self.items, self.sigs, self.mir);
            std::thread::scope(|scope| {
                let mut steps = 0usize;
                let mut worker = None::<std::thread::ScopedJoinHandle<'_, ()>>;
                self.discover(|work| {
                    steps += 1;
                    if !steps.is_multiple_of(32)
                        || worker.as_ref().is_some_and(|worker| !worker.is_finished())
                    {
                        return;
                    }
                    if let Some(worker) = worker.take() {
                        worker.join().expect("queued MIR worker panicked");
                    }
                    let functions = work.iter().rev().skip(1).take(128).filter_map(|template| {
                        match template.context.0 {
                            ClosureOwner::Function(id) => Some(id),
                            ClosureOwner::Const(_) => None,
                        }
                    });
                    let groups = mir.deferred_functions.queued_groups(functions, 8);
                    if groups.len() >= 2 {
                        worker = std::thread::Builder::new()
                            .stack_size(8 * 1024 * 1024)
                            .spawn_scoped(scope, move || {
                                // Start with the farthest group so the walk
                                // can keep processing its current templates.
                                for id in groups.into_iter().rev() {
                                    let _ = mir.function_body(items, sigs, id);
                                }
                            })
                            .ok();
                    }
                });
                if let Some(worker) = worker {
                    worker.join().expect("queued MIR worker panicked");
                }
            });
        } else {
            self.discover(|_| {});
        }
        let mut functions: Vec<_> = self.functions.into_iter().collect();
        functions.sort_unstable();
        let mut statics: Vec<_> = self.statics.into_iter().collect();
        statics.sort_unstable();
        Roots { functions, statics }
    }
}

/// What an evaluated constant points to.
enum Definition {
    Function(Instance),
    Static(ConstId),
    Vtable { object: Ty, concrete: Ty },
}

fn definitions(value: &Value) -> Vec<Definition> {
    let mut found = Vec::new();
    let mut pending = vec![value];
    let mut allocations = FxHashSet::default();
    while let Some(value) = pending.pop() {
        match value {
            Value::Function(instance) => found.push(Definition::Function(*instance)),
            Value::Memory { bytes, .. } => {
                if allocations.insert((2, std::sync::Arc::as_ptr(bytes) as usize)) {
                    pending.extend(bytes.pointers().map(|(_, _, value)| value));
                }
            }
            Value::Static(c) | Value::StaticPart { id: c, .. } => {
                found.push(Definition::Static(*c));
            }
            Value::DynPointer {
                pointer,
                concrete,
                object,
                ..
            } => {
                found.push(Definition::Vtable {
                    object: *object,
                    concrete: *concrete,
                });
                if allocations.insert((0, std::sync::Arc::as_ptr(pointer) as usize)) {
                    pending.push(pointer);
                }
            }
            Value::Aggregate(fields) | Value::Variant { fields, .. } => {
                if allocations.insert((1, std::sync::Arc::as_ptr(fields) as *const Value as usize))
                {
                    pending.extend(fields.iter());
                }
            }
            Value::Ref(value)
            | Value::Union { value, .. }
            | Value::InteriorRef(value)
            | Value::PointerView { pointer: value, .. }
            | Value::PointerOffset { pointer: value, .. }
                if allocations.insert((0, std::sync::Arc::as_ptr(value) as usize)) =>
            {
                pending.push(value);
            }
            _ => {}
        }
    }
    found
}

/// Canonicalizes parameter names and indices without changing correlations,
/// concrete constructors, projections or callback lifetime binders.
fn template_key(args: flux_ty::GenericArgs) -> flux_ty::GenericArgs {
    fn visit(ty: Ty, memo: &mut FxHashMap<Ty, Ty>, next: &mut u32) -> Ty {
        if let Some(&known) = memo.get(&ty) {
            return known;
        }
        let result = if matches!(ty.kind(), TyKind::Param(_)) {
            let parameter = Ty::param(*next, flux_intern::Symbol::intern("_flib"));
            *next += 1;
            parameter
        } else {
            ty.map_children(|child| visit(child, memo, next))
        };
        memo.insert(ty, result);
        result
    }
    if !args.iter().any(|ty| ty.has_params()) {
        return args;
    }
    let mut memo = FxHashMap::default();
    let mut next = 0;
    Ty::list(
        &args
            .iter()
            .map(|&ty| visit(ty, &mut memo, &mut next))
            .collect::<Vec<_>>(),
    )
}

#[cfg(test)]
fn growing_args(previous: flux_ty::GenericArgs, next: flux_ty::GenericArgs) -> bool {
    GrowthCache::default().grows(previous, next)
}

#[derive(Default)]
struct GrowthCache {
    unknowns: FxHashMap<Ty, Ty>,
    arguments: FxHashMap<flux_ty::GenericArgs, flux_ty::GenericArgs>,
    embeddings: FxHashMap<(Ty, Ty), bool>,
    shapes: FxHashMap<Ty, TypeShape>,
}

#[derive(Clone, Copy)]
struct TypeShape {
    size: u32,
    heads: u64,
    tree: u64,
}

impl TypeShape {
    fn can_embed_in(self, other: Self) -> bool {
        self.size <= other.size
            && self.heads & !other.heads == 0
            && (self.size != other.size || self.size == u32::MAX || self.tree == other.tree)
    }
}

impl GrowthCache {
    fn callback_context(&mut self, args: flux_ty::GenericArgs) -> CallbackContext {
        let args = self.canonical(args);
        // A trait's callback arguments begin with its Self type.
        CallbackContext {
            args,
            receiver: self.shape(args[0]),
        }
    }

    fn callback_grows(&mut self, previous: CallbackContext, next: CallbackContext) -> bool {
        // Every argument must embed. A cached receiver shape can reject the
        // pair before looking up the shapes and embeddings of its arguments.
        previous.receiver.can_embed_in(next.receiver)
            && self.grows_canonical(previous.args, next.args)
    }

    fn canonical(&mut self, args: flux_ty::GenericArgs) -> flux_ty::GenericArgs {
        fn unknowns(ty: Ty, memo: &mut FxHashMap<Ty, Ty>) -> Ty {
            if let Some(&known) = memo.get(&ty) {
                return known;
            }
            let result = if matches!(ty.kind(), TyKind::Param(_)) {
                Ty::param(u32::MAX, flux_intern::Symbol::intern("_flib"))
            } else {
                ty.map_children(|child| unknowns(child, memo))
            };
            memo.insert(ty, result);
            result
        }
        self.arguments.entry(args).or_insert_with(|| {
            Ty::list(
                &args
                    .iter()
                    .map(|&ty| unknowns(ty, &mut self.unknowns))
                    .collect::<Vec<_>>(),
            )
        })
    }

    fn grows(&mut self, previous: flux_ty::GenericArgs, next: flux_ty::GenericArgs) -> bool {
        if previous.len() != next.len() {
            return false;
        }
        let previous = self.canonical(previous);
        let next = self.canonical(next);
        self.grows_canonical(previous, next)
    }

    fn grows_canonical(
        &mut self,
        previous: flux_ty::GenericArgs,
        next: flux_ty::GenericArgs,
    ) -> bool {
        // Changing equality relationships between parameters is not growth.
        previous.len() == next.len()
            && previous != next
            && previous.iter().zip(next).all(|(&left, &right)| {
                if left == right {
                    return true;
                }
                let left = self.shape(left);
                let right = self.shape(right);
                left.can_embed_in(right)
            })
            && previous
                .iter()
                .zip(next)
                .all(|(&left, &right)| embeds_cached(left, right, &mut self.embeddings))
    }

    fn shape(&mut self, ty: Ty) -> TypeShape {
        if let Some(&shape) = self.shapes.get(&ty) {
            return shape;
        }
        let kind = ty.kind();
        let mut head = FxHasher::default();
        std::mem::discriminant(&kind).hash(&mut head);
        match kind {
            TyKind::Adt(id, _) => id.strukt.hash(&mut head),
            TyKind::Closure(id, _) => id.hash(&mut head),
            TyKind::FnDef(def) => def.function.hash(&mut head),
            TyKind::Alias(alias) => alias.trait_.hash(&mut head),
            _ => {}
        }
        let head = head.finish();
        let mut tree = FxHasher::default();
        tree.write_u64(head);
        let mut shape = TypeShape {
            size: 1,
            heads: 1 << (head & 63),
            tree: 0,
        };
        for child in ty.children() {
            let child = self.shape(child);
            shape.size = shape.size.saturating_add(child.size);
            shape.heads |= child.heads;
            tree.write_u64(child.tree);
        }
        shape.tree = tree.finish();
        // Embedding preserves each matched head. Equally large trees
        // cannot skip a node, so their ordered shapes must also match.
        // Collisions can only pass more candidates to the exact comparison.
        self.shapes.insert(ty, shape);
        shape
    }
}

// Homeomorphic embedding detects growing template cycles without imposing a
// monomorphization limit on a library's uninstantiated generic interfaces.
#[cfg(test)]
fn embeds(previous: Ty, next: Ty) -> bool {
    embeds_cached(previous, next, &mut FxHashMap::default())
}
fn embeds_cached(previous: Ty, next: Ty, cache: &mut FxHashMap<(Ty, Ty), bool>) -> bool {
    fn visit(previous: Ty, next: Ty, cache: &mut FxHashMap<(Ty, Ty), bool>) -> bool {
        if previous == next {
            return true;
        }
        if let Some(&known) = cache.get(&(previous, next)) {
            return known;
        }
        let same_head = match (previous.kind(), next.kind()) {
            (TyKind::Tuple(a), TyKind::Tuple(b)) => a.len() == b.len(),
            (TyKind::Adt(a, _), TyKind::Adt(b, _)) => a.strukt == b.strukt,
            (TyKind::Ref(a, _), TyKind::Ref(b, _))
            | (TyKind::RawPtr(a, _), TyKind::RawPtr(b, _)) => a == b,
            (TyKind::Array(_, _), TyKind::Array(_, _)) | (TyKind::Slice(_), TyKind::Slice(_)) => {
                true
            }
            (TyKind::FnDef(a), TyKind::FnDef(b)) => a.function == b.function,
            (TyKind::Closure(a, _), TyKind::Closure(b, _)) => a == b,
            (TyKind::Alias(a), TyKind::Alias(b)) => a.trait_ == b.trait_ && a.name == b.name,
            (TyKind::Opaque(a), TyKind::Opaque(b)) => {
                a.function == b.function && a.index == b.index
            }
            (TyKind::Dynamic(a), TyKind::Dynamic(b)) => {
                a.trait_ == b.trait_
                    && a.auto_traits == b.auto_traits
                    && a.assoc_names == b.assoc_names
            }
            (TyKind::FnPtr(a), TyKind::FnPtr(b)) => {
                a.abi == b.abi
                    && a.is_variadic == b.is_variadic
                    && a.is_unsafe == b.is_unsafe
                    && a.inputs_output.len() == b.inputs_output.len()
                    // Captured types participate in the child embedding below.
                    // Comparing them here would hide growing callback cycles.
                    && a.regions.map(|r| (r.bound, r.free, r.inputs_output, r.types.len()))
                        == b.regions.map(|r| (r.bound, r.free, r.inputs_output, r.types.len()))
            }
            _ => false,
        };
        let right = next.children();
        let result = right.clone().any(|child| visit(previous, child, cache))
            || same_head && {
                let left = previous.children();
                left.clone().count() == right.clone().count()
                    && left.zip(right).all(|(a, b)| visit(a, b, cache))
            };
        cache.insert((previous, next), result);
        result
    }
    visit(previous, next, cache)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_root_key_tracks_calls_and_ignores_scalar_arithmetic() {
        let key_in = |mode, value: &str| {
            let text = format!(
                "pub fn answer(x: u32) -> u32 {{ {value} }}
                 fn helper(x: u32) -> u32 {{ x * 2 }}
                 fn double(x: u32) -> u32 {{ x * 3 }}"
            );
            let (_, _, hir) = flux_hir::lower_text("effect.rs", &text);
            assert!(hir.diagnostics.is_empty());
            let typed = flux_mir::check_file(&hir);
            assert!(typed.diagnostics.is_empty());
            let mir = flux_mir::build_file(&hir, &typed);
            assert!(mir.diagnostics.is_empty());
            let indices = flux_hir::flib::CrateIndices::collect(&hir.items, hir.items.main_crate());
            library_key(
                &mir,
                &super::super::LibraryReachability {
                    interface: [1; 32],
                    ordinals: None,
                    dependencies: b"exact dependencies",
                    indices: &indices,
                    reuse_collection: false,
                    retain_code: false,
                },
                mode,
                None,
                false,
            )
            .unwrap()
            .digest
        };
        let key = |value: &str| key_in((false, false), value);
        let baseline = key("x + 1");
        // A library that leaves instances out has other roots and leaves.
        assert_ne!(baseline, key_in((true, false), "x + 1"));
        assert_ne!(
            key_in((true, false), "x + 1"),
            key_in((true, true), "x + 1")
        );
        assert_eq!(baseline, key("x + 2"));
        assert_eq!(baseline, key("x + 1 + 2"));
        assert_ne!(key("helper(x)"), key("double(x)"));
    }

    #[test]
    fn callback_subject_rechecks_types_after_exposure() {
        let (_, _, hir) = flux_hir::lower_text("callback.rs", "struct Hidden;");
        let (id, strukt) = hir
            .items
            .structs
            .iter()
            .find(|(_, strukt)| strukt.name.as_str() == "Hidden")
            .unwrap();
        let sigs = Signatures::default();
        let mir = FileMir::default();
        let mut reach = Reach::new(&hir, &sigs, &mir, hir.items.main_crate());
        let mut ty = Ty::adt(id, strukt.name, &[]);
        for _ in 0..24 {
            ty = Ty::tuple(&[ty, ty]);
        }
        assert!(reach.callback_subject(ty));
        reach.exposed.insert(id);
        assert!(!reach.callback_subject(ty));
        assert!(!reach.callback_subject(ty));
    }

    #[test]
    fn callback_growth_keeps_anchors_through_nested_types() {
        let function = |id| {
            Ty::new(TyKind::FnDef(flux_ty::FnDefTy {
                function: FunctionId::from_raw(id),
                name: flux_intern::Symbol::intern("callback"),
                args: &[],
                owner_lifetimes: 0,
                early_lifetimes: 0,
                sig: flux_ty::FnSigTy::new(&[], Ty::UNIT, false),
            }))
        };
        let prior = Ty::list(&[function(1)]);
        let nested = Ty::list(&[Ty::tuple(&[function(1), function(1)])]);
        let unrelated = Ty::list(&[Ty::tuple(&[function(2)])]);
        assert!(growing_args(prior, nested));
        assert!(!growing_args(prior, unrelated));
        assert!(callback_anchors(prior) == callback_anchors(nested));
        assert!(callback_anchors(prior) != callback_anchors(unrelated));
    }

    #[test]
    fn callback_growth_checks_all_arguments_after_the_receiver_shape() {
        let before = Ty::param(0, flux_intern::Symbol::intern("T"));
        let after = Ty::param(3, flux_intern::Symbol::intern("U"));
        let nested = Ty::tuple(&[after]);
        let mut growth = GrowthCache::default();
        let original = growth.callback_context(Ty::list(&[before, Ty::BOOL]));
        let growing = growth.callback_context(Ty::list(&[nested, Ty::BOOL]));
        let incompatible = growth.callback_context(Ty::list(&[nested, Ty::UNIT]));
        let renamed = growth.callback_context(Ty::list(&[after, Ty::BOOL]));

        assert!(growth.callback_grows(original, growing));
        assert!(!growth.callback_grows(original, incompatible));
        assert!(!growth.callback_grows(original, renamed));
        assert!(!growth.callback_grows(growing, original));
    }

    #[test]
    fn equal_size_shapes_preserve_relaxed_embedding_heads() {
        // The exact comparison uses the declaration, even if the
        // type's diagnostic spelling differs.
        let declaration = StructId::from_raw(0);
        let original = Ty::adt(declaration, flux_intern::Symbol::intern("Original"), &[]);
        let alias = Ty::adt(declaration, flux_intern::Symbol::intern("Alias"), &[]);
        assert_ne!(original, alias);
        assert!(growing_args(Ty::list(&[original]), Ty::list(&[alias])));
        assert!(growing_args(
            Ty::list(&[original]),
            Ty::list(&[Ty::tuple(&[alias, Ty::BOOL])])
        ));
        // Array lengths still participate as children.
        assert!(!growing_args(
            Ty::list(&[Ty::array(Ty::UNIT, 1)]),
            Ty::list(&[Ty::array(Ty::UNIT, 2)])
        ));
    }

    #[test]
    fn shared_template_subtrees_are_compared_as_a_dag() {
        let parameter = Ty::param(0, flux_intern::Symbol::intern("T"));
        let mut repeated = parameter;
        for _ in 0..32 {
            repeated = Ty::tuple(&[repeated, repeated]);
        }
        assert!(growing_args(Ty::list(&[parameter]), Ty::list(&[repeated])));
    }
    #[test]
    fn template_keys_preserve_correlations_and_concrete_heads() {
        let parameter = |index, name| Ty::param(index, flux_intern::Symbol::intern(name));
        let (a, b) = (parameter(0, "Input"), parameter(1, "Output"));
        let (x, y) = (parameter(4, "I"), parameter(7, "O"));
        assert_eq!(
            template_key(Ty::list(&[a, b])),
            template_key(Ty::list(&[x, y]))
        );
        assert_ne!(
            template_key(Ty::list(&[a, a])),
            template_key(Ty::list(&[x, y]))
        );
        assert_ne!(
            template_key(Ty::list(&[a, b])),
            template_key(Ty::list(&[x, x]))
        );
        assert!(growing_args(
            Ty::list(&[a, b]),
            Ty::list(&[Ty::tuple(&[x]), y])
        ));
        assert!(!growing_args(Ty::list(&[a, a]), Ty::list(&[x, y])));
        assert!(!growing_args(
            Ty::list(&[Ty::int(flux_ty::IntTy::U32)]),
            Ty::list(&[Ty::int(flux_ty::IntTy::U64)])
        ));
        assert!(!growing_args(
            Ty::list(&[a]),
            Ty::list(&[Ty::int(flux_ty::IntTy::U32)])
        ));
    }
    #[test]
    fn growing_callback_captures_embed_without_erasing_their_binders() {
        let parameter = Ty::param(0, flux_intern::Symbol::intern("T"));
        let pointer = |input, bound| {
            let mut signature = flux_ty::FnSigTy::new(&[input], Ty::UNIT, false);
            signature.regions = Some(flux_ty::FnPtrRegions::intern(
                bound,
                0,
                &[vec![flux_ty::FnRegion::Type(0)], vec![]],
                &[input],
            ));
            Ty::new(TyKind::FnPtr(signature))
        };
        let original = pointer(parameter, 0);
        assert!(embeds(original, pointer(Ty::tuple(&[parameter]), 0)));
        assert!(!embeds(original, pointer(Ty::tuple(&[parameter]), 1)));
    }
}
