//! Splits a whole program into units that compile, and cache, on their own.
//!
//! A unit's key covers everything the unit contains, so it can be computed
//! without building the unit. Placement depends on symbol names and on who
//! refers to whom, so a change in one function body leaves other units alone.

use std::hash::Hash;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};

use keel_ir::{
    DataItem, DataObject, FuncDecl, Function, FunctionAttrs, Module, OptimizationOption, Signature,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::CallHints;
use crate::digest::ShaHasher;

/// Upper bound on instructions copied for a generic or `#[inline]` template,
/// preventing giant generic functions from being duplicated into every unit.
const MAX_TEMPLATE_COPY_INSTRUCTIONS: usize = 512;

/// How far a unit copies the functions it calls, so that they can be inlined.
#[derive(Clone, Copy, Debug)]
pub struct InlineCopies {
    /// The largest function copied, in instructions. One marked `#[inline]`
    /// may be four times as large.
    pub instructions: usize,
    /// Whether generic instances and functions marked `#[inline]` are copied
    /// whatever their size, as rustc instantiates them in each codegen unit.
    /// Iterator chains nest many such layers, which shrink only once inlined.
    pub templates: bool,
    /// How many calls deep the copies go.
    pub depth: usize,
}

/// A program and the units it compiles as.
pub struct Partition<'a> {
    module: &'a Module,
    hashes: Vec<[u8; 32]>,
    declarations: [u8; 32],
    units: Vec<Unit>,
    /// The definitions other units refer to.
    exported: Vec<bool>,
    /// New names for the private definitions that other units refer to. They
    /// become global, so each object gives them its own suffix: two crates
    /// may hold private copies of the same function.
    promoted: FxHashMap<&'a str, String>,
}

/// What one unit contains. Functions come first in the numbering of symbols,
/// then data objects.
#[derive(Default)]
struct Unit {
    owned: Vec<usize>,
    copied: Vec<usize>,
    declared: Vec<usize>,
}

impl<'a> Partition<'a> {
    /// Returns `None` for a module whose definitions must stay together.
    ///
    /// `salt` tells this object's units from those of the other objects of a
    /// program; private definitions that other units refer to get it as a
    /// suffix.
    pub fn new(
        module: &'a Module,
        hints: &CallHints,
        count: NonZeroUsize,
        copies: InlineCopies,
        salt: &str,
    ) -> Option<Self> {
        if !can_split_module(module) {
            return None;
        }
        let functions = module.functions.len();
        let symbols = functions + module.data.len();
        let name = |symbol: usize| match symbol.checked_sub(functions) {
            None => module.functions[symbol].name.as_str(),
            Some(data) => module.data[data].name.as_str(),
        };
        let indices: FxHashMap<&str, usize> =
            (0..symbols).map(|symbol| (name(symbol), symbol)).collect();
        let references: Vec<Vec<usize>> = parallel(symbols, |symbol| {
            let mut references: Vec<usize> = match symbol.checked_sub(functions) {
                None => function_references(&module.functions[symbol])
                    .filter_map(|name| indices.get(name).copied())
                    .collect(),
                Some(data) => data_references(&module.data[data])
                    .filter_map(|name| indices.get(name).copied())
                    .collect(),
            };
            references.sort_unstable();
            references.dedup();
            references
        });
        let copied_data = |symbol: usize| {
            symbol
                .checked_sub(functions)
                .is_some_and(|data| has_no_identity(&module.data[data]))
        };
        let groups: Vec<Option<usize>> = parallel(symbols, |symbol| {
            source_group(name(symbol)).map(|group| spread(group, count))
        });
        let home = place(&references, &groups, count, name, copied_data);
        let small: Vec<bool> = parallel(functions, |symbol| {
            let function = &module.functions[symbol];
            let template = groups[symbol].is_none() || function.attrs.inlinehint;
            is_small(function, copies.instructions)
                || (copies.templates
                    && template
                    && is_small(
                        function,
                        copies.instructions.max(MAX_TEMPLATE_COPY_INSTRUCTIONS),
                    ))
        });
        let mut owned: Vec<Vec<usize>> = (0..count.get()).map(|_| Vec::new()).collect();
        for (symbol, &unit) in home.iter().enumerate() {
            let external = symbol
                .checked_sub(functions)
                .is_some_and(|data| module.data[data].init.is_none());
            if !copied_data(symbol) && !external {
                owned[unit].push(symbol);
            }
        }
        let units: Vec<Unit> = parallel(count.get(), |unit| {
            let mut owned = owned[unit].clone();
            owned.sort_unstable_by_key(|&symbol| name(symbol));
            let mut present: FxHashSet<usize> = owned.iter().copied().collect();
            let mut copied = Vec::new();
            let mut declared = FxHashSet::default();
            let mut level = owned.clone();
            let mut depth = 0;
            while !level.is_empty() {
                let mut next = Vec::new();
                while let Some(symbol) = level.pop() {
                    for &target in &references[symbol] {
                        if present.contains(&target) {
                            continue;
                        }
                        if copied_data(target) {
                            // Data adds no call to the chain.
                            present.insert(target);
                            copied.push(target);
                            level.push(target);
                        } else if symbol < functions
                            && target < functions
                            && depth < copies.depth
                            && small[target]
                        {
                            present.insert(target);
                            copied.push(target);
                            next.push(target);
                        } else {
                            declared.insert(target);
                        }
                    }
                }
                level = next;
                depth += 1;
            }
            let mut declared: Vec<usize> = declared
                .into_iter()
                .filter(|symbol| !present.contains(symbol))
                .collect();
            copied.sort_unstable_by_key(|&symbol| name(symbol));
            declared.sort_unstable_by_key(|&symbol| name(symbol));
            Unit {
                owned,
                copied,
                declared,
            }
        });
        let mut exported = vec![false; symbols];
        for unit in &units {
            for &symbol in &unit.declared {
                exported[symbol] = true;
            }
        }
        let promoted = (0..symbols)
            .filter(|&symbol| {
                exported[symbol]
                    && match symbol.checked_sub(functions) {
                        None => module.functions[symbol].local,
                        Some(data) => module.data[data].local,
                    }
            })
            .map(|symbol| (name(symbol), format!("{}.{salt}", name(symbol))))
            .collect();
        let hashes = parallel(symbols, |symbol| match symbol.checked_sub(functions) {
            None => hash_function(&module.functions[symbol], hints),
            Some(data) => hash_data_digest(&module.data[data]),
        });
        let mut decl_hasher = ShaHasher::default();
        for decl in &module.decls {
            hash_decl(&mut decl_hasher, decl);
        }
        decl_hasher.write_str(salt);
        Some(Self {
            module,
            hashes,
            declarations: decl_hasher.finish_digest(),
            units,
            exported,
            promoted,
        })
    }

