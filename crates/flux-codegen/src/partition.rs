//! Splits a whole program into units that compile, and cache, on their own.
//!
//! A unit's key covers everything the unit contains, so it can be computed
//! without building the unit. Placement depends on symbol names and on who
//! refers to whom, so a change in one function body leaves other units alone.
//!
//! Module assembly, the definitions it names, constructors, destructors and
//! definitions with an explicit section stay together in one extra unit.

use std::hash::Hash;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use keel_ir::{
    DataItem, DataObject, FuncDecl, Function, FunctionAttrs, Module, OptimizationOption, Signature,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::CallHints;
use crate::digest::ShaHasher;
use crate::lower::{CLOSURE_OWNER_CHARS, CLOSURE_TAG, OwnDefinitions};
use crate::summary::{self, Summaries};

/// Upper bound on instructions copied for a generic or `#[inline]` template,
/// preventing giant generic functions from being duplicated into every unit.
const MAX_TEMPLATE_COPY_INSTRUCTIONS: usize = 512;

/// How far a unit copies the functions it calls, so that they can be inlined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InlineCopies {
    /// The largest function copied, in instructions. One marked `#[inline]`
    /// may be four times as large. Vector helpers can discount temporary
    /// slot addresses up to a quarter of their budget.
    pub instructions: usize,
    /// Whether generic instances and functions marked `#[inline]` can use
    /// the template size limit. Iterator chains shrink only after inlining.
    pub templates: bool,
    /// How many calls deep the copies go.
    pub depth: usize,
    /// Whether a unit with more than twice its share of the functions gives
    /// its generic instances to other units. Otherwise they stay with the
    /// functions that use them.
    pub spread: bool,
}

/// A program and the units it compiles as.
pub struct Partition<'a> {
    module: &'a Module,
    hints: &'a CallHints,
    plan: PartitionPlan,
    /// The definitions of `module` to read from a table, not from the module.
    summaries: Option<&'a Summaries>,
    /// What each symbol refers to, kept for [`Partition::table`].
    graph: Option<Graph>,
}

/// What each symbol of a module refers to: other symbols, and the module's
/// function declarations.
struct Graph {
    references: Vec<Vec<usize>>,
    decls: Vec<Vec<u32>>,
}

/// Pending units of a module that will not be used after code generation.
///
/// Each pending unit holds the definitions it owns, moved out of the module.
/// The functions that pending units copy stay in a pool instead, and their
/// owners clone them as the copiers do.
pub struct OwnedPartition {
    plan: PartitionPlan,
    function_count: usize,
    copy_sources: CopySources,
    units: Vec<Mutex<Option<UnitModule>>>,
}

/// The functions that some pending unit copies.
struct CopySources {
    functions: Vec<Function>,
    /// Each function symbol's index in `functions`, or [`CopySources::ABSENT`].
    indices: Vec<u32>,
}

impl CopySources {
    const ABSENT: u32 = u32::MAX;

    fn get(&self, symbol: usize) -> &Function {
        &self.functions[self.indices[symbol] as usize]
    }
}

/// Keeps the original definition allocation and tracks the position of each
/// definition as its owner removes it.
struct DefinitionSlots<T> {
    values: Vec<T>,
    originals: Vec<usize>,
    positions: Vec<usize>,
}

impl<T> DefinitionSlots<T> {
    fn new(values: Vec<T>) -> Self {
        let count = values.len();
        Self {
            values,
            originals: (0..count).collect(),
            positions: (0..count).collect(),
        }
    }

    fn take(&mut self, original: usize) -> T {
        let position = std::mem::replace(&mut self.positions[original], usize::MAX);
        self.originals.swap_remove(position);
        if let Some(&moved) = self.originals.get(position) {
            self.positions[moved] = position;
        }
        self.values.swap_remove(position)
    }
}

struct UnitModule {
    /// The assembly, declarations and copied data of the unit.
    references: Module,
    /// The functions the unit owns, in the order of its `owned`; `None` for
    /// one in [`OwnedPartition::copy_sources`].
    functions: Vec<Option<Function>>,
    /// The data the unit owns, in the order of its `owned`.
    data: Vec<Option<DataObject>>,
    private_copies: FxHashSet<String>,
}

impl OwnedPartition {
    /// Takes a pending unit once so its worker can prepare and compile it.
    pub fn take_module(&self, unit: usize) -> Module {
        let UnitModule {
            mut references,
            functions,
            data,
            private_copies,
        } = self.units[unit]
            .lock()
            .expect("backend unit lock poisoned")
            .take()
            .expect("backend unit requested twice or already cached");
        let Unit {
            owned: symbols,
            copied,
            ..
        } = &self.plan.units[unit];
        let copied_functions = copied
            .iter()
            .filter(|&&symbol| symbol < self.function_count)
            .count();
        let mut module = Module {
            assembly: std::mem::take(&mut references.assembly),
            decls: std::mem::take(&mut references.decls),
            functions: Vec::with_capacity(functions.len() + copied_functions),
            data: Vec::with_capacity(data.len() + references.data.len()),
            ..Module::default()
        };
        let (mut functions, mut data) = (functions.into_iter(), data.into_iter());
        for &symbol in symbols {
            let exported = self.plan.exported[symbol];
            if symbol < self.function_count {
                let mut function = functions
                    .next()
                    .expect("one slot for each owned function")
                    .unwrap_or_else(|| self.copy_sources.get(symbol).clone());
                if exported {
                    promote_local_function(&mut function);
                }
                module.functions.push(function);
            } else {
                let mut object = data
                    .next()
                    .flatten()
                    .expect("owned data moves into its unit");
                if exported {
                    promote_local_data(&mut object);
                }
                module.data.push(object);
            }
        }
        for &symbol in copied {
            if symbol < self.function_count {
                module
                    .functions
                    .push(private_copy(self.copy_sources.get(symbol)));
            }
        }
        module.data.append(&mut references.data);
        self.plan
            .finish_module(module, |name| private_copies.contains(name))
    }
}

/// Frees `value` on another thread: a program's definitions take long enough
/// to free that the build should not wait for it.
pub fn release<T: Send + 'static>(value: T) {
    let spawned = std::thread::Builder::new()
        .name("flux release".into())
        .spawn(move || drop(value));
    // Without a thread, the value was dropped with the closure.
    drop(spawned);
}

/// A unit's copy of a function another unit owns. It is private to its unit,
/// even when other objects call the original: Rust gives functions no unique
/// address.
fn private_copy(function: &Function) -> Function {
    let mut function = function.clone();
    function.local = true;
    function.hidden = false;
    function.weak_odr = false;
    function
}

/// Placement and hashes for a lowered library whose symbol graph is unchanged.
pub struct PartitionPlan {
    salt: String,
    copies: InlineCopies,
    requested_units: NonZeroUsize,
    has_isolated_function: bool,
    /// The unit that holds the module assembly and what must stay with it.
    /// It follows the requested units and precedes an isolated function's.
    pinned: Option<usize>,
    hashes: OnceLock<KeyHashes>,
    units: Vec<Unit>,
    /// The definitions other units refer to.
    exported: Vec<bool>,
    /// The private definitions that other units refer to. They become global,
    /// so each object adds its own suffix, the salt, to their names: two
    /// crates may hold private copies of the same function.
    promoted: FxHashSet<String>,
}

/// A plan for a library with one replaced function at the same index.
pub struct PartitionEdit {
    plan: PartitionPlan,
    function: usize,
}

struct KeyHashes {
    symbols: Vec<[u8; 32]>,
    /// What a unit that refers to a symbol reads of it.
    declared: Vec<[u8; 32]>,
    declarations: Vec<[u8; 32]>,
}

/// What one unit contains. Functions come first in the numbering of symbols,
/// then data objects.
#[derive(Default)]
struct Unit {
    owned: Vec<usize>,
    copied: Vec<usize>,
    declared: Vec<usize>,
    /// Function declarations imported from outside the original module.
    imports: Vec<usize>,
}

impl<'a> Partition<'a> {
    /// Returns `None` for a module whose definitions must stay together: one
    /// with debug information, or with assembly that builds symbol names.
    ///
    /// `salt` tells this object's units from those of the other objects of a
    /// program; private definitions that other units refer to get it as a
    /// suffix.
    pub fn new(
        module: &'a Module,
        hints: &'a CallHints,
        count: NonZeroUsize,
        copies: InlineCopies,
        salt: &str,
    ) -> Option<Self> {
        Self::with_isolated(module, hints, count, copies, salt, None, false, None, None)
    }

    /// Like [`Partition::new`], and splits each unit that holds more than
    /// `limit` values into several, so that no unit takes much longer to
    /// compile than the others. The extra units follow the requested ones.
    pub fn balanced(
        module: &'a Module,
        hints: &'a CallHints,
        count: NonZeroUsize,
        copies: InlineCopies,
        salt: &str,
        limit: usize,
    ) -> Option<Self> {
        Self::with_isolated(
            module,
            hints,
            count,
            copies,
            salt,
            None,
            false,
            Some(limit),
            None,
        )
    }

    /// Like [`Partition::new`] or, with a `limit`, [`Partition::balanced`],
    /// for a whole program. Definitions that `lowered` holds only a summary
    /// of are placed and hashed from the summary, and when the program
    /// records summaries, [`Partition::table`] gives those of this build.
    pub fn of_program(
        lowered: &'a crate::LoweredCrate,
        count: NonZeroUsize,
        copies: InlineCopies,
        salt: &str,
        limit: Option<usize>,
    ) -> Option<Self> {
        Self::with_isolated(
            &lowered.module,
            &lowered.call_hints,
            count,
            copies,
            salt,
            None,
            false,
            limit,
            Some(lowered),
        )
    }

    /// Keep the Rust entry function out of the units holding the generic
    /// instances it calls. Reserve one of the requested units for it.
    pub fn with_separate_entry(
        lowered: &'a crate::LoweredCrate,
        count: NonZeroUsize,
        copies: InlineCopies,
        salt: &str,
    ) -> Option<Self> {
        let entry = lowered
            .rust_entry
            .as_deref()
            .filter(|_| count.get() > 1)
            .and_then(|name| lowered.module.functions.iter().position(|f| f.name == name));
        Self::with_separate_function(lowered, count, copies, salt, entry)
    }

    /// Reserve the final unit for the function edited since the last check.
    pub fn with_separate_edit(
        lowered: &'a crate::LoweredCrate,
        count: NonZeroUsize,
        copies: InlineCopies,
        salt: &str,
    ) -> Option<Self> {
        let name = lowered.edited_symbol.as_deref()?;
        let edited = lowered
            .module
            .functions
            .iter()
            .position(|f| f.name == name)?;
        Self::with_separate_function(lowered, count, copies, salt, Some(edited))
    }

