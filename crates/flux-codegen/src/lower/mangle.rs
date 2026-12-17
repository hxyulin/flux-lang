//! Symbol mangling, crate/query identities, ownership and small inline copies.

use super::*;

pub(super) fn content_symbol(domain: &str, bytes: &[u8]) -> String {
    let hash = crate::digest::symbol_hash(&crate::digest::digest(bytes));
    format!("__flux_{domain}_{hash}")
}

pub(super) fn data_key(items: &[DataItem], align: u32) -> Vec<u8> {
    let mut key = align.to_le_bytes().to_vec();
    for item in items {
        match item {
            DataItem::Bytes(bytes) => {
                key.push(0);
                key.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
                key.extend_from_slice(bytes);
            }
            DataItem::Int { ty, value } => {
                key.push(1);
                let width: u32 = match ty {
                    Type::I8 => 1,
                    Type::I16 => 2,
                    Type::I32 => 4,
                    Type::I64 => 8,
                    _ => unreachable!("integer data has an integer type"),
                };
                key.extend_from_slice(&width.to_le_bytes());
                key.extend_from_slice(&value.to_le_bytes());
            }
            DataItem::Zero(len) => {
                key.push(2);
                key.extend_from_slice(&len.to_le_bytes());
            }
            DataItem::Ptr { symbol, addend } => {
                key.push(3);
                key.extend_from_slice(&(symbol.len() as u64).to_le_bytes());
                key.extend_from_slice(symbol.as_bytes());
                key.extend_from_slice(&addend.to_le_bytes());
            }
            DataItem::RttiName { symbol } => {
                key.push(4);
                key.extend_from_slice(&(symbol.len() as u64).to_le_bytes());
                key.extend_from_slice(symbol.as_bytes());
            }
        }
    }
    key
}

pub(super) struct QuerySymbols {
    definitions: query_identity::DefinitionKeys,
    sources: FxHashSet<flux_hir::CrateId>,
}

impl QuerySymbols {
    pub(super) fn new(items: &flux_hir::ItemTree, compilation: Compilation<'_>) -> Self {
        use flux_hir::flib::{Encode, Encoder};
        let mut sources = FxHashSet::default();
        let namespaces: Vec<_> = items
            .crates
            .iter()
            .enumerate()
            .filter_map(|(index, data)| {
                let krate = flux_hir::CrateId(index as u32);
                let source = data.root.index() >= items.core.modules as usize
                    && !compilation.imported.contains(&krate)
                    && match compilation.kind {
                        OutputKind::Library(owner) => krate == owner,
                        OutputKind::Executable => true,
                        OutputKind::BuiltinSuite | OutputKind::DependencySpecializations => false,
                    };
                let mut namespace = Encoder::new();
                if source {
                    "flux-unit-source-v1".encode(&mut namespace).ok()?;
                    data.name.encode(&mut namespace).ok()?;
                    let root = &items.modules[data.root];
                    items
                        .files
                        .get(&root.file)?
                        .path
                        .encode(&mut namespace)
                        .ok()?;
                    format!("{:?}", data.edition).encode(&mut namespace).ok()?;
                    sources.insert(krate);
                } else {
                    // Imported type references retain exact artifact ownership even
                    // inside a source function's edit-stable instance identity.
                    "flux-unit-artifact-reference-v1"
                        .encode(&mut namespace)
                        .ok()?;
                    let (_, hash) = compilation
                        .crate_hashes
                        .iter()
                        .find(|(id, _)| *id == krate)?;
                    hash.as_slice().encode(&mut namespace).ok()?;
                }
                Some((krate, namespace.into_bytes()))
            })
            .collect();
        let namespaces: Vec<_> = namespaces
            .iter()
            .map(|(id, key)| (*id, key.as_slice()))
            .collect();
        Self {
            definitions: query_identity::DefinitionKeys::new(items, &namespaces),
            sources,
        }
    }