    pub fn len(&self) -> usize {
        self.units.len()
    }

    pub fn is_empty(&self) -> bool {
        self.units.is_empty()
    }

    /// The size of `unit`, which its compile time roughly follows.
    pub fn weight(&self, unit: usize) -> usize {
        let Unit { owned, copied, .. } = &self.units[unit];
        let symbols = owned.iter().chain(copied);
        symbols
            .filter_map(|&symbol| self.module.functions.get(symbol))
            .map(Function::num_values)
            .sum()
    }

    /// [`Partition::key`] of every unit.
    pub fn keys(&self) -> Vec<[u8; 32]> {
        parallel(self.units.len(), |unit| self.key(unit))
    }

    /// Identifies everything that [`Partition::module`] puts in `unit`.
    pub fn key(&self, unit: usize) -> [u8; 32] {
        let Unit {
            owned,
            copied,
            declared,
        } = &self.units[unit];
        let functions = self.module.functions.len();
        let mut hasher = ShaHasher::default();
        hasher.update(&self.declarations);
        for &symbol in owned {
            hasher.write_bool(self.exported[symbol]);
            hasher.update(&self.hashes[symbol]);
        }
        hasher.update(&[2]);
        for &symbol in copied {
            hasher.update(&self.hashes[symbol]);
        }
        hasher.update(&[3]);
        for &symbol in declared {
            match symbol.checked_sub(functions) {
                None => {
                    hasher.update(&[0]);
                    let function = &self.module.functions[symbol];
                    let mut attrs = function.attrs.clone();
                    attrs.retain = false;
                    attrs.noninterposable |= function.local;
                    hash_decl_parts(&mut hasher, &function.name, &function.sig, &attrs);
                }
                Some(data) => {
                    hasher.update(&[1]);
                    let object = &self.module.data[data];
                    hash_data_decl_parts(
                        &mut hasher,
                        &object.name,
                        object.thread_local,
                        object.weak,
                    );
                }
            }
        }
        hasher.finish_digest()
    }