    fn with_separate_function(
        lowered: &'a crate::LoweredCrate,
        count: NonZeroUsize,
        copies: InlineCopies,
        salt: &str,
        isolated: Option<usize>,
    ) -> Option<Self> {
        let shared = NonZeroUsize::new(count.get() - usize::from(isolated.is_some()))?;
        let mut partition = Self::with_isolated(
            &lowered.module,
            &lowered.call_hints,
            shared,
            copies,
            salt,
            isolated,
            lowered.edited_symbol.is_some() && lowered.edited_symbol != lowered.rust_entry,
            None,
            None,
        )?;
        partition.plan.requested_units = count;
        Some(partition)
    }

    #[allow(clippy::too_many_arguments)]
    fn with_isolated(
        module: &'a Module,
        hints: &'a CallHints,
        count: NonZeroUsize,
        copies: InlineCopies,
        salt: &str,
        isolated: Option<usize>,
        group_callees: bool,
        limit: Option<usize>,
        program: Option<&'a crate::LoweredCrate>,
    ) -> Option<Self> {
        if has_debug_info(module) {
            return None;
        }
        let summaries = program.and_then(|program| program.summaries());
        // A summary records whether an unoptimized unit copies a function.
        if summaries.is_some() && (copies.instructions != 0 || copies.templates) {
            return None;
        }
        let summary = |symbol: usize| summaries.and_then(|summaries| summaries.entry(symbol));
        let has = |symbol: usize, flag: u8| {
            summary(symbol).map(|entry| summaries.is_some_and(|s| s.table.has(entry, flag)))
        };
        let assembly = AssemblyNames::scan(&module.assembly)?;
        let functions = module.functions.len();
        let symbols = functions + module.data.len();
        let name = |symbol: usize| match symbol.checked_sub(functions) {
            None => module.functions[symbol].name.as_str(),
            Some(data) => module.data[data].name.as_str(),
        };
        let indices: FxHashMap<&str, usize> =
            (0..symbols).map(|symbol| (name(symbol), symbol)).collect();
        let decl_indices: FxHashMap<&str, u32> = module
            .decls
            .iter()
            .enumerate()
            .map(|(index, decl)| (decl.name.as_str(), index as u32))
            .collect();
        let (references, decls): (Vec<Vec<usize>>, Vec<Vec<u32>>) = parallel(symbols, |symbol| {
            let mut references = Vec::new();
            let mut decls = Vec::new();
            if let (Some(entry), Some(summaries)) = (summary(symbol), summaries) {
                let table = &summaries.table;
                for &target in table.references(entry) {
                    let (index, slots) = match (target as usize).checked_sub(table.definitions()) {
                        None => (target as usize, &summaries.symbols),
                        Some(decl) => (decl, &summaries.decls),
                    };
                    match slots.get(index) {
                        Some(&slot) if slot != summary::ABSENT => {
                            if (target as usize) < table.definitions() {
                                references.push(slot as usize);
                            } else {
                                decls.push(slot);
                            }
                        }
                        _ => {}
                    }
                }
            } else {
                let mut add = |name: &str| {
                    if let Some(&index) = indices.get(name) {
                        references.push(index);
                    } else if let Some(&decl) = decl_indices.get(name) {
                        decls.push(decl);
                    }
                };
                match symbol.checked_sub(functions) {
                    None => function_references(&module.functions[symbol]).for_each(&mut add),
                    Some(data) => data_references(&module.data[data]).for_each(&mut add),
                }
            }
            references.sort_unstable();
            references.dedup();
            decls.sort_unstable();
            decls.dedup();
            (references, decls)
        })
        .into_iter()
        .unzip();
        let is_local = |symbol: usize| {
            has(symbol, summary::LOCAL).unwrap_or_else(|| match symbol.checked_sub(functions) {
                None => module.functions[symbol].local,
                Some(data) => module.data[data].local,
            })
        };
        let is_external = |symbol: usize| {
            has(symbol, summary::EXTERNAL).unwrap_or_else(|| {
                symbol
                    .checked_sub(functions)
                    .is_some_and(|data| module.data[data].init.is_none())
            })
        };
        let special = |symbol: usize| {
            has(symbol, summary::SPECIAL).unwrap_or_else(|| is_special(module, symbol))
        };
        let pins = Pins::find(
            module,
            &assembly,
            &references,
            &decls,
            &name,
            &special,
            &is_local,
            &is_external,
        );
        // Every executable of a package repeats most of what it takes from
        // the libraries. Units that hold none of the executable's own code
        // come out equal there, and compile once for all of them.
        let own = program
            .and_then(|program| program.own.as_ref())
            .map(|own| own_symbols(own, &references, functions, &name));
        // Instances of library code for the executable's types have units
        // apart from those of the code it contains, which edits change.
        let (mut written, mut instances) = (0usize, 0usize);
        for symbol in (0..functions).filter(|&it| own.as_ref().is_some_and(|own| own[it])) {
            match source_group(name(symbol)) {
                Some(_) => written += 1,
                None => instances += 1,
            }
        }
        let own_functions = written + instances;
        let own_units = |functions: usize, per_unit: usize| {
            let units = functions.div_ceil(per_unit);
            NonZeroUsize::new(units).map(|units| {
                let units = units.checked_next_power_of_two().unwrap_or(units);
                units.min(count)
            })
        };
        let written_units = own_units(written, WRITTEN_PER_OWN_UNIT);
        let instance_units = own_units(instances, INSTANCES_PER_OWN_UNIT);
        let first_instances = count.get() + written_units.map_or(0, NonZeroUsize::get);
        let placed = first_instances + instance_units.map_or(0, NonZeroUsize::get);
        // Whether an executable's own unit holds `symbol`.
        let is_own = |symbol: usize| own_functions > 0 && own.as_ref().is_some_and(|o| o[symbol]);
        let spread_written = |key: &str| match (written_units, instance_units) {
            (Some(units), _) => count.get() + spread(key, units),
            (None, Some(units)) => first_instances + spread(key, units),
            (None, None) => spread(key, count),
        };
        let spread_instance = |key: &str| match instance_units {
            Some(units) => first_instances + spread(key, units),
            None => spread_written(key),
        };
        let pinned_unit = pins.any.then_some(placed);
        let copied_data = |symbol: usize| {
            !pins.pinned[symbol]
                && has(symbol, summary::COPIED).unwrap_or_else(|| {
                    symbol
                        .checked_sub(functions)
                        .is_some_and(|data| is_copied_constant(&module.data[data]))
                })
        };
        let weight = |symbol: usize| match (summary(symbol), summaries) {
            (Some(entry), Some(summaries)) => summaries.table.weights[entry] as usize,
            _ => module.functions[symbol].num_values(),
        };
        let groups: Vec<Option<usize>> = parallel(symbols, |symbol| {
            source_group(name(symbol)).map(|group| match is_own(symbol) {
                true => spread_written(group),
                false => spread(group, count),
            })
        });
        let by_name = |symbol: usize| match is_own(symbol) {
            true => spread_instance(placement_key(name(symbol))),
            false => spread(placement_key(name(symbol)), count),
        };
        // What the executable's own code uses has no effect on the place of
        // a shared definition.
        let counts = |user: usize, target: usize| is_own(target) || !is_own(user);
        let (mut home, mut users) = place(&references, &groups, copied_data, counts, by_name);
        if copies.spread {
            // One entry point can pull thousands of generic instances into
            // the same unit, and each edit of it compiles them all. Keep
            // balanced groups together: scattering their callees duplicates
            // symbol strings and relocations across units.
            let mut load = vec![0; placed];
            for &unit in &home[..functions] {
                load[unit] += 1;
            }
            let limit = 2 * (functions - own_functions).div_ceil(count.get());
            let own_limit = 2 * INSTANCES_PER_OWN_UNIT;
            for (symbol, unit) in home[..functions].iter_mut().enumerate() {
                let limit = if *unit < count.get() {
                    limit
                } else {
                    own_limit
                };
                if load[*unit] > limit && groups[symbol].is_none() {
                    *unit = by_name(symbol);
                }
            }
        }
        let isolated_unit = placed + usize::from(pins.any);
        let mut units = isolated_unit + usize::from(isolated.is_some());
        if let Some(limit) = limit.filter(|_| isolated.is_none()) {
            // A group's instances follow it, so a few groups can fill a unit
            // many times the size of the others: one edit then compiles it
            // all, and a clean build waits for it. Split such a unit by the
            // module or type of each function. Instances again follow their
            // users, and what several parts use stays among those parts.
            let mut load = vec![0usize; placed];
            for (function, &unit) in home[..functions].iter().enumerate() {
                load[unit] += weight(function);
            }
            let mut first = units;
            let parts: Vec<(usize, usize)> = load
                .iter()
                .map(|&load| {
                    let parts = load.div_ceil(limit.max(1)).clamp(1, MAX_UNIT_PARTS);
                    let entry = (parts, first);
                    first += parts - 1;
                    entry
                })
                .collect();
            if first > units {
                let part = |unit: usize, key: &str| {
                    let (parts, first) = parts[unit];
                    match part_of(key, parts) {
                        0 => unit,
                        part => first + part - 1,
                    }
                };
                let groups: Vec<Option<usize>> = parallel(symbols, |symbol| {
                    groups[symbol].map(|unit| part(unit, module_path(name(symbol))))
                });
                let whole = &home;
                let among_parts = |symbol: usize| part(whole[symbol], placement_key(name(symbol)));
                let (split, split_users) =
                    place(&references, &groups, copied_data, counts, among_parts);
                home = split;
                users = split_users;
                units = first;
            }
        }
        if let Some(function) = isolated {
            home[function] = isolated_unit;
            // Keep the private instances of a checked edit with their sole
            // caller. The entry and library partitions keep their old owners.
            if group_callees && copies.instructions == 0 && !copies.templates {
                for &target in &references[function] {
                    if users[target] == (1, function)
                        && let Some(callee) = module.functions.get(target)
                        && callee.hidden
                        && callee.weak_odr
                        && is_small(callee, 64)
                    {
                        home[target] = isolated_unit;
                    }
                }
            }
        }
        drop(users);
        // Last, so that no placement rule moves a pinned definition.
        if let Some(unit) = pinned_unit {
            for (symbol, home) in home.iter_mut().enumerate() {
                if pins.pinned[symbol] {
                    *home = unit;
                }
            }
        }
        // A personality is named, never called, so a copy has nothing to
        // inline into. Each copy would also be one more personality of the
        // image, which has three compact unwind slots for them.
        let personalities: FxHashSet<&str> = (module.functions.iter())
            .filter_map(|function| function.personality.as_deref())
            .collect();
        let small: Vec<bool> = parallel(functions, |symbol| {
            if let Some(small) = has(symbol, summary::SMALL) {
                return small && !pins.pinned[symbol];
            }
            let function = &module.functions[symbol];
            let template = groups[symbol].is_none() || function.attrs.inlinehint;
            !pins.pinned[symbol]
                && !personalities.contains(function.name.as_str())
                && (is_small(function, copies.instructions)
                    || (copies.templates
                        && template
                        && is_small(
                            function,
                            copies.instructions.max(MAX_TEMPLATE_COPY_INSTRUCTIONS),
                        )))
        });
        let mut owned: Vec<Vec<usize>> = (0..units).map(|_| Vec::new()).collect();
        for (symbol, &unit) in home.iter().enumerate() {
            if !copied_data(symbol) && !is_external(symbol) {
                owned[unit].push(symbol);
            }
        }
        let units: Vec<Unit> = parallel(units, |unit| {
            let mut owned = owned[unit].clone();
            // Pinned definitions keep the module's order, which decides the
            // order of constructors and of the items of a section.
            if pinned_unit != Some(unit) {
                owned.sort_unstable_by_key(|&symbol| name(symbol));
            }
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
            let imports = unit_imports(module, &decls, owned.iter().chain(&copied).copied());
            Unit {
                owned,
                copied,
                declared,
                imports,
            }
        });
        let mut exported = vec![false; symbols];
        for (index, unit) in units.iter().enumerate() {
            for &symbol in &unit.declared {
                // Assembly names a private symbol as written, so no other
                // unit may need it under a promoted name. Pinning its users
                // rules this out.
                if pins.private[symbol] && pinned_unit != Some(index) {
                    return None;
                }
                exported[symbol] = true;
            }
        }
        let promoted = parallel(symbols, |symbol| {
            (exported[symbol] && is_local(symbol)).then(|| name(symbol).to_owned())
        })
        .into_iter()
        .flatten()
        .collect();
        Some(Self {
            module,
            hints,
            summaries,
            graph: program
                .is_some_and(|program| program.records_summaries())
                .then_some(Graph { references, decls }),
            plan: PartitionPlan {
                salt: salt.to_owned(),
                copies,
                requested_units: count,
                has_isolated_function: isolated.is_some(),
                pinned: pinned_unit,
                hashes: OnceLock::new(),
                units,
                exported,
                promoted,
            },
        })
    }