    pub(super) fn definition(
        &self,
        items: &flux_hir::ItemTree,
        kind: flux_hir::flib::IdKind,
        raw: u32,
    ) -> Option<&[u8]> {
        let module = match kind {
            flux_hir::flib::IdKind::Function if raw >= items.core.functions => {
                items
                    .functions
                    .get(flux_arena::Idx::from_raw(raw))?
                    .loc
                    .module
            }
            flux_hir::flib::IdKind::Const if raw >= items.core.consts => {
                items.consts.get(flux_arena::Idx::from_raw(raw))?.loc.module
            }
            _ => return None,
        };
        if self.sources.contains(&items.modules[module].krate) {
            self.definitions.key(kind, raw)
        } else {
            None
        }
    }
}

pub(super) struct FunctionSymbol {
    pub(super) name: String,
    pub(super) query_identity: bool,
    /// The mangled source path before the definition's identity component.
    instance_prefix: Option<usize>,
}

impl FunctionSymbol {
    pub(super) fn instance_path(&self) -> Option<&str> {
        self.instance_prefix
            .map(|end| &self.name[..end])
            .or_else(|| self.name.strip_suffix('E'))
    }
}

/// What decides the symbols of a module.
#[derive(Clone, Copy)]
pub(super) struct Naming<'a> {
    pub(super) known_instances: Option<&'a FxHashMap<Instance, String>>,
    pub(super) items: &'a flux_hir::ItemTree,
    pub(super) separate: bool,
    /// No other object names these symbols, so short keys suffice.
    pub(super) program: bool,
    pub(super) queries: Option<&'a QuerySymbols>,
    pub(super) query_all_instances: bool,
    /// Link type keys that every thread of this lowering can read.
    pub(super) type_keys: &'a TypeKeys,
}

/// The link key of each type, shared by the threads that name instances.
/// Most instances of a program take arguments built from the same types, so
/// a thread that hashes only what no thread has hashed does a fraction of the
/// work.
pub(super) struct TypeKeys {
    shards: [std::sync::Mutex<FxHashMap<Ty, [u8; 32]>>; 64],
}

impl Default for TypeKeys {
    fn default() -> Self {
        TypeKeys {
            shards: std::array::from_fn(|_| std::sync::Mutex::default()),
        }
    }
}

impl TypeKeys {
    fn shard(&self, ty: Ty) -> std::sync::MutexGuard<'_, FxHashMap<Ty, [u8; 32]>> {
        use std::hash::BuildHasher;
        let hash = rustc_hash::FxBuildHasher.hash_one(ty);
        // The map uses the low bits of the same hash for its buckets.
        let shard = (hash >> 57) as usize % self.shards.len();
        self.shards[shard].lock().unwrap_or_else(|e| e.into_inner())
    }

    fn get(&self, ty: Ty) -> Option<[u8; 32]> {
        self.shard(ty).get(&ty).copied()
    }

    fn insert(&self, ty: Ty, key: [u8; 32]) {
        self.shard(ty).insert(ty, key);
    }
}

pub(super) struct Symbols<'a> {
    pub(super) naming: Naming<'a>,
    functions: Vec<std::cell::OnceCell<FunctionSymbol>>,
    /// The keys of definitions, under the compilation's crate identities.
    pub(super) definitions: std::cell::RefCell<DefinitionKeys<'a>>,
    query_type_keys: std::cell::RefCell<FxHashMap<Ty, Vec<u8>>>,
    type_keys: std::cell::RefCell<FxHashMap<Ty, [u8; 32]>>,
    /// The symbol of each instance named so far.
    pub(super) instances: std::cell::RefCell<FxHashMap<Instance, String>>,
}

impl<'a> Symbols<'a> {
    pub(super) fn new(naming: Naming<'a>, definitions: DefinitionKeys<'a>) -> Self {
        Symbols {
            functions: (0..naming.items.functions.len())
                .map(|_| std::cell::OnceCell::new())
                .collect(),
            definitions: std::cell::RefCell::new(definitions),
            query_type_keys: std::cell::RefCell::default(),
            type_keys: std::cell::RefCell::default(),
            instances: std::cell::RefCell::default(),
            naming,
        }
    }

    pub(super) fn function(&self, id: FunctionId) -> &FunctionSymbol {
        self.functions[id.index()].get_or_init(|| self.make_function_symbol(id))
    }

