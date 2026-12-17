//! The module of a whole program that keeps summaries between builds.
//!
//! [`assemble`] puts the module together from what this build lowered and
//! from the entries of the last build's table: a definition with an entry
//! is a name in the module, at the place a full lowering would give it.
//! [`LoweredCrate::summarize`] gives this build's table for the next one
//! to read, and [`lower_summarized`] lowers the definitions that the units about
//! to compile hold or declare.

use std::sync::{Arc, Mutex};

use super::reuse::{Generation, Recorded, Recorder};
use super::*;
use crate::partition::{hash_data_declaration, hash_data_digest, hash_function};
use crate::partition::{hash_function_declaration, parallel};
use crate::summary::{self, ABSENT, Summaries};

/// Instances of a program whose instances an earlier call collected.
pub(super) struct Subset<'a> {
    pub(super) collected: Arc<flux_mir::mono::Collected>,
    pub(super) instances: &'a [Instance],
}

/// What a build lowered itself, besides the module's instance functions and
/// entry point.
pub(super) struct Lowered {
    /// How many of the module's functions the instances made.
    pub(super) instance_functions: usize,
    /// Generated functions and data, each in the module's order.
    pub(super) generated: Vec<Function>,
    pub(super) data: Vec<DataObject>,
    pub(super) records: Vec<instances::Record>,
    pub(super) owned: Vec<Instance>,
    /// The node of each owned instance in the program's graph, or none.
    pub(super) nodes: Vec<u32>,
    pub(super) collected: Arc<flux_mir::mono::Collected>,
    pub(super) statics: FxHashSet<String>,
}

/// A lowered program's summaries: those it took from the last build, and
/// what it needs to record its own.
pub(crate) struct Lazy {
    recorder: Mutex<Option<Recorder>>,
    records: Mutex<Vec<instances::Record>>,
    /// How many of the module's functions are an instance's or the entry
    /// point. With the statics, every build makes these anew.
    primary: usize,
    statics: FxHashSet<String>,
    owned: Vec<Instance>,
    nodes: Vec<u32>,
    collected: Arc<flux_mir::mono::Collected>,
    reused: Option<Reused>,
    /// The last build's table does not describe this program.
    pub(crate) stale: bool,
}

struct Reused {
    summaries: Summaries,
    /// For each entry of the table, an instance of `owned` that makes it.
    producers: Vec<u32>,
    /// Whether each module symbol is still only a name.
    absent: Vec<bool>,
}