    /// Reuses placement when lowering proved the edited function has the same
    /// symbol, linkage and references. Rehashes just that definition.
    /// When requested, moves a function out of a unit with at least
    /// `isolate_at` definitions for later edits.
    pub fn after_edit(
        module: &'a Module,
        hints: &'a CallHints,
        count: NonZeroUsize,
        copies: InlineCopies,
        salt: &str,
        edit: PartitionEdit,
        isolate_at: Option<usize>,
    ) -> Option<Self> {
        let PartitionEdit { mut plan, function } = edit;
        if plan.requested_units != count || plan.copies != copies || plan.salt != salt {
            return None;
        }
        if let Some(hashes) = plan.hashes.get_mut() {
            hashes.symbols[function] = hash_function(&module.functions[function], hints);
            hashes.declared[function] = hash_function_declaration(&module.functions[function]);
        }
        if let Some(minimum) = isolate_at
            && !plan.has_isolated_function
            && !is_small(&module.functions[function], 0)
            && plan
                .units
                .iter()
                .any(|unit| unit.owned.len() >= minimum && unit.owned.contains(&function))
        {
            let mut partition = Self::with_isolated(
                module,
                hints,
                count,
                copies,
                salt,
                Some(function),
                false,
                None,
                None,
            )?;
            partition.plan.hashes = plan.hashes;
            return Some(partition);
        }
        Some(Self {
            module,
            hints,
            plan,
            summaries: None,
            graph: None,
        })
    }

    /// No other unit contains a copy of the last unit's entry function.
    pub fn isolates_entry_of(&self, lowered: &crate::LoweredCrate) -> bool {
        if !self.plan.has_isolated_function {
            return false;
        }
        let Some((last, rest)) = self.plan.units.split_last() else {
            return false;
        };
        let [entry] = last.owned.as_slice() else {
            return false;
        };
        *entry < self.module.functions.len()
            && Some(&self.module.functions[*entry].name) == lowered.rust_entry.as_ref()
            && !self.module.functions[*entry].local
            && rest.iter().all(|unit| !unit.copied.contains(entry))
    }

    pub fn into_plan(self) -> PartitionPlan {
        self.plan
    }

    pub fn len(&self) -> usize {
        self.plan.units.len()
    }

    pub fn is_empty(&self) -> bool {
        self.plan.units.is_empty()
    }

    /// The size of `unit`, which its compile time roughly follows.
    pub fn weight(&self, unit: usize) -> usize {
        let Unit { owned, copied, .. } = &self.plan.units[unit];
        let symbols = owned.iter().chain(copied);
        symbols
            .filter(|&&symbol| symbol < self.module.functions.len())
            .map(|&symbol| {
                let summary = self
                    .summaries
                    .and_then(|summaries| Some((summaries, summaries.entry(symbol)?)));
                match summary {
                    Some((summaries, entry)) => summaries.table.weights[entry] as usize,
                    None => self.module.functions[symbol].num_values(),
                }
            })
            .sum()
    }

    /// The names of the definitions `unit` owns.
    #[cfg(test)]
    pub(crate) fn module_names(&self, unit: usize) -> impl Iterator<Item = &str> {
        let functions = self.module.functions.len();
        let owned = self.plan.units[unit].owned.iter();
        owned.map(move |&symbol| match symbol.checked_sub(functions) {
            None => self.module.functions[symbol].name.as_str(),
            Some(data) => self.module.data[data].name.as_str(),
        })
    }

    /// How many functions `unit` owns and how many it copies.
    pub fn function_counts(&self, unit: usize) -> (usize, usize) {
        let Unit { owned, copied, .. } = &self.plan.units[unit];
        let functions = self.module.functions.len();
        let count = |symbols: &[usize]| symbols.iter().filter(|&&s| s < functions).count();
        (count(owned), count(copied))
    }

    /// What a later build needs of each definition to place and hash it
    /// without its body, for a program that records summaries.
    pub(crate) fn table(&self) -> Option<summary::Table> {
        let graph = self.graph.as_ref()?;
        let hashes = self.key_hashes();
        let module = self.module;
        let functions = module.functions.len();
        let symbols = functions + module.data.len();
        let entry = |symbol: usize| {
            let summaries = self.summaries?;
            Some((&summaries.table, summaries.entry(symbol)?))
        };
        let mut table = summary::Table::default();
        for function in &module.functions {
            table.names.push(&function.name);
        }
        for object in &module.data {
            table.names.push(&object.name);
        }
        for decl in &module.decls {
            table.names.push(&decl.name);
        }
        (table.flags, table.weights) = parallel(symbols, |symbol| {
            if let Some((table, entry)) = entry(symbol) {
                return (table.flags[entry], table.weights[entry]);
            }
            let flag = |set: bool, flag: u8| if set { flag } else { 0 };
            let special = flag(is_special(module, symbol), summary::SPECIAL);
            match symbol.checked_sub(functions) {
                None => {
                    let function = &module.functions[symbol];
                    let flags = flag(function.local, summary::LOCAL)
                        | flag(is_small(function, 0), summary::SMALL)
                        | special;
                    (flags, function.num_values().min(u32::MAX as usize) as u32)
                }
                Some(data) => {
                    let object = &module.data[data];
                    let flags = summary::DATA
                        | flag(object.local, summary::LOCAL)
                        | flag(is_copied_constant(object), summary::COPIED)
                        | flag(object.init.is_none(), summary::EXTERNAL)
                        | special;
                    (flags, 0)
                }
            }
        })
        .into_iter()
        .unzip();
        table.hashes.clone_from(&hashes.symbols);
        table.declarations.clone_from(&hashes.declared);
        for (references, decls) in graph.references.iter().zip(&graph.decls) {
            let targets = references.iter().map(|&symbol| symbol as u32);
            let decls = decls.iter().map(|&decl| symbols as u32 + decl);
            table.references.extend(targets.chain(decls));
            table.reference_ends.push(table.references.len() as u32);
        }
        Some(table)
    }

    /// [`Partition::key`] of every unit.
    pub fn keys(&self) -> Vec<[u8; 32]> {
        let hashes = self.key_hashes();
        parallel(self.plan.units.len(), |unit| self.unit_key(unit, hashes))
    }

    /// Identifies everything that [`Partition::module`] puts in `unit`.
    pub fn key(&self, unit: usize) -> [u8; 32] {
        self.unit_key(unit, self.key_hashes())
    }

    fn key_hashes(&self) -> &KeyHashes {
        // Some library builds split the module without an object cache.
        self.plan.hashes.get_or_init(|| {
            let module = self.module;
            let functions = module.functions.len();
            let entry = |symbol: usize| {
                let summaries = self.summaries?;
                Some((&summaries.table, summaries.entry(symbol)?))
            };
            let symbols = parallel(functions + module.data.len(), |symbol| {
                if let Some((table, entry)) = entry(symbol) {
                    return table.hashes[entry];
                }
                match symbol.checked_sub(functions) {
                    None => hash_function(&module.functions[symbol], self.hints),
                    Some(data) => hash_data_digest(&module.data[data]),
                }
            });
            let declared = parallel(functions + module.data.len(), |symbol| {
                if let Some((table, entry)) = entry(symbol) {
                    return table.declarations[entry];
                }
                match symbol.checked_sub(functions) {
                    None => hash_function_declaration(&module.functions[symbol]),
                    Some(data) => hash_data_declaration(&module.data[data]),
                }
            });
            let declarations = module
                .decls
                .iter()
                .map(|decl| {
                    let mut hasher = ShaHasher::default();
                    hash_decl(&mut hasher, decl);
                    hasher.finish_digest()
                })
                .collect();
            KeyHashes {
                symbols,
                declared,
                declarations,
            }
        })
    }