    fn make_function_symbol(&self, id: FunctionId) -> FunctionSymbol {
        let items = self.naming.items;
        let f = &items.functions[id];
        let mut query_identity = false;
        let mut instance_prefix = None;
        let name = if f.is_extern || f.link_name.is_some() {
            f.link_name.unwrap_or(f.name).to_string()
        } else {
            // The function's path: its crate, its modules, and its
            // type for an associated function, `krate::m::S::new`,
            // where `S` is in `m` wherever the `impl` block is.
            let target = items.impl_of(id).and_then(|i| items.impls[i].target);
            let module = match target {
                Some(ImplTarget::Struct(s)) => items.structs[s].loc.module,
                _ => f.loc.module,
            };
            let mut path = Vec::new();
            let mut m = Some(module);
            while let Some(id) = m {
                path.push(items.modules[id].name.as_str());
                m = items.modules[id].parent;
            }
            path.reverse();
            match (target, f.owner) {
                (Some(ImplTarget::Struct(s)), _) => path.push(items.structs[s].name.as_str()),
                (Some(ImplTarget::Primitive(name)), _) => path.push(name.as_str()),
                (Some(ImplTarget::Object(t)), _) => path.push(items.traits[t].name.as_str()),
                (None, Some(Owner::Trait(t))) => path.push(items.traits[t].name.as_str()),
                (None, Some(Owner::Impl(imp))) => {
                    if let Some(t) = items.impls[imp].trait_ {
                        path.push(items.traits[t].name.as_str());
                    }
                }
                (None, None) => {}
            }
            if let Some((strukt, _)) = f.ctor
                && items.structs[strukt].is_enum()
            {
                path.push(items.structs[strukt].name.as_str());
            }
            path.push(f.name.as_str());
            // An impl may live in a different crate from its target.
            // Separate objects use the definition owner's crate identity;
            // the whole-program path retains its process-local suffix.
            let mut name = mangle(&path);
            if self.naming.separate || id.index() >= items.core.functions as usize {
                let identity = if self.naming.separate {
                    instance_prefix = Some(name.len() - 1);
                    if let Some(key) = self.naming.queries.and_then(|queries| {
                        queries.definition(items, flux_hir::flib::IdKind::Function, id.into_raw())
                    }) {
                        query_identity = true;
                        content_symbol("query_definition", key)
                    } else {
                        definition_symbol(
                            &mut self.definitions.borrow_mut(),
                            flux_hir::flib::IdKind::Function,
                            id.into_raw(),
                        )
                    }
                } else {
                    format!("__flux_f{}", id.index())
                };
                name.pop();
                push_mangled_segment(&mut name, &identity);
                name.push('E');
            }
            name
        };
        FunctionSymbol {
            name,
            query_identity,
            instance_prefix,
        }
    }
}

pub(super) fn definition_symbol(
    definitions: &mut DefinitionKeys<'_>,
    kind: flux_hir::flib::IdKind,
    raw: u32,
) -> String {
    let key = definitions
        .key(kind, raw)
        .expect("code generation uses valid definition identities");
    content_symbol("definition", key)
}

pub(super) fn generic_instance(items: &flux_hir::ItemTree, instance: Instance) -> bool {
    let function = &items.functions[instance.function];
    !instance.args.is_empty()
        || !function.generics.is_empty()
        || matches!(function.owner, Some(Owner::Trait(_)))
        || items
            .owner_generics(function.owner)
            .is_some_and(|g| !g.is_empty())
}

/// Whether an optimized object may copy the body of `instance`, of another
/// crate, even if it calls other functions. As in rustc, that is true of
/// `core`, generic functions, derived methods and `#[inline]` functions.
fn inline_body_requested(items: &flux_hir::ItemTree, instance: Instance) -> bool {
    let function = &items.functions[instance.function];
    instance.function.index() < items.core.functions as usize
        || !instance.args.is_empty()
        || function.derived.is_some()
        || matches!(
            function.inline,
            Some(flux_hir::InlineHint::Hint | flux_hir::InlineHint::Always)
        )
}