/// Adds the generated functions and the data to `module`, which holds the
/// instances' functions and the entry point. With the generation of the
/// last build, also adds what its unchanged instances made then, by name.
pub(super) fn assemble(
    module: &mut Module,
    lowered: Lowered,
    previous: Option<Arc<Generation>>,
    recorder: Recorder,
) -> Lazy {
    let Lowered {
        instance_functions,
        generated,
        data,
        records,
        owned,
        nodes,
        collected,
        statics,
    } = lowered;
    let primary = module.functions.len();
    let mut lazy = Lazy {
        recorder: Mutex::new(Some(recorder)),
        records: Mutex::new(Vec::new()),
        primary,
        statics,
        owned,
        nodes,
        collected,
        reused: None,
        stale: false,
    };
    let Some(generation) = previous else {
        module.functions.extend(generated);
        module.data = data;
        lazy.records = Mutex::new(records);
        return lazy;
    };
    let table = Arc::clone(&generation.table);
    let definitions = table.definitions();
    let mut entries = Vec::with_capacity(primary);
    let mut producers = vec![ABSENT; definitions];
    let mut kept = vec![false; definitions];
    for (index, record) in records.iter().enumerate() {
        let Some(instance) = record.reused else {
            entries.extend(std::iter::repeat_n(ABSENT, record.functions as usize));
            continue;
        };
        for entry in generation.functions(instance as usize) {
            entries.push(entry);
            producers[entry as usize] = index as u32;
        }
        for &entry in generation.made(instance as usize) {
            kept[entry as usize] = true;
            producers[entry as usize] = index as u32;
        }
    }
    lazy.stale |= entries.len() != instance_functions;
    entries.resize(primary, ABSENT);
    let kept = |data: bool| {
        let (table, kept) = (&table, &kept);
        (0..definitions as u32).filter(move |&entry| {
            kept[entry as usize] && table.has(entry as usize, summary::DATA) == data
        })
    };
    let functions = merge(generated, kept(false), &table, |f| (&f.name, false));
    for function in functions {
        match function {
            Ok(function) => {
                module.functions.push(function);
                entries.push(ABSENT);
            }
            Err(entry) => {
                let name = table.names.get(entry as usize);
                module.functions.push(instances::summarized(name));
                entries.push(entry);
            }
        }
    }
    let data = merge(data, kept(true), &table, |object| {
        (&object.name, object.init.is_none())
    });
    for object in data {
        match object {
            Ok(object) => {
                module.data.push(object);
                entries.push(ABSENT);
            }
            Err(entry) => {
                module.data.push(DataObject {
                    name: table.names.get(entry as usize).to_owned(),
                    ..DataObject::default()
                });
                entries.push(entry);
            }
        }
    }
    // A summary names what it refers to by the last build's entries. Find
    // the definitions of this build that those entries now mean.
    let functions = module.functions.len();
    let name = |symbol: usize| match symbol.checked_sub(functions) {
        None => module.functions[symbol].name.as_str(),
        Some(data) => module.data[data].name.as_str(),
    };
    let lowered: Vec<Option<(usize, bool)>> = parallel(entries.len(), |symbol| {
        if entries[symbol] != ABSENT {
            return None;
        }
        let entry = generation
            .named(name(symbol))
            .filter(|&e| e < definitions)?;
        let (data, declaration) = match symbol.checked_sub(functions) {
            None => (false, hash_function_declaration(&module.functions[symbol])),
            Some(data) => (true, hash_data_declaration(&module.data[data])),
        };
        // A kept definition that refers to it was lowered against the old one.
        let same = table.has(entry, summary::DATA) == data
            && table.declarations[entry] == declaration
            && (!data
                || table.has(entry, summary::EXTERNAL)
                    == module.data[symbol - functions].init.is_none());
        Some((entry, same))
    });
    let mut symbols = vec![ABSENT; definitions];
    let mut redeclared = vec![false; definitions];
    for (symbol, &entry) in entries.iter().enumerate() {
        match (entry, lowered[symbol]) {
            (ABSENT, Some((entry, same))) => {
                redeclared[entry] = !same;
                symbols[entry] = symbol as u32;
            }
            (ABSENT, None) => {}
            (entry, _) => symbols[entry as usize] = symbol as u32,
        }
    }
    let mut decls = vec![ABSENT; table.names.len() - definitions];
    let declare = |module: &Module, decls: &mut [u32]| {
        let indices: FxHashMap<&str, u32> = module
            .decls
            .iter()
            .enumerate()
            .map(|(index, decl)| (decl.name.as_str(), index as u32))
            .collect();
        for (decl, slot) in decls.iter_mut().enumerate() {
            if let Some(&index) = indices.get(table.names.get(definitions + decl)) {
                *slot = index;
            }
        }
    };
    unwind::declare_personality(module);
    declare(module, &mut decls);
    // Lowered code calls a few runtime functions that no item declares. A
    // full lowering declares each one that some function uses.
    let mut undeclared = Vec::new();
    for &entry in entries.iter().filter(|&&entry| entry != ABSENT) {
        for &target in table.references(entry as usize) {
            match (target as usize).checked_sub(definitions) {
                None => {
                    lazy.stale |= symbols[target as usize] == ABSENT || redeclared[target as usize];
                }
                Some(decl) if decls[decl] == ABSENT => {
                    decls[decl] = 0;
                    undeclared.push(decl);
                }
                Some(_) => {}
            }
        }
    }
    for &decl in &undeclared {
        decls[decl] = ABSENT;
        let name = table.names.get(definitions + decl);
        let runtime = match name {
            "abort" => Some(abort_decl()),
            _ => unwind::runtime_decl(name),
        };
        match runtime {
            Some(runtime) if module.signature(name).is_none() => module.decls.push(runtime),
            _ => lazy.stale = true,
        }
    }
    if !undeclared.is_empty() {
        declare(module, &mut decls);
    }
    let absent = entries.iter().map(|&entry| entry != ABSENT).collect();
    lazy.records = Mutex::new(records);
    lazy.reused = Some(Reused {
        summaries: Summaries {
            table,
            entries,
            symbols,
            decls,
        },
        producers,
        absent,
    });
    lazy
}

