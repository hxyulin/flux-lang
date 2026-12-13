//! Lowers ordinary functions while the compiler thread lowers expansions.

use crate::{Function, FunctionBodies, FunctionId, ItemTree, LoweredBody, SourceDb, lower_body};

pub(crate) fn lower_functions(
    db: &SourceDb,
    items: &ItemTree,
    from: usize,
    workers: usize,
    cached: &FunctionBodies,
) -> Option<Vec<(FunctionId, LoweredBody)>> {
    const MIN_FUNCTIONS_PER_WORKER: usize = 64;
    if workers < 2 || items.functions.len() - from < 2 * MIN_FUNCTIONS_PER_WORKER {
        return None;
    }
    let (parallel, serial): (Vec<_>, Vec<_>) = items
        .functions
        .iter()
        .skip(from)
        .filter(|(id, function)| function.has_body && cached.get(*id).is_none())
        .partition(|(_, function)| can_lower_on_worker(db, function));
    let serial_on_main = !serial.is_empty();
    let workers =
        (workers - usize::from(serial_on_main)).min(parallel.len() / MIN_FUNCTIONS_PER_WORKER);
    if workers < if serial_on_main { 1 } else { 2 } {
        return None;
    }
    let chunk = parallel.len().div_ceil(workers);
    let (main, parallel) = if serial_on_main {
        (serial.as_slice(), parallel.as_slice())
    } else {
        parallel.split_at(chunk)
    };
    let lower = |functions: &[(FunctionId, &Function)]| -> Vec<_> {
        functions
            .iter()
            .map(|&(id, function)| {
                let tree = db.file(function.loc.file).parse.tree();
                (id, lower_body(tree, items, id))
            })
            .collect()
    };
    Some(std::thread::scope(|scope| {
        let helpers: Vec<_> = parallel
            .chunks(chunk)
            .map(|functions| {
                std::thread::Builder::new()
                    .stack_size(8 * 1024 * 1024)
                    .spawn_scoped(scope, move || lower(functions))
            })
            .collect();
        let mut bodies = lower(main);
        for (helper, functions) in helpers.into_iter().zip(parallel.chunks(chunk)) {
            match helper {
                Ok(helper) => bodies.extend(helper.join().expect("HIR body lowering panicked")),
                Err(_) => bodies.extend(lower(functions)),
            }
        }
        bodies.sort_unstable_by_key(|(id, _)| *id);
        bodies
    }))
}

pub(super) fn can_lower_on_worker(db: &SourceDb, function: &Function) -> bool {
    let source = db.file(function.loc.file);
    // Attribute evaluation and macro expansion can record observations on
    // the compiler thread. These workers lower only written, inert syntax.
    if function.derived.is_some() || function.ctor.is_some() || source.expansion_of.is_some() {
        return false;
    }
    let node = source.parse.tree().node(function.node);
    !source.body_syntax().map_or_else(
        || {
            node.descendants()
                .any(|n| crate::body_syntax::needs_serial_lowering(n.kind()))
        },
        |index| index.lowers_serially(node),
    )
}

#[test]
fn parallel_lowering_preserves_body_maps_and_diagnostic_order() {
    use std::fmt::Write;

    let mut source = String::from(
        "struct Pair(u32, u32);\n\
         fn flagged() -> Pair { Pair(cfg!(debug_assertions) as u32, 0) }\n\
         fn conditional() -> u32 { #[cfg(debug_assertions)] let n = 1; n }\n\
         const VALUE: u32 = 5;\n",
    );
    for index in 0..150 {
        writeln!(
            source,
            "fn f{index}(x: u32) -> u32 {{ (|y| y + VALUE)(x) }}"
        )
        .unwrap();
        if index % 20 == 0 {
            writeln!(source, "fn bad{index}() {{ first; second; }}").unwrap();
        }
    }
    let mut db = SourceDb::new();
    db.set_debug_assertions(true);
    let root = db.add("main.rs", &source);
    let collected = super::collect_source_on(
        &mut db,
        crate::Core::get().hir().items.clone(),
        root,
        flux_intern::Symbol::intern("main"),
        Vec::new(),
    );
    assert!(
        lower_functions(
            &db,
            &collected.items,
            collected.from.functions as usize,
            4,
            &FunctionBodies::default()
        )
        .is_some_and(|bodies| bodies.len() >= 150)
    );
    let serial = super::lower_items_from(
        &db,
        collected.items.clone(),
        true,
        collected.from,
        1,
        FunctionBodies::default(),
    );
    let parallel = collected.lower_with_workers(&db, 4);
    assert!(!serial.diagnostics.is_empty());
    assert_eq!(serial.diagnostics, parallel.diagnostics);
    assert_eq!(serial.bodies, parallel.bodies);
    assert_eq!(serial.const_bodies, parallel.const_bodies);
}