// An empty #[cold] function marks a branch without work to keep out of line.
pub(super) fn empty_cold_marker(info: &flux_hir::Function, body: &Body) -> bool {
    info.inline == Some(flux_hir::InlineHint::Always)
        && body.param_count == 0
        && body.locals[Body::RETURN].ty == Ty::UNIT
        && body.blocks.len() == 1
        && body.blocks.values().all(|block| {
            matches!(block.terminator.kind, TerminatorKind::Return)
                && block.statements.iter().all(|statement| {
                    matches!(
                        &statement.kind,
                        StatementKind::Assign(place, Rvalue::Use(Operand::Const(Constant::Unit)))
                            if place.local == Body::RETURN && place.projection.is_empty()
                    )
                })
        })
}

// The final executable can select a process-wide allocator or a core panic
// handler, including one supplied by a dependency object.
pub(super) fn runtime_fallback(items: &flux_hir::ItemTree, function: &flux_hir::Function) -> bool {
    function.link_name.is_some_and(|name| {
        name.as_str() == "__flux_dispatch_panic" || name.as_str().starts_with("__flux_global_")
    }) && function.name.as_str().starts_with("__default_")
        && items.is_core(function.loc.module)
}

/// Whether an object may hold several copies of the assembly in `template`: it
/// defines no label and uses no directive.
fn can_repeat(template: &[flux_hir::AsmTemplatePiece]) -> bool {
    let mut text = String::new();
    for piece in template {
        match piece {
            flux_hir::AsmTemplatePiece::Text(piece) => text.push_str(piece.as_str()),
            flux_hir::AsmTemplatePiece::Operand { .. } => text.push('x'),
        }
    }
    text.split(['\n', ';'])
        .all(|line| !line.contains(':') && !line.trim_start().starts_with('.'))
}

/// Limit imported bodies to small callable Rust functions with ordinary linkage.
pub(super) fn small_import_body(
    items: &flux_hir::ItemTree,
    sigs: &flux_ty::Signatures,
    instance: Instance,
    body: &Body,
    args: &[Ty],
    target: Target,
) -> bool {
    let info = &items.functions[instance.function];
    // A function that did not ask for it is worth a copy only where its body
    // is about as small as the call.
    let (blocks, locals, statements) = if inline_body_requested(items, instance) {
        (128, 256, 1024)
    } else {
        (20, 256, 20)
    };
    if info.is_extern
        || info.abi.is_c()
        || info.intrinsic.is_some()
        || info.link_name.is_some()
        || info.link_section.is_some()
        // NEON is a baseline feature for native AArch64 Darwin. Other
        // feature-dependent bodies must keep their original call boundary.
        || info.target_features.as_deref().is_some_and(|features| {
            !is_apple(target) || features.iter().any(|feature| feature.as_str() != "neon")
        })
        || info.inline == Some(flux_hir::InlineHint::Never)
        || (info.inline.is_none() && body.locals[Body::RETURN].ty == Ty::NEVER)
        || (info.cold && !empty_cold_marker(info, body))
        || body.locals.len() > locals
    {
        return false;
    }
    // Calls that only pass an unwind on to the caller need no landing pad,
    // so `panic=unwind` builds copy them as abort builds do. The cleanup
    // blocks that such a body never enters do not count toward its size.
    let Some(straight) = super::unwind::passes_unwinds_on(items, sigs, body, args) else {
        return false;
    };
    let kept = || {
        body.blocks
            .iter()
            .filter(|(block, _)| straight.keeps(*block))
            .map(|(_, data)| data)
    };
    // A generic body drops what it does not return: `min` the greater value,
    // `unwrap_or` the default. Without drop glue, that only continues.
    let continues = |terminator: &TerminatorKind| match terminator {
        TerminatorKind::Goto(_) => true,
        TerminatorKind::Drop { place, .. } => {
            let ty = body.place_ty(place, sigs).subst(args);
            !flux_solve::traits::needs_drop(items, sigs, &[], ty)
        }
        _ => false,
    };
    // An empty block that only jumps, as `match` arms leave, costs nothing.
    kept()
        .filter(|block| !block.statements.is_empty() || !continues(&block.terminator.kind))
        .count()
        <= blocks
        && kept().map(|block| block.statements.len()).sum::<usize>() <= statements
        && kept().all(|block| {
            block
                .statements
                .iter()
                .all(|statement| match &statement.kind {
                    StatementKind::Assign(
                        _,
                        Rvalue::InlineAsm {
                            template, options, ..
                        },
                    ) => {
                        options.nomem && !options.noreturn && !options.naked && can_repeat(template)
                    }
                    _ => true,
                })
                && matches!(
                    block.terminator.kind,
                    TerminatorKind::Goto(_)
                        | TerminatorKind::Return
                        | TerminatorKind::SwitchInt { .. }
                        | TerminatorKind::Call { .. }
                        | TerminatorKind::CallIndirect { .. }
                        | TerminatorKind::Assert { .. }
                        | TerminatorKind::Drop { .. }
                        | TerminatorKind::Unreachable
                )
        })
}