/// `lowered` definitions and the `kept` entries of `table`, in the order of
/// a module's generated functions or data: by name, a definition before a
/// declaration of the same name, which it replaces. A lowered definition
/// replaces an entry that is like it.
fn merge<T>(
    lowered: Vec<T>,
    kept: impl Iterator<Item = u32>,
    table: &summary::Table,
    key: impl Fn(&T) -> (&String, bool),
) -> Vec<Result<T, u32>> {
    let mut order: Vec<(&str, bool, bool, u32)> = lowered
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let (name, declaration) = key(item);
            (name.as_str(), declaration, false, index as u32)
        })
        .collect();
    order.extend(kept.map(|entry| {
        let declaration = table.has(entry as usize, summary::EXTERNAL);
        (table.names.get(entry as usize), declaration, true, entry)
    }));
    order.sort_unstable();
    order.dedup_by(|next, first| next.0 == first.0);
    let order: Vec<(bool, u32)> = order
        .into_iter()
        .map(|(_, _, kept, index)| (kept, index))
        .collect();
    let mut lowered: Vec<Option<T>> = lowered.into_iter().map(Some).collect();
    order
        .into_iter()
        .map(|(kept, index)| match kept {
            true => Err(index),
            false => Ok(lowered[index as usize]
                .take()
                .expect("each index is listed once")),
        })
        .collect()
}

impl LoweredCrate {
    /// The definitions of the module that have a summary.
    pub(crate) fn summaries(&self) -> Option<&Summaries> {
        let reused = self.lazy.as_ref()?.reused.as_ref()?;
        Some(&reused.summaries)
    }

    /// Whether [`LoweredCrate::summarize`] has summaries to give.
    pub(crate) fn records_summaries(&self) -> bool {
        self.lazy.as_ref().is_some_and(|lazy| {
            let recorder = lazy.recorder.lock().unwrap_or_else(|e| e.into_inner());
            recorder.is_some()
        })
    }

    /// Whether the program keeps summaries between builds. Such a module's
    /// functions name what they call as they were lowered, and some of its
    /// definitions may have no body: see [`lower_summarized`].
    pub fn keeps_summaries(&self) -> bool {
        self.lazy.is_some()
    }

    /// How many definitions of the module have no body.
    pub fn summarized(&self) -> usize {
        let reused = self.lazy.as_ref().and_then(|lazy| lazy.reused.as_ref());
        reused.map_or(0, |reused| reused.absent.iter().filter(|&&a| a).count())
    }

    /// What `partition` read of each definition, for the next build of the
    /// program to place and hash the unchanged ones without lowering them.
    pub fn summarize(&self, partition: &crate::Partition<'_>) -> Option<SummaryRecord> {
        let lazy = self.lazy.as_ref()?;
        let table = partition.table()?;
        let recorder = lazy.recorder.lock().ok()?.take()?;
        let records = std::mem::take(&mut *lazy.records.lock().ok()?);
        let functions = self.module.functions.len();
        let mut boundary = vec![false; table.definitions()];
        boundary[..lazy.primary].fill(true);
        for (index, object) in self.module.data.iter().enumerate() {
            if lazy.statics.contains(&object.name) {
                boundary[functions + index] = true;
            }
        }
        let mut next = 0;
        let nodes = lazy.nodes.iter().copied().chain(std::iter::repeat(ABSENT));
        let instances = records
            .into_iter()
            .zip(nodes)
            .filter_map(|(record, node)| {
                let first = next;
                next += u32::from(record.functions);
                let functions = match record.functions {
                    1 => [first, ABSENT],
                    2 => [first, first + 1],
                    _ => return None,
                };
                Some(Recorded {
                    name: record.name,
                    node,
                    body: record.body?,
                    functions,
                })
            })
            .collect();
        Some(SummaryRecord {
            recorder,
            table,
            instances,
            collected: Arc::clone(&lazy.collected),
            boundary,
        })
    }
}

/// The summaries of one build of a program; see [`LoweredCrate::summarize`].
pub struct SummaryRecord {
    recorder: Recorder,
    table: summary::Table,
    instances: Vec<Recorded>,
    collected: Arc<flux_mir::mono::Collected>,
    boundary: Vec<bool>,
}