    fn unit_key(&self, unit: usize, hashes: &KeyHashes) -> [u8; 32] {
        let Unit {
            owned,
            copied,
            declared,
            imports,
        } = &self.plan.units[unit];
        let functions = self.module.functions.len();
        let mut hasher = ShaHasher::default();
        hasher.write_str(&self.plan.salt);
        let assembly = match self.plan.pinned {
            Some(pinned) if pinned == unit => self.module.assembly.as_slice(),
            _ => &[],
        };
        (assembly.len() as u64).hash(&mut hasher);
        for text in assembly {
            hasher.write_str(text);
        }
        (imports.len() as u64).hash(&mut hasher);
        for &import in imports {
            hasher.update(&hashes.declarations[import]);
        }
        for &symbol in owned {
            hasher.write_bool(self.plan.exported[symbol]);
            hasher.update(&hashes.symbols[symbol]);
        }
        hasher.update(&[2]);
        for &symbol in copied {
            hasher.update(&hashes.symbols[symbol]);
        }
        hasher.update(&[3]);
        for &symbol in declared {
            let name = match symbol.checked_sub(functions) {
                None => {
                    hasher.update(&[0]);
                    self.module.functions[symbol].name.as_str()
                }
                Some(data) => {
                    hasher.update(&[1]);
                    self.module.data[data].name.as_str()
                }
            };
            hasher.write_bool(self.plan.promoted.contains(name));
            hasher.update(&hashes.declared[symbol]);
        }
        hasher.finish_digest()
    }

    /// Builds `unit` as a module of its own.
    pub fn module(&self, unit: usize) -> Module {
        let functions = self.module.functions.len();
        let mut module = Module::default();
        if self.plan.pinned == Some(unit) {
            module.assembly.clone_from(&self.module.assembly);
        }
        self.plan.add_owned(
            &mut module,
            unit,
            functions,
            |index| self.module.functions[index].clone(),
            |index| self.module.data[index].clone(),
        );
        self.plan
            .add_references(&mut module, self.module, unit, true);
        let names: FxHashSet<_> = self.plan.private_copy_names(self.module, unit).collect();
        self.plan.finish_module(module, |name| names.contains(name))
    }
}

impl PartitionPlan {
    /// The symbols whose definitions the modules of `units` hold, and the
    /// symbols those modules only declare.
    pub fn definitions_read_by(
        &self,
        units: impl Iterator<Item = usize>,
    ) -> (Vec<usize>, Vec<usize>) {
        let (mut held, mut declared) = (Vec::new(), Vec::new());
        for unit in units {
            let unit = &self.units[unit];
            held.extend(unit.owned.iter().chain(&unit.copied));
            declared.extend(&unit.declared);
        }
        held.sort_unstable();
        held.dedup();
        declared.sort_unstable();
        declared.dedup();
        (held, declared)
    }

    /// Prepares pending units from the module used to build this plan: each
    /// takes the definitions it owns. Definitions that only cached units own
    /// are released on another thread.
    pub fn move_modules(
        self,
        source: Module,
        pending: impl Iterator<Item = usize>,
    ) -> OwnedPartition {
        let pending: Vec<_> = pending.collect();
        let function_count = source.functions.len();
        let prepare = |unit| {
            let mut references = Module::default();
            if self.pinned == Some(unit) {
                references.assembly.clone_from(&source.assembly);
            }
            self.add_references(&mut references, &source, unit, false);
            let private_copies = self
                .private_copy_names(&source, unit)
                .map(str::to_owned)
                .collect();
            (references, private_copies)
        };
        let prepared = if pending.len() > 1 {
            parallel(pending.len(), |index| prepare(pending[index]))
        } else {
            pending.iter().copied().map(prepare).collect()
        };
        let mut is_copy_source = vec![false; function_count];
        let mut copied = 0;
        for &unit in &pending {
            for &symbol in &self.units[unit].copied {
                if let Some(source) = is_copy_source.get_mut(symbol)
                    && !*source
                {
                    *source = true;
                    copied += 1;
                }
            }
        }
        // Where each definition goes: its pending unit, and its place among
        // the functions or the data that unit owns.
        let mut slots: Vec<Option<(usize, usize)>> = vec![None; function_count + source.data.len()];
        let mut owned_functions: Vec<Vec<Option<Function>>> =
            (0..self.units.len()).map(|_| Vec::new()).collect();
        let mut owned_data: Vec<Vec<Option<DataObject>>> =
            (0..self.units.len()).map(|_| Vec::new()).collect();
        for &unit in &pending {
            let (mut functions, mut data) = (0, 0);
            for &symbol in &self.units[unit].owned {
                let count = if symbol < function_count {
                    &mut functions
                } else {
                    &mut data
                };
                slots[symbol] = Some((unit, *count));
                *count += 1;
            }
            owned_functions[unit].resize_with(functions, || None);
            owned_data[unit].resize_with(data, || None);
        }
        let Module {
            functions, data, ..
        } = source;
        // From the last definition, so that a build that takes them all
        // moves each one once.
        let mut data = DefinitionSlots::new(data);
        for object in (0..data.positions.len()).rev() {
            if let Some((unit, slot)) = slots[function_count + object] {
                owned_data[unit][slot] = Some(data.take(object));
            }
        }
        let mut functions = DefinitionSlots::new(functions);
        let mut copy_sources = CopySources {
            functions: Vec::with_capacity(copied),
            indices: vec![CopySources::ABSENT; function_count],
        };
        for symbol in (0..function_count).rev() {
            if is_copy_source[symbol] {
                copy_sources.indices[symbol] = copy_sources.functions.len() as u32;
                copy_sources.functions.push(functions.take(symbol));
            } else if let Some((unit, slot)) = slots[symbol] {
                owned_functions[unit][slot] = Some(functions.take(symbol));
            }
        }
        let mut units: Vec<_> = (0..self.units.len()).map(|_| None).collect();
        for (&unit, (references, private_copies)) in pending.iter().zip(prepared) {
            units[unit] = Some(UnitModule {
                references,
                functions: std::mem::take(&mut owned_functions[unit]),
                data: std::mem::take(&mut owned_data[unit]),
                private_copies,
            });
        }
        // What is left belongs to units with a cached object.
        if !functions.values.is_empty() || !data.values.is_empty() {
            release((functions, data));
        }
        OwnedPartition {
            plan: self,
            function_count,
            copy_sources,
            units: units.into_iter().map(Mutex::new).collect(),
        }
    }

    fn add_owned(
        &self,
        module: &mut Module,
        unit: usize,
        functions: usize,
        mut own_function: impl FnMut(usize) -> Function,
        mut own_data: impl FnMut(usize) -> DataObject,
    ) {
        for &symbol in &self.units[unit].owned {
            let exported = self.exported[symbol];
            match symbol.checked_sub(functions) {
                None => {
                    let mut function = own_function(symbol);
                    if exported {
                        promote_local_function(&mut function);
                    }
                    module.functions.push(function);
                }
                Some(data) => {
                    let mut object = own_data(data);
                    if exported {
                        promote_local_data(&mut object);
                    }
                    module.data.push(object);
                }
            }
        }
    }

    /// Adds what `unit` refers to and does not own: declarations, copied
    /// data and, with `function_copies`, copied functions.
    fn add_references(
        &self,
        module: &mut Module,
        source: &Module,
        unit: usize,
        function_copies: bool,
    ) {
        let functions = source.functions.len();
        let Unit {
            copied,
            declared,
            imports,
            ..
        } = &self.units[unit];
        module
            .decls
            .extend(imports.iter().map(|&i| source.decls[i].clone()));
        for &symbol in copied {
            match symbol.checked_sub(functions) {
                None if function_copies => module
                    .functions
                    .push(private_copy(&source.functions[symbol])),
                None => {}
                Some(data) => module.data.push(source.data[data].clone()),
            }
        }
        for &symbol in declared {
            match symbol.checked_sub(functions) {
                None => module.decls.push(declare(&source.functions[symbol])),
                Some(data) => module.data.push(declare_data(&source.data[data])),
            }
        }
    }

    // A unit's copy of a promoted definition keeps the private name.
    fn private_copy_names<'a>(
        &'a self,
        source: &'a Module,
        unit: usize,
    ) -> impl Iterator<Item = &'a str> {
        self.units[unit]
            .copied
            .iter()
            .map(|&symbol| match symbol.checked_sub(source.functions.len()) {
                None => source.functions[symbol].name.as_str(),
                Some(data) => source.data[data].name.as_str(),
            })
            .filter(|name| self.promoted.contains(*name))
    }

    fn finish_module(&self, mut module: Module, private_copy: impl Fn(&str) -> bool) -> Module {
        rename(&mut module, |name| {
            (self.promoted.contains(name) && !private_copy(name))
                .then(|| format!("{name}.{}", self.salt))
        });
        module.sync_function_attrs();
        module
    }

    pub(crate) fn edit(
        self,
        function: usize,
        before: &Function,
        after: &Function,
    ) -> Option<PartitionEdit> {
        let copies = self.copies;
        // The debug planner copies data and always-inline definitions. For
        // other policies an edit can move a body across the copy threshold.
        (copies.instructions == 0 && !copies.templates && is_small(before, 0) == is_small(after, 0))
            .then_some(PartitionEdit {
                plan: self,
                function,
            })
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
/// its only user. `spread` places the rest. A symbol that refers to another is
/// a user of it if `counts` says so.
fn place(
    references: &[Vec<usize>],
    groups: &[Option<usize>],
    copied: impl Fn(usize) -> bool + Sync,
    counts: impl Fn(usize, usize) -> bool,
    spread: impl Fn(usize) -> usize + Sync,
) -> (Vec<usize>, Vec<(usize, usize)>) {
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
            if !counts(symbol, target) {
                continue;
            }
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
            if target != symbol && counts(symbol, target) {
                user[target] = (user[target].0 + 1, symbol);
            }
        }
    }
    let home = parallel(references.len(), |start| {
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
        spread(symbol)
    });
    (home, user)
}

/// How many instances that name the executable's crate a unit of them holds,
/// on average. The number of units doubles when there are more, so that an
/// edit seldom moves functions between units.
const INSTANCES_PER_OWN_UNIT: usize = 32;

/// The same for the ordinary functions of the crate. Each can copy hundreds of
/// library functions for inlining, and an edit compiles them again.
const WRITTEN_PER_OWN_UNIT: usize = 8;