/// Admit generic built-ins before substitution when they just forward a
/// pointer operation to an intrinsic. Full lowering still uses the actual
/// instance's layout and ABI.
pub(super) fn pointer_intrinsic_wrapper(items: &flux_hir::ItemTree, body: &Body) -> bool {
    use flux_hir::Intrinsic::{PtrAdd, RawSliceLen};

    if body.blocks.len() > 4 || body.locals.len() > 10 {
        return false;
    }
    let mut intrinsic = None;
    for block in body.blocks.values() {
        match block.terminator.kind {
            TerminatorKind::Goto(_) | TerminatorKind::Return => {}
            TerminatorKind::Call { func, .. }
                if intrinsic.is_none()
                    && matches!(items.functions[func].intrinsic, Some(PtrAdd | RawSliceLen)) =>
            {
                intrinsic = items.functions[func].intrinsic;
            }
            _ => return false,
        }
    }
    intrinsic.is_some()
}

pub(super) fn build_inline_copy(ctx: &mut Ctx<'_>, instance: Instance) -> (String, Function) {
    let body = flux_mir::mono::body_of(ctx.hir, &ctx.typed.sigs, ctx.mir, instance);
    let body = ctx.flat_comparison(instance, body);
    let mut function = ctx.function(instance, &body, false);
    let original = function.name.clone();
    function.name = format!("__flux_small_body_copy_{original}");
    function.local = true;
    function.weak_odr = false;
    function.hidden = false;
    if function.layout_insts().take(129).count() <= 128 || function.attrs.alwaysinline {
        function.attrs.alwaysinline = true;
    } else {
        function.attrs.inlinehint = true;
    }
    function.attrs.noinline = false;
    (original, function)
}

// Start with direct calls from emitted bodies and follow the imported copies
// they need. Most eligible instances are never called by this object.
pub(super) fn used_inline_copies(
    ctx: &mut Ctx<'_>,
    roots: &[Function],
    candidates: &[Instance],
) -> Vec<(String, Function)> {
    let eligible: FxHashMap<_, _> = candidates
        .iter()
        .copied()
        .enumerate()
        .map(|(index, instance)| (instance, index))
        .collect();
    let mut scheduled = vec![false; candidates.len()];
    let mut pending = Vec::new();

    let discover = |function: &Function,
                    ctx: &Ctx<'_>,
                    scheduled: &mut [bool],
                    pending: &mut Vec<usize>| {
        let refs = ctx
            .inline_refs
            .as_ref()
            .expect("on-demand copies record call identities");
        for (_, inst) in function.layout_insts() {
            let (keel_ir::InstData::Call { func, .. } | keel_ir::InstData::Invoke { func, .. }) =
                function.inst_data(inst)
            else {
                continue;
            };
            if let Some(instance) = refs.get(function.callee(*func).name.as_str())
                && let Some(&index) = eligible.get(instance)
                && !scheduled[index]
            {
                scheduled[index] = true;
                pending.push(index);
            }
        }
    };
    for function in roots.iter().chain(&ctx.generated_functions) {
        discover(function, ctx, &mut scheduled, &mut pending);
    }
    let mut next = 0;
    let mut copies = Vec::new();
    while next < pending.len() {
        let index = pending[next];
        next += 1;
        let generated = ctx.generated_functions.len();
        let copy = build_inline_copy(ctx, candidates[index]);
        discover(&copy.1, ctx, &mut scheduled, &mut pending);
        for function in &ctx.generated_functions[generated..] {
            discover(function, ctx, &mut scheduled, &mut pending);
        }
        copies.push((index, copy));
    }
    copies.sort_unstable_by_key(|&(index, _)| index);
    copies.into_iter().map(|(_, copy)| copy).collect()
}