    /// Builds `unit` as a module of its own.
    pub fn module(&self, unit: usize) -> Module {
        let functions = self.module.functions.len();
        let mut module = Module {
            decls: self.module.decls.clone(),
            ..Module::default()
        };
        let Unit {
            owned,
            copied,
            declared,
        } = &self.units[unit];
        for &symbol in owned {
            let exported = self.exported[symbol];
            match symbol.checked_sub(functions) {
                None => {
                    let mut function = self.module.functions[symbol].clone();
                    if exported {
                        promote_local_function(&mut function);
                    }
                    module.functions.push(function);
                }
                Some(data) => {
                    let mut object = self.module.data[data].clone();
                    if exported {
                        promote_local_data(&mut object);
                    }
                    module.data.push(object);
                }
            }
        }
        for &symbol in copied {
            match symbol.checked_sub(functions) {
                // A copy is private to its unit, even of a function that other
                // objects call: Rust gives functions no unique address.
                None => {
                    let mut function = self.module.functions[symbol].clone();
                    function.local = true;
                    function.hidden = false;
                    function.weak_odr = false;
                    module.functions.push(function);
                }
                Some(data) => module.data.push(self.module.data[data].clone()),
            }
        }
        for &symbol in declared {
            match symbol.checked_sub(functions) {
                None => module.decls.push(declare(&self.module.functions[symbol])),
                Some(data) => module.data.push(declare_data(&self.module.data[data])),
            }
        }
        // A unit's copy of a promoted definition keeps the private name.
        let names: FxHashSet<&str> = copied
            .iter()
            .map(|&symbol| match symbol.checked_sub(functions) {
                None => self.module.functions[symbol].name.as_str(),
                Some(data) => self.module.data[data].name.as_str(),
            })
            .collect();
        rename(&mut module, |name| {
            self.promoted
                .get(name)
                .filter(|_| !names.contains(name))
                .cloned()
        });
        module.sync_function_attrs();
        module
    }
}

/// Renames definitions, declarations and the references to them.
fn rename(module: &mut Module, new: impl Fn(&str) -> Option<String>) {
    for decl in &mut module.decls {
        if let Some(name) = new(&decl.name) {
            decl.name = name;
        }
    }
    for object in &mut module.data {
        if let Some(name) = new(&object.name) {
            object.name = name;
        }
        for item in object.init.iter_mut().flat_map(|init| &mut init.items) {
            if let DataItem::Ptr { symbol, .. } | DataItem::RttiName { symbol } = item
                && let Some(name) = new(symbol)
            {
                *symbol = name;
            }
        }
    }
    for function in &mut module.functions {
        if let Some(name) = new(&function.name) {
            function.name = name;
        }
        function.rename_symbols(&new);
    }
}

/// The unit of each symbol.
///
/// Ordinary functions group by source module. A generic instance, and anything
/// else without a source module, joins its users when they share a unit, or
/// its only user. The rest spread by name.
fn place<'n>(
    references: &[Vec<usize>],
    groups: &[Option<usize>],
    count: NonZeroUsize,
    name: impl Fn(usize) -> &'n str + Sync,
    copied: impl Fn(usize) -> bool + Sync,
) -> Vec<usize> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Users {
        None,
        Unit(usize),
        Several,
    }
    let mut users = vec![Users::None; references.len()];
    let mut pending: Vec<usize> = (0..references.len())
        .filter(|&symbol| groups[symbol].is_some())
        .collect();
    while let Some(symbol) = pending.pop() {
        let from = groups[symbol].map_or(users[symbol], Users::Unit);
        for &target in &references[symbol] {
            let merged = match (users[target], from) {
                (Users::None, from) => from,
                (old, from) if old == from => old,
                _ => Users::Several,
            };
            if merged != users[target] {
                users[target] = merged;
                if groups[target].is_none() {
                    pending.push(target);
                }
            }
        }
    }
    // The number of distinct users and one of them.
    let mut user = vec![(0usize, 0usize); references.len()];
    for (symbol, targets) in references.iter().enumerate() {
        for &target in targets {
            if target != symbol {
                user[target] = (user[target].0 + 1, symbol);
            }
        }
    }
    parallel(references.len(), |start| {
        let mut symbol = start;
        for _ in 0..64 {
            if let Some(unit) = groups[symbol] {
                return unit;
            }
            match users[symbol] {
                Users::Unit(unit) => return unit,
                _ if user[symbol].0 == 1 && !copied(symbol) => symbol = user[symbol].1,
                _ => break,
            }
        }
        spread(name(symbol), count)
    })
}

/// The crate and top module of an ordinary function's symbol. Generic
/// instances end in a hash of their arguments and have no group.
fn source_group(symbol: &str) -> Option<&str> {
    let mut rest = symbol.strip_prefix("_ZN")?;
    let mut segments = 0;
    let mut end = 0;
    while !rest.starts_with('E') {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let length: usize = rest[..digits].parse().ok()?;
        let segment = rest.get(digits..digits + length)?;
        rest = &rest[digits + length..];
        if is_instance_hash(segment) {
            return None;
        }
        segments += 1;
        if segments == 2 {
            end = symbol.len() - rest.len();
        }
    }
    (end > 0).then(|| &symbol[..end])
}

