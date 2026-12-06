//! Splits a whole program into units that compile, and cache, on their own.
//!
//! A unit's key covers everything the unit contains, so it can be computed
//! without building the unit. Placement depends on symbol names and on who
//! refers to whom, so a change in one function body leaves other units alone.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};

use keel_ir::{DataItem, DataObject, FuncDecl, Function, Module};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::CallHints;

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
        if !module.assembly.is_empty()
            || !module.files.is_empty()
            || !module.debug_types.is_empty()
            || !module.debug_globals.is_empty()
            || module.debug_language.is_some()
            || module.data.iter().any(|object| object.section.is_some())
            || module
                .functions
                .iter()
                .any(|f| f.attrs.constructor || f.attrs.destructor || f.attrs.section.is_some())
        {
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
                || (copies.templates && template && is_small(function, usize::MAX / 4))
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
            Some(data) => crate::digest::digest(module.data[data].to_string().as_bytes()),
        });
        let declarations = module
            .decls
            .iter()
            .map(|decl| format!("{}{}{}\n", decl.name, decl.sig, decl.attrs))
            .chain([salt.to_owned()])
            .collect::<String>();
        Some(Self {
            module,
            hashes,
            declarations: crate::digest::digest(declarations.as_bytes()),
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
        let mut key = self.declarations.to_vec();
        for &symbol in owned {
            key.push(u8::from(self.exported[symbol]));
            key.extend_from_slice(&self.hashes[symbol]);
        }
        key.push(2);
        for &symbol in copied {
            key.extend_from_slice(&self.hashes[symbol]);
        }
        key.push(3);
        for &symbol in declared {
            let text = match symbol.checked_sub(functions) {
                None => {
                    let decl = declare(&self.module.functions[symbol]);
                    format!("{}{}{}", decl.name, decl.sig, decl.attrs)
                }
                Some(data) => declare_data(&self.module.data[data]).to_string(),
            };
            key.extend_from_slice(text.as_bytes());
            key.push(0);
        }
        crate::digest::digest(&key)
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
                    if exported && function.local {
                        function.local = false;
                        function.hidden = true;
                        function.attrs.noninterposable = true;
                    }
                    module.functions.push(function);
                }
                Some(data) => {
                    let mut object = self.module.data[data].clone();
                    if exported && object.local {
                        object.local = false;
                        object.hidden = true;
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

fn is_small(function: &Function, limit: usize) -> bool {
    let attrs = &function.attrs;
    let limit = if attrs.inlinehint { limit * 4 } else { limit };
    // Another object may replace a weak definition.
    !attrs.weak
        && !attrs.noinline
        && !attrs.cold
        && !attrs.naked
        && !attrs.retain
        && !attrs.used
        && !function.sig.variadic
        && (attrs.alwaysinline || function.layout_insts().take(limit + 1).count() <= limit)
}

fn function_references(function: &Function) -> impl Iterator<Item = &str> {
    function
        .callees()
        .map(|(_, callee)| callee.name.as_str())
        .chain(function.data_symbols().map(|(_, name)| name))
        .chain(function.personality.as_deref())
}

fn data_references(object: &DataObject) -> impl Iterator<Item = &str> {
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

fn declare_data(object: &DataObject) -> DataObject {
    DataObject {
        name: object.name.clone(),
        thread_local: object.thread_local,
        weak: object.weak,
        ..DataObject::default()
    }
}

fn hash_function(function: &Function, hints: &CallHints) -> [u8; 32] {
    use std::fmt::Write;
    let mut text = crate::digest::Writer::default();
    write!(text, "{function}").expect("hashing text succeeds");
    // The text shows only the signatures and callees that the body uses.
    for (_, signature) in function.signatures() {
        writeln!(text, "{signature:?}").expect("hashing text succeeds");
    }
    for (_, callee) in function.callees() {
        if let Some(stride) = hints.last.get(&callee.name) {
            writeln!(text, "last {} {stride}", callee.name).expect("hashing text succeeds");
        }
        if hints.unwrap.contains(&callee.name) {
            writeln!(text, "unwrap {}", callee.name).expect("hashing text succeeds");
        }
    }
    text.finish()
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
}