pub(super) fn redirect_small_import_calls(module: &mut Module, copies: Vec<(String, Function)>) {
    let mut names = FxHashMap::default();
    for (original, function) in copies {
        names.insert(original, (function.name.clone(), function.sig.clone()));
        module.functions.push(function);
    }
    // Only direct calls use the private copy. Taking the function's address
    // still refers to the original definition.
    for function in &mut module.functions {
        let sites: Vec<_> =
            function
                .layout_insts()
                .filter_map(|(_, inst)| {
                    let (keel_ir::InstData::Call { func, .. }
                    | keel_ir::InstData::Invoke { func, .. }) = function.inst_data(inst)
                    else {
                        return None;
                    };
                    let decl = function.callee(*func);
                    let (name, sig) = names.get(&decl.name)?;
                    (&decl.sig == sig).then_some((inst, name, sig))
                })
                .collect();
        for (inst, name, sig) in sites {
            let callee = function.import_function(name, sig.clone());
            if let keel_ir::InstData::Call { func, .. } | keel_ir::InstData::Invoke { func, .. } =
                function.inst_data_mut(inst)
            {
                *func = callee;
            }
        }
    }
}

pub(super) fn owns_instance(
    items: &flux_hir::ItemTree,
    instance: Instance,
    compilation: Compilation<'_>,
) -> bool {
    let owner = items.modules[items.functions[instance.function].loc.module].krate;
    match compilation.kind {
        OutputKind::Library(krate) => {
            instance.function.index() >= items.core.functions as usize
                && (owner == krate || generic_instance(items, instance))
        }
        OutputKind::Executable | OutputKind::DependencySpecializations => {
            generic_instance(items, instance)
                || (!compilation.imported.contains(&owner)
                    && (!compilation.builtin_object
                        || instance.function.index() >= items.core.functions as usize))
        }
        OutputKind::BuiltinSuite => instance.function.index() < items.core.functions as usize,
    }
}

pub(super) fn link_section(
    section: Option<flux_intern::Symbol>,
) -> Result<Option<keel_ir::section::SectionName>, &'static str> {
    section
        .map(|section| {
            let name = section.as_str();
            let name = if name == "__DATA,__mod_init_func,mod_init_funcs" {
                "__DATA,__mod_init_func"
            } else {
                name
            };
            keel_ir::section::SectionName::new(name)
        })
        .transpose()
}

pub(super) fn owns_static(
    items: &flux_hir::ItemTree,
    id: flux_hir::ConstId,
    compilation: Compilation<'_>,
) -> bool {
    let owner = items.modules[items.consts[id].loc.module].krate;
    match compilation.kind {
        OutputKind::Library(krate) => owner == krate,
        OutputKind::Executable => {
            !compilation.imported.contains(&owner)
                && (!compilation.builtin_object || id.index() >= items.core.consts as usize)
        }
        OutputKind::BuiltinSuite => id.index() < items.core.consts as usize,
        OutputKind::DependencySpecializations => false,
    }
}

/// Starts the hash of an instance that names a closure. The function or
/// constant with the closure's body decides the first characters, so that the
/// instances around one body can share a backend unit: a new closure there
/// renames those of the closures after it.
pub(crate) const CLOSURE_TAG: char = 'k';
const CLOSURE_OWNER_BYTES: usize = 5;
/// The characters of `CLOSURE_OWNER_BYTES` in base32.
pub(crate) const CLOSURE_OWNER_CHARS: usize = 8;