/// Which symbols belong to the executable's own crate: the definitions that
/// name it, and the generated functions and constants that refer to one of
/// those or that nothing else uses.
fn own_symbols<'n>(
    own: &OwnDefinitions,
    references: &[Vec<usize>],
    functions: usize,
    name: &impl Fn(usize) -> &'n str,
) -> Vec<bool> {
    let mut is_own = own.functions.clone();
    is_own.resize(references.len(), false);
    // Functions and statics whose crates are known. The rest is generated.
    let mut settled = vec![false; references.len()];
    settled[..own.functions.len()].fill(true);
    for symbol in functions..references.len() {
        if own.statics.contains(name(symbol)) {
            is_own[symbol] = true;
            settled[symbol] = true;
        } else if own.shared_statics.contains(name(symbol)) {
            settled[symbol] = true;
        }
    }
    loop {
        let mut changed = false;
        for symbol in own.functions.len()..references.len() {
            if !settled[symbol] && references[symbol].iter().any(|&target| is_own[target]) {
                is_own[symbol] = true;
                settled[symbol] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut used = vec![false; references.len()];
    for targets in references {
        for &target in targets {
            used[target] = true;
        }
    }
    let mut pending: Vec<usize> = (0..references.len())
        .filter(|&symbol| !is_own[symbol] && (settled[symbol] || !used[symbol]))
        .collect();
    for &symbol in &pending {
        settled[symbol] = true;
    }
    while let Some(symbol) = pending.pop() {
        for &target in &references[symbol] {
            if !settled[target] {
                settled[target] = true;
                pending.push(target);
            }
        }
    }
    for symbol in 0..references.len() {
        is_own[symbol] |= !settled[symbol];
    }
    is_own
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
        if rest.starts_with('E') && is_instance_hash(segment) {
            return None;
        }
        segments += 1;
        if segments == 2 {
            end = symbol.len() - rest.len();
        }
    }
    (end > 0).then(|| &symbol[..end])
}

/// The module or type that holds an ordinary function: its symbol without
/// the function's name and identity. Never shorter than [`source_group`].
fn module_path(symbol: &str) -> &str {
    let Some(mut rest) = symbol.strip_prefix("_ZN") else {
        return symbol;
    };
    let mut ends = Vec::new();
    while !rest.starts_with('E') {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let Some(length) = rest[..digits].parse::<usize>().ok() else {
            return symbol;
        };
        let Some(after) = rest.get(digits + length..) else {
            return symbol;
        };
        rest = after;
        ends.push(symbol.len() - rest.len());
    }
    match ends.len() {
        0..=1 => symbol,
        2..=4 => &symbol[..ends[1]],
        segments => &symbol[..ends[segments - 3]],
    }
}

/// How many units one overloaded unit splits into at most.
const MAX_UNIT_PARTS: usize = 16;

/// Which part of a split unit `key` belongs to. Independent of [`spread`],
/// which chose the unit.
fn part_of(key: &str, parts: usize) -> usize {
    if parts <= 1 {
        return 0;
    }
    let hash = crate::digest::digest(key.as_bytes());
    let hash = u64::from_le_bytes(hash[8..16].try_into().expect("eight bytes"));
    (hash % parts as u64) as usize
}

/// What decides the unit of a generic instance that does not follow its
/// users: its name, or for one that names a closure, the closure's owner.
fn placement_key(symbol: &str) -> &str {
    let Some(end) = symbol.rfind('E') else {
        return symbol;
    };
    (["27", "53"].into_iter().zip([26usize, 52]))
        .find_map(|(digits, length)| {
            let start = end.checked_sub(length)?;
            let path = symbol.get(..start)?.strip_suffix(CLOSURE_TAG)?;
            (path.ends_with(digits)).then(|| &symbol[start..start + CLOSURE_OWNER_CHARS])
        })
        .unwrap_or(symbol)
}

/// `h`, or [`CLOSURE_TAG`], and the lowercase base32 digits of a 128-bit hash (whole programs)
/// or a 256-bit one (executables linked with dependency objects).
fn is_instance_hash(segment: &str) -> bool {
    segment
        .strip_prefix(['h', CLOSURE_TAG])
        .is_some_and(|hash| {
            matches!(hash.len(), 26 | 52)
                && hash
                    .bytes()
                    .all(|byte| matches!(byte, b'a'..=b'z' | b'2'..=b'7'))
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

/// From this size, a constant without pointers has one owner.
const SHARED_CONSTANT_BYTES: u64 = 1024;

/// Whether every unit that uses `object` gets a copy of it. Optimization
/// reads constants, so units copy them. A large one without pointers is text
/// or a table that code indexes at run time, and the copies of those were a
/// third of fluxc's constant data: one unit owns it and the others refer to
/// it, like a static.
fn is_copied_constant(object: &DataObject) -> bool {
    has_no_identity(object)
        && object
            .init
            .as_ref()
            .is_some_and(|init| init.has_relocations() || init.size() < SHARED_CONSTANT_BYTES)
}

/// Whether `module` can be split with every unit treated alike.
/// [`Partition`] also splits a module with assembly, sections, constructors
/// or destructors, and keeps those in one unit.
pub(crate) fn can_split_module(module: &Module) -> bool {
    module.assembly.is_empty()
        && !has_debug_info(module)
        && !module.data.iter().any(|object| object.section.is_some())
        && !module
            .functions
            .iter()
            .any(|f| f.attrs.constructor || f.attrs.destructor || f.attrs.section.is_some())
}

fn has_debug_info(module: &Module) -> bool {
    !module.files.is_empty()
        || !module.debug_types.is_empty()
        || !module.debug_globals.is_empty()
        || module.debug_language.is_some()
}

/// The symbols that a module's assembly defines or makes global. Each name
/// is kept as written and without Mach-O's leading underscore.
struct AssemblyNames<'a> {
    texts: &'a [String],
    /// Every four bytes in a row of a text. Most names end in four bytes
    /// that no text has, which saves searching for them.
    windows: FxHashSet<[u8; 4]>,
    /// Labels and assigned symbols.
    defined: FxHashSet<&'a str>,
    /// Operands of `.globl`, `.global` and `.weak`.
    global: FxHashSet<&'a str>,
}

impl<'a> AssemblyNames<'a> {
    /// Returns `None` for assembly that does not write its symbol names out:
    /// macro arguments can build them, and an included file can hold them.
    fn scan(texts: &'a [String]) -> Option<Self> {
        let mut defined = FxHashSet::default();
        let mut global = FxHashSet::default();
        let insert = |names: &mut FxHashSet<&'a str>, name: &'a str| {
            let name = name.trim().trim_matches('"');
            names.insert(name);
            names.extend(name.strip_prefix('_'));
        };
        for text in texts {
            if text.contains('\\') || text.contains(".include") || text.contains(".altmacro") {
                return None;
            }
            for mut statement in text.split(['\n', ';']) {
                statement = statement.trim_start();
                while let Some((label, rest)) = split_label(statement) {
                    insert(&mut defined, label);
                    statement = rest.trim_start();
                }
                let (directive, operands) = statement
                    .split_once(char::is_whitespace)
                    .unwrap_or((statement, ""));
                match directive {
                    ".globl" | ".global" | ".weak" => {
                        for name in operands.split(',') {
                            insert(&mut global, name);
                        }
                    }
                    ".set" | ".equ" | ".equiv" => {
                        insert(&mut defined, operands.split(',').next().unwrap_or(""));
                    }
                    _ => {
                        if let Some((name, _)) = statement.split_once('=') {
                            insert(&mut defined, name);
                        }
                    }
                }
            }
        }
        let windows = texts
            .iter()
            .flat_map(|text| text.as_bytes().windows(4))
            .map(|window| window.try_into().expect("four bytes"))
            .collect();
        Some(Self {
            texts,
            windows,
            defined,
            global,
        })
    }

    /// Whether the text of the assembly contains `name`. Like keel's passes,
    /// this takes any occurrence for a reference.
    fn mentions(&self, name: &str) -> bool {
        name.as_bytes()
            .last_chunk()
            .is_none_or(|end| self.windows.contains(end))
            && self.texts.iter().any(|text| text.contains(name))
    }

    /// Whether the assembly defines `name` for its own object only.
    fn keeps_private(&self, name: &str) -> bool {
        self.defined.contains(name) && !self.global.contains(name)
    }
}

/// Splits `name:` or `"name":` off the start of an assembly statement.
fn split_label(statement: &str) -> Option<(&str, &str)> {
    let end = match statement.strip_prefix('"') {
        Some(quoted) => quoted.find('"')? + 2,
        None => statement
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '$')))
            .filter(|&end| end > 0)?,
    };
    let rest = statement[end..].strip_prefix(':')?;
    Some((&statement[..end], rest))
}

/// What stays in the unit of the module's assembly.
struct Pins {
    /// Definitions placed in that unit, and never copied out of it.
    pinned: Vec<bool>,
    /// Symbols that only that unit can refer to: private definitions that
    /// the assembly names, and data that the assembly keeps private.
    private: Vec<bool>,
    /// Whether the module needs the unit.
    any: bool,
}

impl Pins {
    #[allow(clippy::too_many_arguments)]
    fn find<'n>(
        module: &Module,
        assembly: &AssemblyNames<'_>,
        references: &[Vec<usize>],
        decls: &[Vec<u32>],
        name: &(dyn Fn(usize) -> &'n str + Sync),
        special: &(dyn Fn(usize) -> bool + Sync),
        local: &(dyn Fn(usize) -> bool + Sync),
        external: &(dyn Fn(usize) -> bool + Sync),
    ) -> Self {
        let symbols = references.len();
        let sectioned = (0..symbols).any(special);
        if assembly.texts.is_empty() && !sectioned {
            return Self {
                pinned: vec![false; symbols],
                private: vec![false; symbols],
                any: false,
            };
        }
        let own: Vec<(bool, bool)> = parallel(symbols, |symbol| {
            if external(symbol) {
                // A declaration has no unit of its own.
                return (false, assembly.keeps_private(name(symbol)));
            }
            let mentioned = assembly.mentions(name(symbol));
            (mentioned || special(symbol), mentioned && local(symbol))
        });
        let private_decls: Vec<bool> = module
            .decls
            .iter()
            .map(|decl| assembly.keeps_private(&decl.name))
            .collect();
        let private: Vec<bool> = own.iter().map(|&(_, private)| private).collect();
        // Whoever refers to a private symbol has to share its object.
        let pinned = if !private_decls.contains(&true) && !private.contains(&true) {
            own.iter().map(|&(pinned, _)| pinned).collect()
        } else {
            parallel(symbols, |symbol| {
                own[symbol].0
                    || references[symbol].iter().any(|&target| private[target])
                    || decls[symbol]
                        .iter()
                        .any(|&decl| private_decls[decl as usize])
            })
        };
        Self {
            pinned,
            private,
            any: true,
        }
    }
}

/// Whether a definition is a constructor, a destructor or has a section.
fn is_special(module: &Module, symbol: usize) -> bool {
    match symbol.checked_sub(module.functions.len()) {
        None => {
            let attrs = &module.functions[symbol].attrs;
            attrs.constructor || attrs.destructor || attrs.section.is_some()
        }
        Some(data) => module.data[data].section.is_some(),
    }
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

/// Bring a numeric writer and its helpers into the caller's unit. The
/// inliner checks the actual buffer and the simplified body after the
/// forwarding wrappers have disappeared.
fn float_buffer_writer(f: &Function) -> bool {
    use keel_ir::{CallConv, InstData, Type};
    f.sig.cc == CallConv::Fast
        && matches!(f.sig.params.as_slice(), [x, dst] if x.ty.is_float() && dst.ty == Type::Ptr)
        && matches!(f.sig.returns.as_slice(), [end] if end.ty == Type::Ptr)
        && f.entry_block().is_some_and(|entry| {
            let dst = f.block_params(entry)[1];
            f.layout_insts().take(MAX_TEMPLATE_COPY_INSTRUCTIONS).any(|(_, i)|
                matches!(f.inst_data(i), InstData::Store { addr, flags, .. } if !flags.volatile && f.resolve(*addr) == dst))
        })
}

fn is_small(function: &Function, limit: usize) -> bool {
    let attrs = &function.attrs;
    let limit = if attrs.inlinehint {
        limit.saturating_mul(4)
    } else if (96..MAX_TEMPLATE_COPY_INSTRUCTIONS).contains(&limit) && float_buffer_writer(function)
    {
        // Use the template allowance at the normal release budget (96)
        // and above. Large programs use a smaller copy budget.
        MAX_TEMPLATE_COPY_INSTRUCTIONS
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
        && (attrs.alwaysinline || fits_copy_budget(function, limit))
}

// Vector lowering introduces stack addresses for the inputs and results
// of lane operations. The vector slot pass forwards those values once the
// helper and its caller share a unit. Bound the discount to a quarter of
// the budget and keep the template cap unchanged.
fn fits_copy_budget(function: &Function, limit: usize) -> bool {
    let allowance = (limit / 4).min(MAX_TEMPLATE_COPY_INSTRUCTIONS.saturating_sub(limit));
    let total = function
        .layout_insts()
        .take(limit.saturating_add(allowance).saturating_add(1))
        .count();
    if total <= limit {
        return true;
    }
    if total - limit > allowance || function.num_stack_slots() == 0 {
        return false;
    }
    let mut vector = false;
    let mut addresses = 0;
    for (_, inst) in function.layout_insts() {
        match *function.inst_data(inst) {
            keel_ir::InstData::Load { ty, .. } => {
                vector |= ty.is_vector() && ty.bytes() == Some(16)
            }
            keel_ir::InstData::StackAddr { slot } if function.stack_slot(slot).size == 16 => {
                addresses += 1
            }
            _ => {}
        }
    }
    vector && total - limit <= addresses
}

/// Rust imports are explicit in the IR. Keep other declarations in every
/// unit because the backend can introduce calls to runtime helpers.
fn unit_imports(
    module: &Module,
    decls: &[Vec<u32>],
    definitions: impl Iterator<Item = usize>,
) -> Vec<usize> {
    if module.decls.is_empty() {
        return Vec::new();
    }
    let mut referenced = vec![false; module.decls.len()];
    for symbol in definitions {
        for &decl in &decls[symbol] {
            referenced[decl as usize] = true;
        }
    }
    let mut imports: Vec<_> = module
        .decls
        .iter()
        .enumerate()
        .filter(|&(index, decl)| !decl.name.starts_with("_ZN") || referenced[index])
        .map(|(index, _)| index)
        .collect();
    imports.sort_unstable_by_key(|&index| &module.decls[index].name);
    imports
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

/// The attributes of `function` that hold for a reference from another unit.
/// Its section and its place in the program's start and exit belong to the
/// definition.
fn declared_attrs(function: &Function) -> FunctionAttrs {
    let mut attrs = function.attrs.clone();
    attrs.retain = false;
    attrs.section = None;
    attrs.constructor = false;
    attrs.destructor = false;
    attrs.noninterposable |= function.local;
    attrs
}

fn declare(function: &Function) -> FuncDecl {
    FuncDecl {
        name: function.name.clone(),
        sig: function.sig.clone(),
        attrs: declared_attrs(function),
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

/// What a unit that calls `function` compiles of it.
pub(crate) fn hash_function_declaration(function: &Function) -> [u8; 32] {
    let mut h = ShaHasher::default();
    let attrs = declared_attrs(function);
    hash_decl_parts(&mut h, &function.name, &function.sig, &attrs);
    h.finish_digest()
}

/// What a unit that refers to `object` compiles of it.
pub(crate) fn hash_data_declaration(object: &DataObject) -> [u8; 32] {
    let mut h = ShaHasher::default();
    h.write_str(&object.name);
    h.write_bool(object.thread_local);
    h.write_bool(object.weak);
    h.finish_digest()
}

pub(crate) fn hash_data_digest(object: &DataObject) -> [u8; 32] {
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

pub(crate) fn hash_function(function: &Function, hints: &CallHints) -> [u8; 32] {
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
        spread: false,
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
        let hints = CallHints::default();
        let program = Partition::new(module, &hints, COUNT, COPIES, "0").unwrap();
        (0..program.len()).map(|unit| program.key(unit)).collect()
    }

    #[test]
    fn units_verify_and_define_each_shared_symbol_once() {
        let module = program(1, 2);
        let hints = CallHints::default();
        let program = Partition::new(&module, &hints, COUNT, COPIES, "0").unwrap();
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
        assert!(program.plan.hashes.get().is_none());
    }

    #[test]
    fn a_large_constant_without_pointers_has_one_owner() {
        let mut module = keel_ir::parse(
            "data @__flux_promoted_text = local const align 1 { i64 7 }\n\
             data @__flux_promoted_small = local const align 8 { i64 7 }\n\
             func @_ZN1a1x4tinyE() -> i64 cc(fast) local {\nblock0:\n \
             v0 = symbol_addr @__flux_promoted_text\n v1 = load.i64 v0\n \
             v2 = symbol_addr @__flux_promoted_small\n v3 = load.i64 v2\n v4 = iadd v1, v3\n \
             v5 = iadd v4, v3\n v6 = iadd v5, v1\n return v6\n}\n\
             func @_ZN1b1y3bigE() -> i64 cc(fast) local {\nblock0:\n v0 = call @_ZN1a1x4tinyE()\n \
             v1 = symbol_addr @__flux_promoted_text\n v2 = load.i64 v1\n \
             v3 = symbol_addr @__flux_promoted_small\n v4 = load.i64 v3\n v5 = iadd v0, v2\n \
             v6 = iadd v5, v4\n return v6\n}\n\
             func @_ZN1c1z4mainE() -> i64 {\nblock0:\n v0 = call @_ZN1b1y3bigE()\n return v0\n}\n",
        )
        .unwrap();
        let text = module
            .data
            .iter_mut()
            .find(|object| object.name == "__flux_promoted_text")
            .unwrap();
        text.init.as_mut().unwrap().items =
            vec![DataItem::Bytes(vec![1; SHARED_CONSTANT_BYTES as usize])];
        module.sync_function_attrs();
        let hints = CallHints::default();
        let program = Partition::new(&module, &hints, COUNT, COPIES, "0").unwrap();
        let (mut owners, mut users, mut small) = (0, 0, 0);
        for unit in 0..program.len() {
            let unit = program.module(unit);
            keel_ir::verify_module(&unit).unwrap();
            for object in &unit.data {
                if object.name.starts_with("__flux_promoted_text") {
                    users += 1;
                    if object.init.is_some() {
                        owners += 1;
                        assert!(!object.local && object.hidden, "its users link to it");
                    }
                } else if object.name == "__flux_promoted_small" {
                    small += 1;
                    assert!(
                        object.local && object.init.is_some(),
                        "small ones are copied"
                    );
                }
            }
        }
        assert_eq!(owners, 1);
        assert_eq!((users, small), (2, 2), "two units use both constants");
    }

    #[test]
    fn promoted_private_definitions_take_the_salt_of_their_object() {
        let module = program(9, 2);
        let globals = |salt: &str| {
            let hints = CallHints::default();
            let program = Partition::new(&module, &hints, COUNT, COPIES, salt).unwrap();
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

    /// [`program`] with assembly that calls the private `tiny`.
    fn program_with_assembly(text: &str) -> Module {
        let mut module = program(1, 2);
        module.assembly.push(text.to_owned());
        module
    }

    const ASSEMBLY: &str = ".globl _asm_entry\n_asm_entry:\nbl __ZN1a1x4tinyE\nret";

    fn defines(module: &Module, name: &str) -> bool {
        module.functions.iter().any(|f| f.name == name)
            || module
                .data
                .iter()
                .any(|object| object.name == name && object.init.is_some())
    }

    #[test]
    fn assembly_and_the_definitions_it_names_share_an_extra_unit() {
        let module = program_with_assembly(ASSEMBLY);
        let hints = CallHints::default();
        let program = Partition::new(&module, &hints, COUNT, COPIES, "0").unwrap();
        assert_eq!(program.len(), COUNT.get() + 1);
        let pinned = COUNT.get();
        for unit in 0..program.len() {
            let unit_module = program.module(unit);
            keel_ir::verify_module(&unit_module).unwrap();
            if unit == pinned {
                assert_eq!(unit_module.assembly, module.assembly);
                // The assembly names `tiny` as written, so it stays private
                // and unrenamed. Its caller `big` has to share the object.
                let tiny = unit_module
                    .functions
                    .iter()
                    .find(|f| f.name == "_ZN1a1x4tinyE")
                    .unwrap();
                assert!(tiny.local);
                assert!(defines(&unit_module, "_ZN1b1y3bigE.0"));
            } else {
                assert!(unit_module.assembly.is_empty());
                // No other unit copies or declares `tiny`.
                assert!(!unit_module.to_string().contains("_ZN1a1x4tinyE"));
                assert!(!defines(&unit_module, "_ZN1b1y3bigE.0"));
            }
        }
    }

    #[test]
    fn assembly_text_is_part_of_its_units_key_only() {
        let before = keys(&program_with_assembly(ASSEMBLY));
        let after = keys(&program_with_assembly(&format!("{ASSEMBLY}\nnop")));
        let changed: Vec<_> = (0..before.len())
            .filter(|&unit| before[unit] != after[unit])
            .collect();
        assert_eq!(changed, [COUNT.get()]);
        // A function outside the assembly's unit leaves its key alone.
        let mut edited = program_with_assembly(ASSEMBLY);
        let main = edited
            .functions
            .iter_mut()
            .find(|f| f.name == "_ZN1c1z4mainE")
            .unwrap();
        *main = keel_ir::parse(
            "decl @_ZN1b1y3bigE() -> i64 cc(fast)\n\
             func @_ZN1c1z4mainE() -> i64 {\nblock0:\n v0 = call @_ZN1b1y3bigE()\n \
             v1 = iadd v0, v0\n return v1\n}\n",
        )
        .unwrap()
        .functions
        .remove(0);
        edited.sync_function_attrs();
        let edited = keys(&edited);
        assert_eq!(edited[COUNT.get()], before[COUNT.get()]);
        assert_ne!(edited, before);
    }

    #[test]
    fn moved_units_take_the_assembly_once() {
        let module = program_with_assembly(ASSEMBLY);
        let hints = CallHints::default();
        let program = Partition::new(&module, &hints, COUNT, COPIES, "0").unwrap();
        let expected: Vec<String> = (0..program.len())
            .map(|unit| program.module(unit).to_string())
            .collect();
        let units = program.len();
        let owned = program.into_plan().move_modules(module.clone(), 0..units);
        for (unit, expected) in expected.iter().enumerate() {
            assert_eq!(&owned.take_module(unit).to_string(), expected);
        }
    }

    #[test]
    fn sections_constructors_and_destructors_stay_together_in_module_order() {
        let mut module = keel_ir::parse(
            "data @_ZN1a5LATERE = local align 8 { i64 1 }\n\
             data @_ZN1a7EARLIERE = local align 8 { i64 2 }\n\
             data @_ZN1a5PLAINE = local align 8 { i64 3 }\n\
             func @_ZN1b4initE() local {\nblock0:\n return\n}\n\
             func @_ZN1a4doneE() local {\nblock0:\n return\n}\n\
             func @_ZN1c4codeE() -> i64 cc(fast) local {\nblock0:\n v0 = iconst.i64 1\n return v0\n}\n\
             func @_ZN1d4mainE() -> i64 {\nblock0:\n v0 = call @_ZN1c4codeE()\n \
             v1 = symbol_addr @_ZN1a5PLAINE\n v2 = load.i64 v1\n v3 = iadd v0, v2\n return v3\n}\n",
        )
        .unwrap();
        let section = keel_ir::section::SectionName::new("__DATA,__set").unwrap();
        module.data[0].section = Some(section);
        module.data[1].section = Some(section);
        module.functions[0].attrs.constructor = true;
        module.functions[1].attrs.destructor = true;
        module.functions[2].attrs.section =
            Some(keel_ir::section::SectionName::new("__TEXT,__code").unwrap());
        module.sync_function_attrs();
        let hints = CallHints::default();
        let program = Partition::new(&module, &hints, COUNT, COPIES, "0").unwrap();
        assert_eq!(program.len(), COUNT.get() + 1);
        for unit in 0..program.len() {
            let unit_module = program.module(unit);
            keel_ir::verify_module(&unit_module).unwrap();
            let functions: Vec<_> = unit_module.functions.iter().map(|f| &f.name).collect();
            let data: Vec<_> = unit_module
                .data
                .iter()
                .filter(|object| object.init.is_some())
                .map(|object| &object.name)
                .collect();
            if unit == COUNT.get() {
                // `code` is small enough to copy, but a copy would land in
                // its section a second time.
                assert_eq!(functions, ["_ZN1b4initE", "_ZN1a4doneE", "_ZN1c4codeE.0"]);
                assert_eq!(data, ["_ZN1a5LATERE", "_ZN1a7EARLIERE"]);
            } else {
                assert!(functions.iter().all(|name| *name == "_ZN1d4mainE"));
                assert!(data.iter().all(|name| *name == "_ZN1a5PLAINE"));
            }
        }
    }

    #[test]
    fn users_of_a_label_private_to_the_assembly_join_its_unit() {
        let source = "decl @helper() -> i64\n\
             func @_ZN1a4userE() -> i64 cc(fast) local {\nblock0:\n v0 = call @helper()\n return v0\n}\n\
             func @_ZN1b4mainE() -> i64 {\nblock0:\n v0 = call @_ZN1a4userE()\n return v0\n}\n";
        // The units that hold `user` or a copy of it.
        let user_units = |assembly: &str| {
            let mut module = keel_ir::parse(source).unwrap();
            module.assembly.push(assembly.to_owned());
            module.sync_function_attrs();
            let hints = CallHints::default();
            let program = Partition::new(&module, &hints, COUNT, COPIES, "0").unwrap();
            (0..program.len())
                .filter(|&unit| {
                    let unit = program.module(unit);
                    keel_ir::verify_module(&unit).unwrap();
                    unit.functions
                        .iter()
                        .any(|f| f.name.starts_with("_ZN1a4userE"))
                })
                .collect::<Vec<_>>()
        };
        // Only the assembly's object can resolve a label that is not global.
        assert_eq!(user_units("_helper:\nmov x0, #7\nret"), [COUNT.get()]);
        assert_eq!(user_units("helper: mov eax, 7; ret"), [COUNT.get()]);
        assert_eq!(user_units(".set helper, other\nother:\nret"), [COUNT.get()]);
        let global = user_units(".globl _helper\n_helper:\nmov x0, #7\nret");
        assert!(!global.is_empty() && !global.contains(&COUNT.get()));
    }

    #[test]
    fn assembly_that_builds_names_and_debug_information_are_not_split() {
        let hints = CallHints::default();
        let split = |module: &Module| Partition::new(module, &hints, COUNT, COPIES, "0").is_some();
        assert!(split(&program_with_assembly(ASSEMBLY)));
        let r#macro = ".macro call name\nbl __ZN1a1x4\\name\\()E\n.endm\ncall tiny";
        assert!(!split(&program_with_assembly(r#macro)));
        assert!(!split(&program_with_assembly(".include \"other.s\"")));
        let mut debug = program(1, 2);
        debug.files.push("source.rs".into());
        assert!(!split(&debug));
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
    fn updating_one_definition_preserves_the_fresh_unit_keys() {
        let before = program(1, 2);
        let after = program(9, 2);
        let hints = CallHints::default();
        let copies = InlineCopies {
            instructions: 0,
            spread: true,
            ..COPIES
        };
        let old = Partition::new(&before, &hints, COUNT, copies, "0").unwrap();
        let previous = old.keys();
        let edit = old
            .into_plan()
            .edit(1, &before.functions[1], &after.functions[1])
            .unwrap();
        let retained =
            Partition::after_edit(&after, &hints, COUNT, copies, "0", edit, None).unwrap();
        let fresh = Partition::new(&after, &hints, COUNT, copies, "0").unwrap();
        let keys = retained.keys();
        assert_eq!(keys, fresh.keys());
        assert_eq!(
            previous
                .iter()
                .zip(keys)
                .filter(|(before, after)| **before != *after)
                .count(),
            1
        );
    }

    #[test]
    fn updating_an_isolated_function_changes_only_its_extra_unit() {
        let initial = program(0, 2);
        let before = program(1, 2);
        let after = program(9, 2);
        let hints = CallHints::default();
        let copies = InlineCopies {
            instructions: 0,
            spread: true,
            ..COPIES
        };
        // Start with a small shared unit. Its first edit should isolate the
        // definition even though there are fewer than 128 definitions.
        let count = NonZeroUsize::MIN;
        let edit = Partition::new(&initial, &hints, count, copies, "0")
            .unwrap()
            .into_plan()
            .edit(1, &initial.functions[1], &before.functions[1])
            .unwrap();
        let isolated =
            Partition::after_edit(&before, &hints, count, copies, "0", edit, Some(2)).unwrap();
        assert_eq!(isolated.len(), 2);
        let previous = isolated.keys();
        let edit = isolated
            .into_plan()
            .edit(1, &before.functions[1], &after.functions[1])
            .unwrap();
        let updated =
            Partition::after_edit(&after, &hints, count, copies, "0", edit, Some(2)).unwrap();
        let extra = count.get();
        let keys = updated.keys();
        assert_eq!(&keys[..extra], &previous[..extra]);
        assert_ne!(keys[extra], previous[extra]);
        assert_eq!(updated.module(extra).functions.len(), 1);
        for unit in 0..updated.len() {
            keel_ir::verify_module(&updated.module(unit)).unwrap();
        }
    }

    #[test]
    fn a_new_linkage_name_invalidates_the_callers_unit() {
        let mut module = program(1, 2);
        module.functions[1].attrs.noninterposable = true;
        module.sync_function_attrs();
        let caller = |module: &Module| {
            let hints = CallHints::default();
            let partition = Partition::new(module, &hints, COUNT, COPIES, "0").unwrap();
            let unit = (0..partition.len())
                .find(|&unit| {
                    partition
                        .module(unit)
                        .functions
                        .iter()
                        .any(|f| f.name == "_ZN1c1z4mainE")
                })
                .unwrap();
            let decl = partition.module(unit).decls[0].name.clone();
            (partition.key(unit), decl)
        };
        let (before, decl) = caller(&module);
        assert_eq!(decl, "_ZN1b1y3bigE.0");

        module.functions[1].local = false;
        module.functions[1].hidden = true;
        module.sync_function_attrs();
        let (after, decl) = caller(&module);
        assert_eq!(decl, "_ZN1b1y3bigE");
        assert_ne!(before, after);
    }

    #[test]
    fn float_writers_use_the_bounded_template_budget() {
        let writer = |n: usize| {
            let stores = "    store v2, v1\n".repeat(n - 2);
            keel_ir::parse(&format!(
                "func @put(f64, ptr) -> ptr cc(fast) local {{
block0(v0: f64, v1: ptr):
    v2 = iconst.i8 0
{stores}    return v1
}}"
            ))
            .unwrap()
        };
        let mut m = writer(MAX_TEMPLATE_COPY_INSTRUCTIONS);
        let f = &mut m.functions[0];
        assert!(is_small(f, 96));
        assert!(!is_small(f, 64));
        f.attrs.noinline = true;
        assert!(!is_small(f, 96));
        assert!(!is_small(
            &writer(MAX_TEMPLATE_COPY_INSTRUCTIONS + 1).functions[0],
            96
        ));
    }

    #[test]
    fn vector_temporaries_can_cross_the_copy_threshold() {
        let source = "func @lanes(ptr) -> i32x4 local {
    ss0 = stack_slot 16, align 16
block0(v0: ptr):
    v1 = stack_addr ss0
    v2 = load.i32x4 v0
    store v2, v1
    v3 = load.i32x4 v1
    return v3
}";
        let mut m = keel_ir::parse(source).unwrap();
        let f = &mut m.functions[0];
        assert!(is_small(f, 4));
        assert!(!is_small(f, 3));
        assert!(!is_small(f, 0));
        f.attrs.noinline = true;
        assert!(!is_small(f, 4));
        f.attrs.noinline = false;
        f.attrs.alwaysinline = true;
        assert!(is_small(f, 0));

        for other in [
            source.replace("i32x4", "i64"),
            source.replace("slot 16", "slot 32"),
        ] {
            let m = keel_ir::parse(&other).unwrap();
            assert!(!is_small(&m.functions[0], 4));
            assert!(is_small(&m.functions[0], 5));
        }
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
        let hints = CallHints::default();
        let program = Partition::new(&module, &hints, COUNT, COPIES, "0").unwrap();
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
    fn moving_units_preserves_copies_declarations_and_linkage() {
        let hints = CallHints::default();
        for skip_cached_owner in [false, true] {
            let module = program(1, 2);
            let partition = Partition::new(&module, &hints, COUNT, COPIES, "0").unwrap();
            let pending: Vec<_> = (0..partition.len())
                .filter(|&unit| {
                    !skip_cached_owner || !partition.plan.units[unit].owned.contains(&0)
                })
                .collect();
            let expected: Vec<_> = pending.iter().map(|&unit| partition.module(unit)).collect();
            let moved = partition
                .into_plan()
                .move_modules(module, pending.iter().copied());
            for (unit, expected) in pending.into_iter().zip(expected) {
                let actual = moved.take_module(unit);
                keel_ir::verify_module(&actual).unwrap();
                assert_eq!(format!("{actual:?}"), format!("{expected:?}"));
            }
        }
    }

    #[test]
    fn rust_imports_invalidate_only_units_that_use_them() {
        let mut module = keel_ir::parse(
            "decl @_ZN3dep4readE() -> i64\n\
             decl @abort()\n\
             data @table = align 8 { ptr @_ZN3dep4readE }\n\
             func @_ZN1a1x4tinyE() -> i64 local {\nblock0:\n v0 = call @_ZN3dep4readE()\n return v0\n}\n\
             func @_ZN1b1y3bigE() -> i64 {\nblock0:\n v0 = call @_ZN1a1x4tinyE()\n return v0\n}\n"
        ).unwrap();
        let before = keys(&module);
        module.decls[0].attrs.cold = true;
        module.sync_function_attrs();
        let hints = CallHints::default();
        let partition = Partition::new(&module, &hints, COUNT, COPIES, "0").unwrap();
        let mut changes = 0;
        for (index, old) in before.into_iter().enumerate() {
            let unit = partition.module(index);
            keel_ir::verify_module(&unit).unwrap();
            let referenced = unit.functions.iter().any(|f| f.name == "_ZN1a1x4tinyE")
                || unit.data.iter().any(|d| d.name == "table");
            assert!(unit.decls.iter().any(|d| d.name == "abort"));
            assert_eq!(
                unit.decls.iter().any(|d| d.name == "_ZN3dep4readE"),
                referenced
            );
            assert_eq!(old != partition.key(index), referenced);
            changes += usize::from(referenced);
        }
        assert!((2..COUNT.get()).contains(&changes));
    }

    #[test]
    fn a_callee_contract_changes_the_body_key_with_the_same_symbol() {
        let mut module = program(1, 2);
        let function = &mut module.functions[1];
        let before = function.to_string();
        let hints = CallHints::default();
        let key = hash_function(function, &hints);
        let (callee, declaration) = function.callees().next().unwrap();
        let mut attrs = declaration.attrs.clone();
        attrs.cold = !attrs.cold;
        function.set_callee_attrs(callee, attrs);
        assert_eq!(before, function.to_string());
        assert_ne!(key, hash_function(function, &hints));
    }

    #[test]
    fn units_split_only_overloaded_generic_callers() {
        let occupied = |instances: u8, instructions: usize| {
            let mut ir = String::new();
            let mut calls = String::new();
            for id in 0..instances {
                let hash = crate::digest::symbol_hash(&[id; 32]);
                let name = format!("_ZN1g4work53h{hash}E");
                ir.push_str(&format!(
                    "func @{name}() -> i64 local {{\nblock0:\n v0 = iconst.i64 3\n return v0\n}}\n"
                ));
                calls.push_str(&format!(" v{id} = call @{name}()\n"));
            }
            ir.push_str(&format!(
                "func @_ZN1a1x3oneE() -> i64 {{\nblock0:\n{calls} return v0\n}}\n"
            ));
            let module = keel_ir::parse(&ir).unwrap();
            let hints = CallHints::default();
            let copies = InlineCopies {
                instructions,
                spread: true,
                ..COPIES
            };
            let program = Partition::new(&module, &hints, COUNT, copies, "0").unwrap();
            (0..program.len())
                .filter(|&unit| !program.module(unit).functions.is_empty())
                .count()
        };
        // In a debug build, and in a release build that copies small functions.
        for instructions in [0, 1] {
            assert_eq!(occupied(1, instructions), 1);
            assert!(occupied(64, instructions) > 1);
        }
    }

    #[test]
    fn module_paths_drop_the_function_and_its_identity() {
        assert_eq!(module_path("_ZN1a1x1p1f2idE"), "_ZN1a1x1p");
        assert_eq!(module_path("_ZN1a1x1p1q1f2idE"), "_ZN1a1x1p1q");
        // Never shorter than the source group.
        assert_eq!(module_path("_ZN1a1x1f2idE"), "_ZN1a1x");
        assert_eq!(module_path("_ZN1a1x1fE"), "_ZN1a1x");
        assert_eq!(module_path("abort"), "abort");
    }

    #[test]
    fn an_overloaded_unit_splits_by_module_and_instances_follow_their_users() {
        // Twelve modules of one source group. Each has a function that calls
        // an instance of its own and one that they all share.
        let instance = |id: u8| {
            let hash = crate::digest::symbol_hash(&[id; 32]);
            format!("_ZN1g4work53h{hash}E")
        };
        let body: String = (0..8)
            .map(|i| format!(" v{} = iadd v{i}, v0\n", i + 1))
            .collect();
        let shared = instance(200);
        let mut ir = format!(
            "func @{shared}() -> i64 cc(fast) local {{\nblock0:\n v0 = iconst.i64 3\n{body} return v8\n}}\n\
             func @_ZN1b1y5other2idE() -> i64 {{\nblock0:\n v0 = iconst.i64 3\n{body} return v8\n}}\n"
        );
        let modules = 12u8;
        for id in 0..modules {
            let own = instance(id);
            ir.push_str(&format!(
                "func @{own}() -> i64 cc(fast) local {{\nblock0:\n v0 = iconst.i64 3\n{body} return v8\n}}\n\
                 func @_ZN1a1x3m{id:02}1f2idE() -> i64 {{\nblock0:\n v0 = call @{own}()\n \
                 v1 = call @{shared}()\n v2 = iadd v0, v1\n return v2\n}}\n"
            ));
        }
        let mut module = keel_ir::parse(&ir).unwrap();
        module.sync_function_attrs();
        let hints = CallHints::default();
        let copies = InlineCopies {
            instructions: 2,
            ..COPIES
        };
        let whole = Partition::new(&module, &hints, COUNT, copies, "0").unwrap();
        let split = Partition::balanced(&module, &hints, COUNT, copies, "0", 40).unwrap();
        assert_eq!(whole.len(), COUNT.get());
        assert!(split.len() > whole.len());
        let owner = |program: &Partition<'_>, name: &str| {
            let owners: Vec<usize> = (0..program.len())
                .filter(|&unit| {
                    let unit = program.module(unit);
                    keel_ir::verify_module(&unit).unwrap();
                    unit.functions
                        .iter()
                        .any(|f| f.name.trim_end_matches(".0") == name)
                })
                .collect();
            assert_eq!(owners.len(), 1, "{name} has one definition");
            owners[0]
        };
        // Unsplit, the group and all its instances share one unit.
        let group = owner(&whole, "_ZN1a1x3m001f2idE");
        let mut parts = std::collections::BTreeSet::new();
        for id in 0..modules {
            let function = format!("_ZN1a1x3m{id:02}1f2idE");
            assert_eq!(owner(&whole, &function), group);
            assert_eq!(owner(&whole, &instance(id)), group);
            let part = owner(&split, &function);
            assert_eq!(
                owner(&split, &instance(id)),
                part,
                "an instance follows its user"
            );
            assert!(part == group || part >= COUNT.get());
            parts.insert(part);
        }
        assert!(parts.len() > 1, "the group's modules spread over its parts");
        let shared_part = owner(&split, &shared);
        assert!(shared_part == group || shared_part >= COUNT.get());
        // A unit under the limit keeps its place and its key.
        let other = owner(&whole, "_ZN1b1y5other2idE");
        assert_ne!(other, group);
        assert_eq!(owner(&split, "_ZN1b1y5other2idE"), other);
        assert_eq!(whole.key(other), split.key(other));
    }

    #[test]
    fn templates_are_copied_whatever_their_size() {
        // A generic instance too large to copy by size, called from two source
        // modules in different units.
        let generic = format!("_ZN1g4work53h{}E", crate::digest::symbol_hash(&[7; 32]));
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
            let hints = CallHints::default();
            let program = Partition::new(&module, &hints, COUNT, copies, "0").unwrap();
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
        let short = format!(
            "_ZN4core4iter3map27h{}E",
            crate::digest::symbol_hash(&[7; 16])
        );
        let long = format!(
            "_ZN4core4iter3map53h{}E",
            crate::digest::symbol_hash(&[7; 32])
        );
        assert_eq!(source_group(&short), None);
        assert_eq!(source_group(&long), None);
        assert_eq!(source_group(&format!("{long}.__flux_reify")), None);
        assert_eq!(source_group("_ZN4core4iter3mapE"), Some("_ZN4core4iter"));
        // Those that name a closure are placed by its owner.
        for (digits, length) in [(27, 26), (53, 52)] {
            let hash = "owner234".to_owned() + &"x".repeat(length - 8);
            let closure = format!("_ZN4core4iter3map{digits}k{hash}E");
            assert_eq!(source_group(&closure), None);
            assert_eq!(placement_key(&closure), "owner234");
            let reified = format!("{closure}.__flux_reify");
            assert_eq!(placement_key(&reified), "owner234");
        }
        assert_eq!(placement_key(&long), long);
        assert_eq!(placement_key("_ZN4core4iter3mapE"), "_ZN4core4iter3mapE");

        let module = format!("_ZN4core27h{}", "a".repeat(26));
        assert_eq!(
            source_group(&format!("{module}3mapE")),
            Some(module.as_str())
        );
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
            spread: false,
        };
        let hints = CallHints::default();
        let program = Partition::new(&module, &hints, COUNT, copies, "0").unwrap();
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
            spread: false,
        };
        let hints = CallHints::default();
        let program = Partition::new(&module, &hints, COUNT, copies, "0").unwrap();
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