/// `h` and the hex digits of a 128-bit hash (whole programs) or a 256-bit
/// one (executables linked with dependency objects).
fn is_instance_hash(segment: &str) -> bool {
    segment.strip_prefix('h').is_some_and(|hex| {
        matches!(hex.len(), 32 | 64) && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn spread(name: &str, count: NonZeroUsize) -> usize {
    let hash = crate::digest::digest(name.as_bytes());
    let hash = u64::from_le_bytes(hash[..8].try_into().expect("eight bytes"));
    (hash % count.get() as u64) as usize
}

/// Constants that Rust may duplicate: literals, promoted values and vtables.
/// Statics have a path and one address.
fn has_no_identity(object: &DataObject) -> bool {
    object.local
        && !object.thread_local
        && object.name.starts_with("__flux_")
        && object.init.as_ref().is_some_and(|init| init.constant)
}

/// Whether `module` can be split across independent compilation units.
pub(crate) fn can_split_module(module: &Module) -> bool {
    module.assembly.is_empty()
        && module.files.is_empty()
        && module.debug_types.is_empty()
        && module.debug_globals.is_empty()
        && module.debug_language.is_none()
        && !module.data.iter().any(|object| object.section.is_some())
        && !module
            .functions
            .iter()
            .any(|f| f.attrs.constructor || f.attrs.destructor || f.attrs.section.is_some())
}

pub(crate) fn promote_local_function(function: &mut Function) {
    if function.local {
        function.local = false;
        function.hidden = true;
        function.attrs.noninterposable = true;
    }
}

pub(crate) fn promote_local_data(object: &mut DataObject) {
    if object.local {
        object.local = false;
        object.hidden = true;
    }
}

fn is_small(function: &Function, limit: usize) -> bool {
    let attrs = &function.attrs;
    let limit = if attrs.inlinehint {
        limit.saturating_mul(4)
    } else {
        limit
    };
    // Only private or non-interposable definitions may be cloned as private
    // copies in another unit; exported `#[no_mangle] extern "C"` and weak
    // symbols may be interposed by another object.
    let clonable = function.local || attrs.noninterposable || attrs.no_semantic_interposition;
    clonable
        && !attrs.weak
        && !attrs.noinline
        && !attrs.cold
        && !attrs.naked
        && !attrs.retain
        && !attrs.used
        && !function.sig.variadic
        && (attrs.alwaysinline || function.layout_insts().take(limit + 1).count() <= limit)
}

pub(crate) fn function_references(function: &Function) -> impl Iterator<Item = &str> {
    function
        .callees()
        .map(|(_, callee)| callee.name.as_str())
        .chain(function.data_symbols().map(|(_, name)| name))
        .chain(function.personality.as_deref())
}

pub(crate) fn data_references(object: &DataObject) -> impl Iterator<Item = &str> {
    let items = object.init.as_ref().map_or(&[][..], |init| &init.items);
    items.iter().filter_map(|item| match item {
        DataItem::Ptr { symbol, .. } | DataItem::RttiName { symbol } => Some(symbol.as_str()),
        _ => None,
    })
}

fn declare(function: &Function) -> FuncDecl {
    let mut attrs = function.attrs.clone();
    attrs.retain = false;
    attrs.noninterposable |= function.local;
    FuncDecl {
        name: function.name.clone(),
        sig: function.sig.clone(),
        attrs,
    }
}

pub(crate) fn declare_data(object: &DataObject) -> DataObject {
    DataObject {
        name: object.name.clone(),
        thread_local: object.thread_local,
        weak: object.weak,
        ..DataObject::default()
    }
}

fn hash_attrs(h: &mut ShaHasher, attrs: &FunctionAttrs) {
    let FunctionAttrs {
        fast_math,
        target_features,
        contract,
        weak,
        constructor,
        destructor,
        used,
        retain,
        section,
        align,
        noninterposable,
        no_semantic_interposition,
        inlinehint,
        alwaysinline,
        noinline,
        noreturn,
        nounwind,
        cold,
        hot,
        optimize,
        optnone,
        flatten,
        no_instrument_function,
        no_profile_instrument_function,
        frame_pointer,
        no_sibling_calls,
        preserve_memory_faults,
        conserve_stack,
        x86_no_sse,
        x86_no_x87,
        x86_skip_rax_setup,
        x86_no_loop_alignment,
        naked,
        interrupt,
    } = attrs;
    let flags: u32 = [
        *fast_math,
        *weak,
        *constructor,
        *destructor,
        *used,
        *retain,
        *noninterposable,
        *no_semantic_interposition,
        *inlinehint,
        *alwaysinline,
        *noinline,
        *noreturn,
        *nounwind,
        *cold,
        *hot,
        *optnone,
        *flatten,
        *no_instrument_function,
        *no_profile_instrument_function,
        *frame_pointer,
        *no_sibling_calls,
        *preserve_memory_faults,
        *conserve_stack,
        *x86_no_sse,
        *x86_no_x87,
        *x86_skip_rax_setup,
        *x86_no_loop_alignment,
        *naked,
        *interrupt,
    ]
    .into_iter()
    .enumerate()
    .fold(0u32, |bits, (i, flag)| bits | (u32::from(flag) << i));
    flags.hash(h);
    align.hash(h);
    match section {
        Some(section) => {
            h.write_bool(true);
            h.write_str(section.as_str());
        }
        None => h.write_bool(false),
    }
    let mut feature_count = 0u64;
    for feature in target_features.iter() {
        h.write_str(feature);
        feature_count += 1;
    }
    feature_count.hash(h);
    contract.hash(h);
    let mut opt_count = 0u64;
    for option in optimize.iter() {
        match option {
            OptimizationOption::Level(level) => {
                h.update(&[0]);
                level.hash(h);
            }
            OptimizationOption::Options(text) => {
                h.update(&[1]);
                h.write_str(text);
            }
            other => {
                h.update(&[2]);
                h.write_str(&format!("{other:?}"));
            }
        }
        opt_count += 1;
    }
    opt_count.hash(h);
}

fn hash_decl_parts(h: &mut ShaHasher, name: &str, sig: &Signature, attrs: &FunctionAttrs) {
    h.write_str(name);
    sig.hash(h);
    hash_attrs(h, attrs);
}

fn hash_decl(h: &mut ShaHasher, decl: &FuncDecl) {
    hash_decl_parts(h, &decl.name, &decl.sig, &decl.attrs);
}

fn hash_data_decl_parts(h: &mut ShaHasher, name: &str, thread_local: bool, weak: bool) {
    h.write_str(name);
    h.write_bool(thread_local);
    h.write_bool(weak);
}

fn hash_data_digest(object: &DataObject) -> [u8; 32] {
    let mut h = ShaHasher::default();
    let DataObject {
        name,
        thread_local,
        local,
        weak_odr,
        weak,
        hidden,
        retain,
        literal,
        section,
        init,
    } = object;
    h.write_str(name);
    let flags: u8 = [
        *thread_local,
        *local,
        *weak_odr,
        *weak,
        *hidden,
        *retain,
        *literal,
    ]
    .into_iter()
    .enumerate()
    .fold(0u8, |bits, (i, flag)| bits | (u8::from(flag) << i));
    h.update(&[flags]);
    match section {
        Some(section) => {
            h.write_bool(true);
            h.write_str(section.as_str());
        }
        None => h.write_bool(false),
    }
    match init {
        Some(init) => {
            h.write_bool(true);
            h.write_bool(init.constant);
            init.align.hash(&mut h);
            (init.items.len() as u64).hash(&mut h);
            for item in &init.items {
                match item {
                    DataItem::Bytes(bytes) => {
                        h.update(&[0]);
                        h.write_bytes(bytes);
                    }
                    DataItem::Int { ty, value } => {
                        h.update(&[1]);
                        ty.hash(&mut h);
                        value.hash(&mut h);
                    }
                    DataItem::Zero(count) => {
                        h.update(&[2]);
                        count.hash(&mut h);
                    }
                    DataItem::RttiName { symbol } => {
                        h.update(&[3]);
                        h.write_str(symbol);
                    }
                    DataItem::Ptr { symbol, addend } => {
                        h.update(&[4]);
                        h.write_str(symbol);
                        addend.hash(&mut h);
                    }
                }
            }
        }
        None => h.write_bool(false),
    }
    h.finish_digest()
}

fn hash_function(function: &Function, hints: &CallHints) -> [u8; 32] {
    let mut h = ShaHasher::default();
    h.write_str(&function.name);
    function.sig.hash(&mut h);
    hash_attrs(&mut h, &function.attrs);
    (function.local, function.weak_odr, function.hidden).hash(&mut h);
    match &function.personality {
        Some(personality) => {
            h.write_bool(true);
            h.write_str(personality);
        }
        None => h.write_bool(false),
    }
    function.restrict_params.hash(&mut h);
    // Covers private function metadata (stack slots, aliases, call contracts,
    // instruction facts, source locations, debug variables) in addition to the
    // full SHA-256 structural walk below.
    function.fingerprint().hash(&mut h);
    for block in function.blocks() {
        block.hash(&mut h);
        let params = function.block_params(block);
        (params.len() as u64).hash(&mut h);
        for &param in params {
            (param, function.value_type(param)).hash(&mut h);
        }
        let insts = function.block_insts(block);
        (insts.len() as u64).hash(&mut h);
        for &inst in insts {
            inst.hash(&mut h);
            function.inst_data(inst).hash(&mut h);
            function.inst_results(inst).hash(&mut h);
        }
    }
    let mut sig_count = 0u64;
    for (sig_ref, signature) in function.signatures() {
        sig_ref.hash(&mut h);
        signature.hash(&mut h);
        sig_count += 1;
    }
    sig_count.hash(&mut h);
    let mut data_count = 0u64;
    for (data_ref, name) in function.data_symbols() {
        data_ref.hash(&mut h);
        h.write_str(name);
        data_count += 1;
    }
    data_count.hash(&mut h);
    let mut callee_count = 0u64;
    for (func_ref, callee) in function.callees() {
        func_ref.hash(&mut h);
        hash_decl(&mut h, callee);
        if let Some(&stride) = hints.last.get(&callee.name) {
            h.update(&[1]);
            stride.hash(&mut h);
        } else {
            h.update(&[0]);
        }
        h.write_bool(hints.unwrap.contains(&callee.name));
        callee_count += 1;
    }
    callee_count.hash(&mut h);
    h.finish_digest()
}

/// Maps `0..count` in order on the current compile job's workers.
pub(crate) fn parallel<T: Send>(count: usize, map: impl Fn(usize) -> T + Sync) -> Vec<T> {
    const CHUNK: usize = 256;
    let chunk = CHUNK.min(count.div_ceil(64)).max(1);
    let next = AtomicUsize::new(0);
    let workers = crate::workers::limit()
        .get()
        .min(count.div_ceil(chunk))
        .max(1);
    let mut chunks: Vec<(usize, Vec<T>)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let start = next.fetch_add(chunk, Ordering::Relaxed);
                        if start >= count {
                            return done;
                        }
                        let end = (start + chunk).min(count);
                        done.push((start, (start..end).map(&map).collect()));
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("partition worker panicked"))
            .collect()
    });
    chunks.sort_unstable_by_key(|&(start, _)| start);
    chunks.into_iter().flat_map(|(_, values)| values).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const COUNT: NonZeroUsize = NonZeroUsize::new(8).unwrap();
    const COPIES: InlineCopies = InlineCopies {
        instructions: 4,
        templates: false,
        depth: 1,
    };

    /// `big` calls `tiny` from another source module; both read a literal.
    fn program(big: i64, tiny: i64) -> Module {
        let mut module = keel_ir::parse(&format!(
            "data @__flux_str_a = local const align 8 {{ i64 7 }}\n\
             data @_ZN1a5STATEE = local align 8 {{ i64 7 }}\n\
             func @_ZN1a1x4tinyE() -> i64 cc(fast) local {{\nblock0:\n v0 = iconst.i64 {tiny}\n return v0\n}}\n\
             func @_ZN1b1y3bigE() -> i64 cc(fast) local {{\nblock0:\n v0 = call @_ZN1a1x4tinyE()\n \
             v1 = symbol_addr @__flux_str_a\n v2 = load.i64 v1\n v3 = symbol_addr @_ZN1a5STATEE\n \
             v4 = load.i64 v3\n v5 = iconst.i64 {big}\n v6 = iadd v0, v2\n v7 = iadd v4, v5\n \
             v8 = iadd v6, v7\n return v8\n}}\n\
             func @_ZN1c1z4mainE() -> i64 {{\nblock0:\n v0 = call @_ZN1b1y3bigE()\n return v0\n}}\n"
        ))
        .unwrap();
        module.sync_function_attrs();
        module
    }

    fn keys(module: &Module) -> Vec<[u8; 32]> {
        let program = Partition::new(module, &CallHints::default(), COUNT, COPIES, "0").unwrap();
        (0..program.len()).map(|unit| program.key(unit)).collect()
    }

    #[test]
    fn units_verify_and_define_each_shared_symbol_once() {
        let module = program(1, 2);
        let program = Partition::new(&module, &CallHints::default(), COUNT, COPIES, "0").unwrap();
        let mut shared = std::collections::BTreeMap::<String, usize>::new();
        for unit in 0..program.len() {
            let unit = program.module(unit);
            keel_ir::verify_module(&unit).unwrap();
            for function in unit.functions.iter().filter(|f| !f.local) {
                *shared.entry(function.name.clone()).or_default() += 1;
            }
            for object in unit.data.iter().filter(|d| d.init.is_some() && !d.local) {
                *shared.entry(object.name.clone()).or_default() += 1;
            }
        }
        assert!(shared.values().all(|&count| count == 1), "{shared:?}");
        assert!(shared.contains_key("_ZN1c1z4mainE"));
        assert!(!shared.contains_key("__flux_str_a"), "literals are copied");
    }

    #[test]
    fn promoted_private_definitions_take_the_salt_of_their_object() {
        let module = program(9, 2);
        let globals = |salt: &str| {
            let program =
                Partition::new(&module, &CallHints::default(), COUNT, COPIES, salt).unwrap();
            let mut names = std::collections::BTreeSet::new();
            for unit in 0..program.len() {
                let unit = program.module(unit);
                keel_ir::verify_module(&unit).unwrap();
                names.extend(
                    unit.functions
                        .iter()
                        .filter(|f| !f.local)
                        .map(|f| f.name.clone()),
                );
                names.extend(
                    unit.data
                        .iter()
                        .filter(|d| d.init.is_some() && !d.local)
                        .map(|d| d.name.clone()),
                );
            }
            names
        };
        // Two crates may each hold a private `big`; their objects link together.
        let (a, b) = (globals("a"), globals("b"));
        assert!(
            a.contains("_ZN1b1y3bigE.a") && b.contains("_ZN1b1y3bigE.b"),
            "{a:?}"
        );
        assert!(!a.contains("_ZN1b1y3bigE"));
        assert_eq!(a.intersection(&b).collect::<Vec<_>>(), ["_ZN1c1z4mainE"]);
    }

    #[test]
    fn a_body_changes_the_keys_of_units_that_contain_it() {
        let before = keys(&program(1, 2));
        let changed = |after: &[[u8; 32]]| before.iter().zip(after).filter(|(a, b)| a != b).count();
        assert_eq!(changed(&keys(&program(1, 2))), 0);
        // `big` is too large to copy, so only its own unit has its body.
        assert_eq!(changed(&keys(&program(9, 2))), 1);
        // The unit of `big` also holds a copy of `tiny`.
        assert_eq!(changed(&keys(&program(1, 9))), 2);
    }

    #[test]
    fn global_functions_are_copied_as_private_definitions() {
        let mut module = program(1, 2);
        let tiny = module
            .functions
            .iter_mut()
            .find(|f| f.name == "_ZN1a1x4tinyE")
            .unwrap();
        tiny.local = false;
        tiny.hidden = true;
        tiny.attrs.noninterposable = true;
        module.sync_function_attrs();
        let program = Partition::new(&module, &CallHints::default(), COUNT, COPIES, "0").unwrap();
        let mut definitions = 0;
        let mut copies = 0;
        for unit in 0..program.len() {
            let unit = program.module(unit);
            keel_ir::verify_module(&unit).unwrap();
            for function in unit.functions.iter().filter(|f| f.name == "_ZN1a1x4tinyE") {
                if function.local {
                    copies += 1;
                } else {
                    definitions += 1;
                }
            }
        }
        // Its own unit defines it for other objects, and `big`'s unit inlines a copy.
        assert_eq!((definitions, copies), (1, 1));
    }

    #[test]
    fn templates_are_copied_whatever_their_size() {
        // A generic instance too large to copy by size, called from two source
        // modules in different units.
        let generic = format!("_ZN1g4work65h{}E", "c".repeat(64));
        let body: String = (0..8)
            .map(|i| format!(" v{} = iadd v{i}, v0\n", i + 1))
            .collect();
        let mut module = keel_ir::parse(&format!(
            "func @{generic}() -> i64 cc(fast) local {{\nblock0:\n v0 = iconst.i64 3\n{body} return v8\n}}\n\
             func @_ZN1a1x3oneE() -> i64 {{\nblock0:\n v0 = call @{generic}()\n return v0\n}}\n\
             func @_ZN1b1y3twoE() -> i64 {{\nblock0:\n v0 = call @{generic}()\n return v0\n}}\n"
        ))
        .unwrap();
        module.sync_function_attrs();
        let definitions = |templates| {
            let copies = InlineCopies {
                templates,
                ..COPIES
            };
            let program =
                Partition::new(&module, &CallHints::default(), COUNT, copies, "0").unwrap();
            let units: Vec<Module> = (0..program.len())
                .map(|unit| program.module(unit))
                .collect();
            let unit_of = |name: &str| {
                units
                    .iter()
                    .position(|u| u.functions.iter().any(|f| f.name == name))
            };
            assert_ne!(unit_of("_ZN1a1x3oneE"), unit_of("_ZN1b1y3twoE"));
            for unit in &units {
                keel_ir::verify_module(unit).unwrap();
            }
            // Whether each caller's unit has a definition to inline.
            ["_ZN1a1x3oneE", "_ZN1b1y3twoE"].map(|caller| {
                units[unit_of(caller).unwrap()]
                    .functions
                    .iter()
                    .any(|f| f.name == generic)
            })
        };
        assert_eq!(definitions(false).iter().filter(|&&d| d).count(), 0);
        assert_eq!(definitions(true), [true, true]);
    }

    #[test]
    fn instances_have_no_source_group_whatever_their_hash_width() {
        let short = format!("_ZN4core4iter3map33h{}E", "a".repeat(32));
        let long = format!("_ZN4core4iter3map65h{}E", "b".repeat(64));
        assert_eq!(source_group(&short), None);
        assert_eq!(source_group(&long), None);
        assert_eq!(source_group("_ZN4core4iter3mapE"), Some("_ZN4core4iter"));
    }

    #[test]
    fn interposable_exported_functions_are_not_copied() {
        // An exported `#[no_mangle] extern "C"` function has `local = false`,
        // `noninterposable = false`, `no_semantic_interposition = false`.
        let mut module = keel_ir::parse(
            "func @exported_c_hook() -> i64 {\nblock0:\n v0 = iconst.i64 42\n return v0\n}\n\
             func @_ZN1a1x3oneE() -> i64 {\nblock0:\n v0 = call @exported_c_hook()\n return v0\n}\n\
             func @_ZN1b1y3twoE() -> i64 {\nblock0:\n v0 = call @exported_c_hook()\n return v0\n}\n",
        )
        .unwrap();
        module.sync_function_attrs();
        let copies = InlineCopies {
            instructions: 64,
            templates: true,
            depth: 4,
        };
        let program = Partition::new(&module, &CallHints::default(), COUNT, copies, "0").unwrap();
        let mut definitions = 0;
        let mut local_copies = 0;
        for unit in 0..program.len() {
            let unit = program.module(unit);
            keel_ir::verify_module(&unit).unwrap();
            for function in unit
                .functions
                .iter()
                .filter(|f| f.name == "exported_c_hook")
            {
                if function.local {
                    local_copies += 1;
                } else {
                    definitions += 1;
                }
            }
        }
        assert_eq!((definitions, local_copies), (1, 0));
    }

    #[test]
    fn oversized_templates_are_not_copied_into_caller_units() {
        let generic = format!("_ZN1g5giant65h{}E", "d".repeat(64));
        let body: String = (0..MAX_TEMPLATE_COPY_INSTRUCTIONS + 8)
            .map(|i| format!(" v{} = iadd v{i}, v0\n", i + 1))
            .collect();
        let last = MAX_TEMPLATE_COPY_INSTRUCTIONS + 8;
        let mut module = keel_ir::parse(&format!(
            "func @{generic}() -> i64 cc(fast) local {{\nblock0:\n v0 = iconst.i64 1\n{body} return v{last}\n}}\n\
             func @_ZN1a1x3oneE() -> i64 {{\nblock0:\n v0 = call @{generic}()\n return v0\n}}\n\
             func @_ZN1b1y3twoE() -> i64 {{\nblock0:\n v0 = call @{generic}()\n return v0\n}}\n"
        ))
        .unwrap();
        module.sync_function_attrs();
        let copies = InlineCopies {
            instructions: 4,
            templates: true,
            depth: 2,
        };
        let program = Partition::new(&module, &CallHints::default(), COUNT, copies, "0").unwrap();
        let defs = (0..program.len())
            .map(|unit| program.module(unit))
            .filter(|unit| unit.functions.iter().any(|f| f.name.starts_with(&generic)))
            .count();
        assert_eq!(defs, 1, "oversized template must remain in a single unit");
    }

    #[test]
    fn key_hashes_are_deterministic_and_sensitive_to_data_and_hints() {
        let base = program(1, 2);
        let keys_a = Partition::new(&base, &CallHints::default(), COUNT, COPIES, "s")
            .unwrap()
            .keys();
        let keys_b = Partition::new(&base, &CallHints::default(), COUNT, COPIES, "s")
            .unwrap()
            .keys();
        assert_eq!(keys_a, keys_b);

        // Changing salt changes every unit key.
        let keys_salt = Partition::new(&base, &CallHints::default(), COUNT, COPIES, "t")
            .unwrap()
            .keys();
        assert_ne!(keys_a, keys_salt);

        // Changing a constant data value changes the key of units using it.
        let mut modified_data = base.clone();
        modified_data.data[0].init.as_mut().unwrap().items = vec![DataItem::Int {
            ty: keel_ir::Type::I64,
            value: 99,
        }];
        let keys_data = Partition::new(&modified_data, &CallHints::default(), COUNT, COPIES, "s")
            .unwrap()
            .keys();
        assert_ne!(keys_a, keys_data);

        // Changing call hints changes the key of units calling that symbol.
        let mut hints = CallHints::default();
        hints.last.insert("_ZN1a1x4tinyE".into(), 16);
        let keys_hints = Partition::new(&base, &hints, COUNT, COPIES, "s")
            .unwrap()
            .keys();
        assert_ne!(keys_a, keys_hints);
    }
}