/// The symbol of `instance`, disambiguating generic arguments and impls.
/// Separate objects hash stable identities. Private whole-program instances
/// use an ordinal from this module's instance table.
pub(super) fn instance_symbol(hir: &Hir, symbols: &Symbols<'_>, instance: Instance) -> String {
    if let Some(name) = symbols
        .naming
        .known_instances
        .and_then(|names| names.get(&instance))
    {
        return name.clone();
    }
    if let Some(symbol) = symbols.instances.borrow().get(&instance) {
        return symbol.clone();
    }
    let symbol = instance_symbol_uncached(hir, symbols, instance);
    (symbols.instances.borrow_mut()).insert(instance, symbol.clone());
    symbol
}

fn instance_symbol_uncached(hir: &Hir, symbols: &Symbols<'_>, instance: Instance) -> String {
    let function_symbol = symbols.function(instance.function);
    let base = &function_symbol.name;
    let items = &hir.items;
    // A trait's blocks for different types each have its methods.
    let block = items.impl_of(instance.function).filter(|&owner| {
        let imp = &items.impls[owner];
        match imp.target {
            Some(ImplTarget::Struct(s)) => !items.structs[s].generics.is_empty(),
            Some(ImplTarget::Object(_)) => true,
            _ => imp.trait_ref.is_some(),
        }
    });
    if instance.args.is_empty() && block.is_none() {
        return base.clone();
    }
    if !symbols.naming.separate {
        // Private whole-program instances only need distinct names within this
        // module. Avoid encoding and hashing their complete type identities.
        let suffix = format!("__flux_instance{}", symbols.instances.borrow().len());
        return format!("{}{}{suffix}E", &base[..base.len() - 1], suffix.len());
    }
    // The encoding uses stable item identities in separate objects.
    let mut key = Vec::new();
    let mut feed = |bytes: &[u8]| key.extend_from_slice(bytes);
    feed(base.as_bytes());
    for &arg in instance.args {
        if symbols.naming.query_all_instances || function_symbol.query_identity {
            encode_query_type(arg, symbols, &mut feed);
        } else {
            // Imported and built-in instances must retain exactly the names
            // expected by their separately compiled objects.
            encode_type(arg, symbols, &mut feed);
        }
    }
    let digest = crate::digest::digest(&key);
    let digest = &digest[..if symbols.naming.program { 16 } else { 32 }];
    let mut hash = crate::digest::symbol_hash(digest);
    let mut tag = 'h';
    if let Some(owner) = instance.args.iter().find_map(|ty| ty.closure_owner()) {
        use flux_hir::flib::IdKind;
        let mut definitions = symbols.definitions.borrow_mut();
        let owner = match owner {
            flux_ty::ClosureOwner::Function(f) => definitions.key(IdKind::Function, f.into_raw()),
            flux_ty::ClosureOwner::Const(c) => definitions.key(IdKind::Const, c.into_raw()),
        };
        let owner = crate::digest::digest(owner.expect("resolved closure owner"));
        let owner = crate::digest::symbol_hash(&owner[..CLOSURE_OWNER_BYTES]);
        hash.replace_range(..owner.len(), &owner);
        tag = CLOSURE_TAG;
    }
    // The instance hash already includes the definition's full identity.
    let path = function_symbol
        .instance_path()
        .unwrap_or_else(|| &base[..base.len() - 1]);
    format!("{path}{}{tag}{hash}E", hash.len() + 1)
}

pub(super) fn encode_type(ty: Ty, symbols: &Symbols<'_>, feed: &mut impl FnMut(&[u8])) {
    let mut keys = symbols.type_keys.borrow_mut();
    if !keys.contains_key(&ty) {
        cache_link_types(ty, symbols, &mut keys);
    }
    feed(&keys[&ty]);
}