impl SummaryRecord {
    /// Keeps the summaries: in this process if it [`enable_reuse`]d, and
    /// otherwise through `store`, on the thread returned, which the caller
    /// joins before the process ends.
    pub fn keep(self, store: StoreSummaries) -> Option<std::thread::JoinHandle<()>> {
        let SummaryRecord {
            recorder,
            table,
            instances,
            collected,
            boundary,
        } = self;
        recorder.record(table, instances, collected, boundary, store)
    }
}

/// Lowers the definitions of `lowered` that have only a summary and that
/// `held` or `declared` name, by module symbol: what the units about to
/// compile hold, and what they declare. Without the lists, lowers every
/// such definition and leaves the module as a full lowering would.
///
/// Returns whether each one matches its summary. If not, the last build's
/// summaries do not describe this program, and the caller lowers it again
/// without them.
///
/// # Errors
/// Returns the same diagnostics as [`lower_program`].
pub fn lower_summarized(
    hir: &Hir,
    typed: &TypedFile,
    mir: &FileMir,
    identities: &[(flux_hir::CrateId, [u8; 32])],
    optimization: crate::ObjectOptimization,
    lowered: &mut LoweredCrate,
    symbols: Option<(&[usize], &[usize])>,
) -> Result<bool, Vec<Diagnostic>> {
    let Some(lazy) = &mut lowered.lazy else {
        return Ok(true);
    };
    let module = &mut lowered.module;
    let Some(reused) = &mut lazy.reused else {
        if symbols.is_none() {
            sync_function_attrs(module);
        }
        return Ok(true);
    };
    let wanted: Vec<usize> = match symbols {
        Some((held, declared)) => {
            let mut wanted: Vec<usize> = held.iter().chain(declared).copied().collect();
            wanted.sort_unstable();
            wanted.dedup();
            wanted.retain(|&symbol| reused.absent[symbol]);
            wanted
        }
        None => (0..reused.absent.len())
            .filter(|&symbol| reused.absent[symbol])
            .collect(),
    };
    let entries = &reused.summaries.entries;
    let mut producers: Vec<u32> = wanted
        .iter()
        .map(|&symbol| reused.producers[entries[symbol] as usize])
        .collect();
    producers.sort_unstable();
    producers.dedup();
    if producers.last() == Some(&ABSENT) {
        return Ok(false);
    }
    let instances: Vec<Instance> = producers
        .iter()
        .map(|&instance| lazy.owned[instance as usize])
        .collect();
    let made = if instances.is_empty() {
        Module::default()
    } else {
        let options = LowerOptions {
            program: Some(identities),
            optimization: Some(optimization),
            subset: Some(Subset {
                collected: Arc::clone(&lazy.collected),
                instances: &instances,
            }),
            ..LowerOptions::default()
        };
        lower_inner(hir, typed, mir, options)?.module
    };
    let functions = module.functions.len();
    let made_functions: FxHashMap<&str, usize> = made
        .functions
        .iter()
        .enumerate()
        .map(|(index, function)| (function.name.as_str(), index))
        .collect();
    // The data of a subset holds each name once, a definition if any.
    let made_data: FxHashMap<&str, usize> = made
        .data
        .iter()
        .enumerate()
        .map(|(index, object)| (object.name.as_str(), index))
        .collect();
    let table = &reused.summaries.table;
    let hints = &lowered.call_hints;
    let found: Vec<Option<usize>> = parallel(wanted.len(), |index| {
        let symbol = wanted[index];
        let entry = entries[symbol] as usize;
        match symbol.checked_sub(functions) {
            None => {
                let index = *made_functions.get(module.functions[symbol].name.as_str())?;
                (hash_function(&made.functions[index], hints) == table.hashes[entry])
                    .then_some(index)
            }
            Some(data) => {
                let index = *made_data.get(module.data[data].name.as_str())?;
                (hash_data_digest(&made.data[index]) == table.hashes[entry]).then_some(index)
            }
        }
    });
    if found.contains(&None) {
        return Ok(false);
    }
    drop((made_functions, made_data));
    let mut made_functions: Vec<Option<Function>> = made.functions.into_iter().map(Some).collect();
    let mut made_data: Vec<Option<DataObject>> = made.data.into_iter().map(Some).collect();
    for (&symbol, index) in wanted.iter().zip(found) {
        let index = index.expect("checked above");
        let installed = match symbol.checked_sub(functions) {
            None => made_functions[index]
                .take()
                .map(|function| module.functions[symbol] = function),
            Some(data) => made_data[index]
                .take()
                .map(|object| module.data[data] = object),
        };
        if installed.is_none() {
            return Ok(false);
        }
        reused.absent[symbol] = false;
    }
    crate::partition::release((made_functions, made_data));
    if symbols.is_none() {
        sync_function_attrs(module);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{InlineCopies, Partition};
    use std::num::NonZeroUsize;

    const SOURCE: &str = "struct Own(u8); static NUMBER: u8 = 7; \
        fn changed() -> u8 { 1 } fn untouched() -> u8 { 3 } fn identity<T>(x: T) -> T { x } \
        fn main() { let value = identity(Own(NUMBER)); \
        println!(\"{} {} {}\", changed(), untouched(), value.0); }";
    const COPIES: InlineCopies = InlineCopies {
        instructions: 0,
        templates: false,
        depth: 8,
        spread: true,
    };

    struct Program {
        hir: Hir,
        typed: TypedFile,
        mir: FileMir,
        identities: Vec<(flux_hir::CrateId, [u8; 32])>,
    }

    fn program(source: &str) -> Program {
        let mut db = flux_hir::SourceDb::new();
        let root = db.add("/summaries/main.rs", source);
        let hir = flux_hir::lower_sources(
            &mut db,
            &[flux_hir::SourceCrate {
                root,
                name: flux_intern::Symbol::intern("summaries_test"),
                dependencies: Vec::new(),
            }],
        );
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let typed = flux_mir::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let mir = flux_mir::build_file(&hir, &typed);
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
        let crates = 0..hir.items.crates.len() as u32;
        let identities: Vec<_> = crates
            .map(|krate| (flux_hir::CrateId(krate), [7; 32]))
            .collect();
        typed.sigs.type_ids.set_crate_hashes(&identities);
        Program {
            hir,
            typed,
            mir,
            identities,
        }
    }

    const NONE: crate::ObjectOptimization =
        crate::ObjectOptimization::Tier(crate::OptimizationTier::None);

    /// Lowers `program` with the summaries in `stored`. `revision`
    /// identifies the bodies of the functions outside `core`.
    fn lower(program: &Program, stored: &Mutex<Option<Vec<u8>>>, revision: u8) -> LoweredCrate {
        let core = program.hir.items.core.functions;
        let body = |instance: Instance| {
            Some(match instance.function.into_raw() < core {
                true => COVERED,
                false => [revision; 32],
            })
        };
        let read = || StoredSummaries::decode(stored.lock().unwrap().as_ref()?);
        let reuse = ProgramReuse {
            program: [1; 32],
            environment: [2; 32],
            rows: &[],
            first_rows: [0; 4],
            body: &body,
            stored: &read,
            min_instances: 0,
            fresh: false,
            verify: true,
        };
        let Program {
            hir,
            typed,
            mir,
            identities,
        } = program;
        lower_program(hir, typed, mir, identities, NONE, None, Some(&reuse)).unwrap()
    }

    fn units(lowered: &LoweredCrate) -> Partition<'_> {
        let count = NonZeroUsize::new(4).unwrap();
        Partition::of_program(lowered, count, COPIES, "0", None).unwrap()
    }

    /// Keeps the summaries of `lowered` in `stored`, as a build's caller does.
    fn keep(lowered: &LoweredCrate, stored: &Arc<Mutex<Option<Vec<u8>>>>) {
        let record = lowered.summarize(&units(lowered)).unwrap();
        let file = Arc::clone(stored);
        let store = Box::new(move |bytes| *file.lock().unwrap() = Some(bytes));
        record.keep(store).unwrap().join().unwrap();
    }

    fn complete(program: &Program, lowered: &mut LoweredCrate) -> bool {
        let Program {
            hir,
            typed,
            mir,
            identities,
        } = program;
        lower_summarized(hir, typed, mir, identities, NONE, lowered, None).unwrap()
    }

    /// Every definition of a module, by name, with its hash.
    fn definitions(module: &Module) -> Vec<(String, [u8; 32])> {
        let hints = crate::CallHints::default();
        let functions = module
            .functions
            .iter()
            .map(|function| (function.name.clone(), hash_function(function, &hints)));
        let data = module
            .data
            .iter()
            .map(|object| (object.name.clone(), hash_data_digest(object)));
        functions.chain(data).collect()
    }

    #[test]
    fn an_edit_lowers_what_it_reaches_and_plans_the_units_of_a_full_lowering() {
        let stored = Arc::new(Mutex::new(None));
        let before = program(SOURCE);
        let first = lower(&before, &stored, 1);
        assert_eq!(first.summarized(), 0);
        keep(&first, &stored);

        let edited = SOURCE
            .replace("-> u8 { 1 }", "-> u8 { 2 }")
            .replace("{} {} {}", "{} edited {} {}");
        let after = program(&edited);
        let mut lazy = lower(&after, &stored, 2);
        let summarized = lazy.summarized();
        assert!(summarized > 0);
        // Only the functions outside `core` are scanned again.
        let instances = |lowered: &LoweredCrate| {
            let collected = &lowered.lazy.as_ref().unwrap().collected;
            let scans = collected.replayed.as_ref().unwrap().scans();
            (scans, collected.instances.len())
        };
        let (scans, collected) = instances(&lazy);
        assert_eq!(instances(&first), (collected, collected));
        assert!(0 < scans && scans < collected / 4, "{scans} of {collected}");
        let mut full = lower(&after, &Mutex::new(None), 2);
        assert_eq!(full.summarized(), 0);
        let keys = units(&full).keys();
        assert_eq!(lazy.module.functions.len(), full.module.functions.len());
        assert_eq!(lazy.module.data.len(), full.module.data.len());
        assert_eq!(units(&lazy).keys(), keys);

        // The units of one function hold and declare a few definitions.
        let changed = lazy
            .module
            .functions
            .iter()
            .position(|function| function.name.contains("7changed"))
            .unwrap();
        let partition = units(&lazy);
        let unit = (0..partition.len())
            .find(|&unit| {
                partition
                    .module_names(unit)
                    .any(|name| name.contains("7changed"))
            })
            .unwrap();
        let (held, declared) = partition
            .into_plan()
            .definitions_read_by([unit].into_iter());
        assert!(held.contains(&changed));
        let Program {
            hir,
            typed,
            mir,
            identities,
        } = &after;
        let symbols = Some((&held[..], &declared[..]));
        assert!(lower_summarized(hir, typed, mir, identities, NONE, &mut lazy, symbols).unwrap());
        assert!(lazy.summarized() < summarized);

        // With every definition lowered, the module is the full lowering's.
        assert!(complete(&after, &mut lazy));
        assert!(complete(&after, &mut full));
        assert_eq!(lazy.summarized(), 0);
        assert_eq!(definitions(&lazy.module), definitions(&full.module));
        keel_ir::verify_module(&lazy.module).unwrap();

        // The summaries this build keeps serve the next one.
        let lazy = lower(&after, &stored, 2);
        keep(&lazy, &stored);
        let again = lower(&after, &stored, 2);
        assert!(again.summarized() > summarized);
        assert_eq!(units(&again).keys(), keys);
    }

    #[test]
    fn a_definition_that_differs_from_its_summary_is_reported() {
        let stored = Arc::new(Mutex::new(None));
        let before = program(SOURCE);
        keep(&lower(&before, &stored, 1), &stored);
        // The caller claims that no body changed.
        let after = program(&SOURCE.replace("-> u8 { 1 }", "-> u8 { 2 }"));
        let mut lazy = lower(&after, &stored, 1);
        assert!(lazy.summarized() > 0);
        assert!(!complete(&after, &mut lazy));
    }

    #[test]
    fn summaries_for_other_inputs_are_not_used() {
        let stored = Arc::new(Mutex::new(None));
        let before = program(SOURCE);
        keep(&lower(&before, &stored, 1), &stored);
        let bytes = stored.lock().unwrap().clone().unwrap();
        *stored.lock().unwrap() = Some(bytes[..bytes.len() / 2].to_vec());
        assert_eq!(lower(&before, &stored, 1).summarized(), 0);
    }
}