/// Linker names only. Hash each shared subtree of nested generic arguments
/// once. Each constructor has a distinct tag followed by its own fields and
/// the fixed-width child digests in declaration order. Use an explicit stack
/// since a type can be deep even when its outer signature is small.
pub(super) fn cache_link_types(
    root: Ty,
    symbols: &Symbols<'_>,
    keys: &mut FxHashMap<Ty, [u8; 32]>,
) {
    let mut pending: Vec<(Ty, Option<Vec<u8>>)> = vec![(root, None)];
    while let Some((ty, header)) = pending.pop() {
        let shared = symbols.naming.type_keys;
        if let Some(mut bytes) = header {
            for child in ty.children() {
                bytes.extend_from_slice(&keys[&child]);
            }
            let key = crate::digest::digest(&bytes);
            shared.insert(ty, key);
            keys.insert(ty, key);
            continue;
        }
        if keys.contains_key(&ty) {
            continue;
        }
        if let Some(key) = shared.get(ty) {
            keys.insert(ty, key);
            continue;
        }
        let header = match ty.kind() {
            TyKind::Adt(adt, _) => {
                let mut definitions = symbols.definitions.borrow_mut();
                let id = definitions
                    .key(flux_hir::flib::IdKind::Struct, adt.strukt.into_raw())
                    .expect("resolved ADT definition");
                let name = adt.name.as_str().as_bytes();
                let mut bytes = vec![1];
                bytes.extend_from_slice(&crate::digest::digest(id));
                bytes.extend_from_slice(&(name.len() as u64).to_le_bytes());
                bytes.extend_from_slice(name);
                bytes
            }
            TyKind::Tuple(_) => vec![2],
            TyKind::Ref(m, _) => vec![3, m as u8],
            TyKind::RawPtr(m, _) => vec![4, m as u8],
            TyKind::Array(..) => vec![5],
            TyKind::Slice(_) => vec![6],
            _ => {
                // The canonical encoding starts with "flux-type-id" and
                // handles closures, function signatures, constants and the
                // stable ordering of trait bounds.
                let bytes = symbols
                    .definitions
                    .borrow_mut()
                    .stable_key(ty)
                    .expect("code generation uses fully resolved types");
                let key = crate::digest::digest(&bytes);
                shared.insert(ty, key);
                keys.insert(ty, key);
                continue;
            }
        };
        pending.push((ty, Some(header)));
        pending.extend(ty.children().map(|child| (child, None)));
    }
}

fn encode_query_type(ty: Ty, symbols: &Symbols<'_>, feed: &mut impl FnMut(&[u8])) {
    let mut keys = symbols.query_type_keys.borrow_mut();
    let key = keys.entry(ty).or_insert_with(|| {
        symbols
            .naming
            .queries
            .as_ref()
            .and_then(|queries| queries.definitions.type_key(ty))
            .unwrap_or_else(|| {
                let artifact = symbols
                    .definitions
                    .borrow_mut()
                    .stable_key(ty)
                    .expect("code generation uses fully resolved types");
                let mut key = b"flux-unit-artifact-type-fallback-v1".to_vec();
                key.extend_from_slice(&(artifact.len() as u64).to_le_bytes());
                key.extend_from_slice(&artifact);
                key
            })
    });
    feed(key);
}

/// A legacy-style mangled name, `_ZN<len>crate<len>nameE` (with the
/// type's name between for an associated function), which
/// demanglers show as `crate::name`.
pub(super) fn mangle(path: &[&str]) -> String {
    let mut symbol = "_ZN".to_owned();
    for segment in path {
        push_mangled_segment(&mut symbol, segment);
    }
    symbol.push('E');
    symbol
}

/// The segments of a name that [`mangle`] made, or of one that starts so.
pub(super) fn segments(symbol: &str) -> impl Iterator<Item = &str> {
    let mut rest = symbol.strip_prefix("_ZN").unwrap_or_default();
    std::iter::from_fn(move || {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let end = digits + rest[..digits].parse::<usize>().ok()?;
        let segment = rest.get(digits..end)?;
        rest = &rest[end..];
        Some(segment)
    })
}

fn push_mangled_segment(symbol: &mut String, segment: &str) {
    use std::fmt::Write;
    write!(symbol, "{}{segment}", segment.len()).expect("writing to a string succeeds");
}
