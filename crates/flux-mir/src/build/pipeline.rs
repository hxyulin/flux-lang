//! File-level MIR building, parallel checking, const evaluation, and closure shims.

use super::*;

/// Builds every body of a file and checks initialization. The file must
/// have no diagnostics from lowering or type checking.
///
/// The embedded libraries' bodies are built and checked once per
/// process (`crate::library`); a compilation copies those it reaches.
pub fn build_file(hir: &Hir, typed: &TypedFile) -> FileMir {
    build_file_inner(hir, typed, None, &[], crate::PanicStrategy::Abort, 1, None)
}

/// Builds source and embedded-library MIR consistently for one panic strategy.
/// Decoded dependency artifacts are not accepted by this entry point: their
/// panic-strategy compatibility must be checked by the compilation driver.
pub fn build_file_with_panic_strategy(
    hir: &Hir,
    typed: &TypedFile,
    strategy: crate::PanicStrategy,
) -> FileMir {
    build_file_inner(hir, typed, None, &[], strategy, 1, None)
}

/// Builds and checks additional function roots, including otherwise unused library code.
pub fn build_file_with_roots(hir: &Hir, typed: &TypedFile, roots: &[FunctionId]) -> FileMir {
    build_file_with_roots_and_panic_strategy(hir, typed, roots, crate::PanicStrategy::Abort)
}

/// Builds additional checked roots with one explicit runtime panic strategy.
pub fn build_file_with_roots_and_panic_strategy(
    hir: &Hir,
    typed: &TypedFile,
    roots: &[FunctionId],
    strategy: crate::PanicStrategy,
) -> FileMir {
    build_file_inner(hir, typed, None, roots, strategy, 1, None)
}

/// Builds source MIR using already checked dependency templates and values.
pub fn build_file_from(
    hir: &Hir,
    typed: &TypedFile,
    imported: &crate::imported::ImportedMir,
    required_functions: &[FunctionId],
) -> FileMir {
    build_file_from_with_panic_strategy(
        hir,
        typed,
        imported,
        required_functions,
        crate::PanicStrategy::Abort,
        1,
    )
}

/// Builds source MIR with already checked dependencies of the selected strategy.
pub fn build_file_from_with_panic_strategy(
    hir: &Hir,
    typed: &TypedFile,
    imported: &crate::imported::ImportedMir,
    required_functions: &[FunctionId],
    strategy: crate::PanicStrategy,
    workers: usize,
) -> FileMir {
    let mut mir = build_file_inner(
        hir,
        typed,
        Some(imported),
        required_functions,
        strategy,
        workers,
        None,
    );
    if imported.mir().panic_strategy == strategy {
        imported.copy_bodies_into(&mut mir);
    }
    mir
}

/// Builds local MIR while borrowing dependencies, then moves their templates into output.
pub fn build_file_from_owned(
    hir: &Hir,
    typed: &TypedFile,
    imported: crate::imported::ImportedMir,
    required_functions: &[FunctionId],
) -> FileMir {
    build_file_from_owned_with_panic_strategy(
        hir,
        typed,
        imported,
        required_functions,
        crate::PanicStrategy::Abort,
    )
}

/// Moves strategy-compatible checked dependencies into a source compilation.
pub fn build_file_from_owned_with_panic_strategy(
    hir: &Hir,
    typed: &TypedFile,
    imported: crate::imported::ImportedMir,
    required_functions: &[FunctionId],
    strategy: crate::PanicStrategy,
) -> FileMir {
    build_file_from_owned_with_workers(hir, typed, imported, required_functions, strategy, 1)
}

/// Builds local MIR using at most the reserved number of body-checking workers.
pub fn build_file_from_owned_with_workers(
    hir: &Hir,
    typed: &TypedFile,
    imported: crate::imported::ImportedMir,
    required_functions: &[FunctionId],
    strategy: crate::PanicStrategy,
    workers: usize,
) -> FileMir {
    let mir = build_local_file_from_with_workers(
        hir,
        typed,
        &imported,
        required_functions,
        strategy,
        workers,
    );
    if imported.mir().panic_strategy == strategy {
        imported.finish(mir)
    } else {
        mir
    }
}

/// Checks local MIR while borrowing the checked dependency templates.
pub fn build_local_file_from_with_workers(
    hir: &Hir,
    typed: &TypedFile,
    imported: &crate::imported::ImportedMir,
    required_functions: &[FunctionId],
    strategy: crate::PanicStrategy,
    workers: usize,
) -> FileMir {
    build_local_file_reusing(
        hir,
        typed,
        imported,
        required_functions,
        strategy,
        workers,
        None,
    )
}

/// Builds local MIR with previously checked source functions supplied by the driver.
/// Each supplied function must have the same lowered source, inferred types,
/// and compilation inputs.
pub fn build_local_file_reusing(
    hir: &Hir,
    typed: &TypedFile,
    imported: &crate::imported::ImportedMir,
    required_functions: &[FunctionId],
    strategy: crate::PanicStrategy,
    workers: usize,
    checked_body: Option<&dyn Fn(FunctionId) -> Option<CheckedFunction>>,
) -> FileMir {
    build_file_inner(
        hir,
        typed,
        Some(imported),
        required_functions,
        strategy,
        workers,
        checked_body,
    )
}

fn build_file_inner(
    hir: &Hir,
    typed: &TypedFile,
    imported: Option<&crate::imported::ImportedMir>,
    required_functions: &[FunctionId],
    strategy: crate::PanicStrategy,
    workers: usize,
    checked_body: Option<&dyn Fn(FunctionId) -> Option<CheckedFunction>>,
) -> FileMir {
    flux_ty::regions::with_projection_outlives_cache(&hir.items, &typed.sigs, || {
        build_and_check_file(
            hir,
            typed,
            imported,
            required_functions,
            strategy,
            workers,
            checked_body,
        )
    })
}

fn build_and_check_file(
    hir: &Hir,
    typed: &TypedFile,
    imported: Option<&crate::imported::ImportedMir>,
    required_functions: &[FunctionId],
    strategy: crate::PanicStrategy,
    workers: usize,
    checked_body: Option<&dyn Fn(FunctionId) -> Option<CheckedFunction>>,
) -> FileMir {
    if imported.is_some_and(|imported| imported.mir().panic_strategy != strategy) {
        return FileMir {
            panic_strategy: strategy,
            diagnostics: vec![flux_hir::Diagnostic::new(
                Default::default(),
                "panic strategy mismatch in imported MIR",
            )],
            ..FileMir::default()
        };
    }
    if typed.sigs.pending_auto_trait_proofs
        || typed
            .bodies
            .iter()
            .map(|(_, result)| result)
            .chain(typed.consts.iter().map(|(_, result)| result))
            .any(|result| !result.deferred_auto_traits.is_empty())
    {
        return FileMir {
            panic_strategy: strategy,
            diagnostics: vec![flux_hir::Diagnostic::new(
                Default::default(),
                "coroutine auto-trait proofs must be checked before MIR compilation",
            )],
            ..FileMir::default()
        };
    }
    // Signatures are final once type checking is done.
    let _queries = flux_solve::remember_solver_queries(&hir.items, &typed.sigs);
    let _fields = flux_solve::remember_field_types(&typed.sigs);
    let _headers = flux_solve::remember_impl_headers(&hir.items, &typed.sigs);
    let source = imported.map_or(hir.items.core, |i| i.source_counts());
    let mut diagnostics = crate::alignment::check_declarations(
        &hir.items,
        &typed.sigs,
        imported.map_or(0, |i| i.source_counts().structs),
    );
    let mut warnings = Vec::new();
    let check = |body: &Body, file, is_const, requirements: &crate::borrowck::Requirements| {
        let (found, own) = check_body(hir, typed, body, is_const, requirements);
        let found: Vec<_> = found
            .into_iter()
            .map(move |d| flux_hir::Diagnostic { file, ..d })
            .collect();
        (found, own)
    };
    // What this compilation does not build: the embedded libraries'
    // bodies, built and checked once per process.
    let shared =
        |owner| crate::imported::SharedMir::of_with_strategy(hir, imported, owner, strategy);
    // Every constant, and every function of the program; `core`'s
    // functions only if something calls them.
    let mut queue: Vec<FunctionId> = Vec::new();
    let mut consts = ArenaMap::new();
    let mut unchecked = Vec::new();
    let mut closures = rustc_hash::FxHashMap::default();
    // The callees whose targets are queued already.
    let mut expanded = rustc_hash::FxHashSet::default();
    let mut expand = |callees: &[FunctionId], queue: &mut Vec<FunctionId>| {
        for &callee in callees {
            if expanded.insert(callee) {
                queue.extend(flux_ty::call_targets(&hir.items, callee));
            }
        }
    };
    let mut add_closures = |built: Vec<BuiltClosure>| {
        for closure in built {
            closures.insert((closure.id, closure.kind), closure.body);
            for (mode, shim) in closure.shims {
                closures.insert((closure.id, mode), shim);
            }
        }
    };
    for (id, _) in hir.const_bodies() {
        let built = match shared(ClosureOwner::Const(id)) {
            Some(provider) => provider
                .built(&hir.items, &typed.sigs, ClosureOwner::Const(id))
                .expect("checked constant has MIR"),
            None => {
                let mut built = Built::konst(hir, typed, id, strategy, imported);
                built.check(hir, typed, hir.items.consts[id].loc.file, true);
                built
            }
        };
        let closures = built.closures.iter().map(|closure| &closure.body);
        expand(&references(&hir.items, closures), &mut queue);
        add_closures(built.closures);
        diagnostics.extend(built.closure_errors);
        if !built.errors.is_empty() {
            unchecked.push(id);
        }
        diagnostics.extend(built.errors);
        queue.extend(built.body.callees());
        consts.insert(id, built.body);
    }
    queue.extend(flux_ty::core_roots(&hir.items));
    queue.extend(
        flux_ty::unwind_runtime_roots(&hir.items)
            .into_iter()
            .filter(|&id| {
                matches!(
                    hir.items.functions[id].name.as_str(),
                    "__flux_panic_str" | "__flux_panic_fmt"
                )
            }),
    );
    if strategy == crate::PanicStrategy::Unwind {
        queue.extend(hir.items.panic_fn);
        queue.extend(flux_ty::unwind_runtime_roots(&hir.items));
    }
    queue.extend_from_slice(required_functions);
    queue.extend(flux_ty::entry::main_runner(&hir.items, &typed.sigs));
    queue.extend(
        hir.bodies
            .iter()
            .map(|(id, _)| id)
            .filter(|&id| hir.is_program(id)),
    );
    let mut bodies = FunctionBodies::default();
    let mut lent = rustc_hash::FxHashSet::default();
    let mut reused = rustc_hash::FxHashSet::default();
    // The queue decides the order of the bodies and of what they reach. The
    // workers build ahead the bodies it would build itself, after the driver
    // has answered for those it supplies.
    let mut supplied = rustc_hash::FxHashMap::default();
    let mut ahead = if flux_hir::workers::can_share(workers) {
        let source: Vec<FunctionId> = hir
            .bodies
            .iter()
            .map(|(id, _)| id)
            .filter(|&id| {
                hir.is_program(id)
                    && typed.bodies.get(id).is_some()
                    && shared(ClosureOwner::Function(id)).is_none()
                    && !imported.is_some_and(|i| {
                        i.mir().has_function_body(id) || i.staged_callees(id).is_some()
                    })
            })
            .filter(|&id| match checked_body.and_then(|reuse| reuse(id)) {
                Some(checked) => {
                    supplied.insert(id, checked);
                    false
                }
                None => true,
            })
            .collect();
        build_functions_ahead(hir, typed, imported, strategy, &source, workers)
    } else {
        Default::default()
    };
    while let Some(id) = queue.pop() {
        // Their callees were collected by required_functions before source checking.
        if imported.is_some_and(|i| i.mir().has_function_body(id)) {
            continue;
        }
        // A staged suite's function is borrowed, and its body may never be read.
        if let Some(callees) = imported.and_then(|i| i.staged_callees(id)) {
            if lent.insert(id) {
                let callees: Vec<_> = callees.collect();
                expand(&callees, &mut queue);
            }
            continue;
        }
        let provider = shared(ClosureOwner::Function(id));
        // Source and cached-library bodies retain the source inference gate.
        // Only decoded user bodies deliberately have no inference record.
        let imported_owner = matches!(&provider, Some(crate::imported::SharedMir::Imported(_)));
        if bodies.get(id).is_some()
            || (!imported_owner && (hir.body(id).is_none() || typed.bodies.get(id).is_none()))
        {
            continue;
        }
        // Checked below, after the patterns, unless it is shared.
        let mut found = None;
        let (body, built_closures) = if provider.is_none()
            && let Some(checked) = supplied
                .remove(&id)
                .or_else(|| checked_body.and_then(|reuse| reuse(id)))
        {
            reused.insert(id);
            (checked.body, checked.closures)
        } else {
            let built = match provider {
                Some(provider) => {
                    let Some(built) =
                        provider.built(&hir.items, &typed.sigs, ClosureOwner::Function(id))
                    else {
                        continue;
                    };
                    built
                }
                None => match ahead.remove(&id) {
                    Some((built, references)) => {
                        found = Some(references);
                        built
                    }
                    None => Built::function(hir, typed, id, strategy, imported),
                },
            };
            (built.body, built.closures)
        };
        // What it calls, and what its closures call, innermost first.
        let found = found.unwrap_or_else(|| {
            let closures = built_closures.iter().map(|closure| &closure.body);
            references(&hir.items, std::iter::once(&body).chain(closures))
        });
        expand(&found, &mut queue);
        add_closures(built_closures);
        bodies.insert(id, body);
    }
    // Code that type checking should have ruled out, in a program
    // without errors: a bug in flux, which must not compile to a trap.
    let bugs = bugs(hir, &bodies, &closures, &consts);
    assert!(
        !cfg!(debug_assertions) || bugs.is_empty(),
        "MIR building: {}",
        (bugs.iter())
            .map(|d| format!("{} at {:?}", d.message, d.range))
            .collect::<Vec<_>>()
            .join("; ")
    );
    diagnostics.extend(bugs.iter().cloned());
    // Patterns that name constants are checked with their values; rustc
    // does not borrow-check the bodies whose patterns have errors.
    diagnostics.extend(check_impl_methods(hir, typed, source.impls, workers));
    diagnostics.extend(crate::borrowck::check_signature_projection_requirements(
        &hir.items,
        &typed.sigs,
        source,
    ));
    diagnostics.extend(crate::borrowck::check_adt_declarations(
        &hir.items,
        &typed.sigs,
        source,
    ));
    diagnostics.extend(crate::borrowck::check_impl_supertraits_from(
        &hir.items,
        &typed.sigs,
        source.impls,
    ));
    diagnostics.extend(crate::borrowck::check_impl_associated_bounds_from(
        &hir.items,
        &typed.sigs,
        source.impls,
    ));
    diagnostics.extend(crate::borrowck::check_impl_associated_values_from(
        &hir.items,
        &typed.sigs,
        source.impls,
    ));
    let (found, failed) = check_patterns(hir, typed, &bodies, &consts, &unchecked, true, imported);
    diagnostics.extend(found);
    // Each function's closures, grouped once rather than searched per body.
    let mut closures_of: rustc_hash::FxHashMap<FunctionId, Vec<_>> =
        rustc_hash::FxHashMap::default();
    for entry @ ((c, _), _) in &closures {
        if let ClosureOwner::Function(owner) = c.owner {
            closures_of.entry(owner).or_default().push(entry);
        }
    }
    let check_function = |id: FunctionId, body: &Body| {
        if failed.contains(&id) {
            return Vec::new();
        }
        if let Some(provider) = shared(ClosureOwner::Function(id)) {
            let built = provider
                .built(&hir.items, &typed.sigs, ClosureOwner::Function(id))
                .expect("built above");
            let mut diagnostics = built.errors;
            diagnostics.extend(built.closure_errors);
            return diagnostics;
        }
        let data = &hir.items.functions[id];
        // Check each function with its closures. A nested closure contributes
        // requirements to the closure or function that creates it.
        let mut own: Vec<_> = closures_of
            .get(&id)
            .into_iter()
            .flatten()
            .copied()
            .filter(|((c, kind), _)| typed.bodies[id].closures[c.expr].kind == *kind)
            .collect();
        own.sort_by_key(|((c, _), _)| c.expr.into_raw());
        let mut requirements = crate::borrowck::Requirements::default();
        let mut closure_errors = Vec::new();
        for ((c, _), closure) in own {
            let (errors, required) = check(closure, data.loc.file, false, &requirements);
            closure_errors.extend(errors);
            requirements.insert(*c, required);
        }
        // The archive retains synthetic constructors for unsized types.
        let executable_const = data.is_const
            && !(data.ctor.is_some() && typed.sigs.is_unsized(typed.sigs.fns[id].ret));
        let mut diagnostics = check(body, data.loc.file, executable_const, &requirements).0;
        diagnostics.extend(closure_errors);
        diagnostics
    };
    let parallel_threshold = 2 * MIN_BODY_CHECKS_PER_WORKER;
    let pending = || bodies.iter().filter(|(id, _)| !reused.contains(id));
    if flux_hir::workers::can_share(workers)
        && pending().take(parallel_threshold).count() == parallel_threshold
    {
        diagnostics.extend(check_functions_in_parallel(
            hir,
            typed,
            pending(),
            workers,
            check_function,
        ));
    } else {
        for (id, body) in pending() {
            diagnostics.extend(check_function(id, body));
        }
    }
    let mut const_values = imported
        .map(|i| i.mir().const_values.clone())
        .unwrap_or_default();
    let mut discriminants = imported
        .map(|i| i.mir().discriminants.clone())
        .unwrap_or_default();
    if diagnostics.is_empty() {
        diagnostics.extend(evaluate_consts(
            hir,
            typed,
            &bodies,
            &consts,
            &mut const_values,
            &mut discriminants,
            imported,
        ));
        let checked: Vec<_> = bodies
            .iter()
            .map(|(id, body)| (ClosureOwner::Function(id), body, true))
            .chain(closures.iter().map(|((c, _), body)| (c.owner, body, true)))
            // rustc lints associated constants even where they are unused.
            .chain(consts.iter().map(|(id, body)| {
                let associated = hir.items.consts[id].owner.is_some();
                (ClosureOwner::Const(id), body, associated)
            }))
            .collect();
        let (mut found, helpers) = share_checks(hir, typed, checked.len(), workers, |next| {
            let mut found = Vec::new();
            while let Some(job) = next() {
                let (owner, body, linted) = checked[job];
                // Enum sizes can depend on the discriminants just evaluated.
                let transmutes = if shared(owner).is_none() {
                    let parameters = closure_unsized_parameters(hir, owner);
                    let sigs = &typed.sigs;
                    crate::transmute::check(&hir.items, sigs, body, &parameters, &discriminants)
                } else {
                    Vec::new()
                };
                let mut lints = Vec::new();
                if linted {
                    crate::lint::check(body, &typed.sigs, &const_values, |name, diagnostic| {
                        lints.push((name, diagnostic));
                    });
                }
                if !transmutes.is_empty() || !lints.is_empty() {
                    found.push((job, transmutes, lints));
                }
            }
            found
        });
        for helper in helpers {
            found.extend(helper.expect("MIR lint checker panicked"));
        }
        found.sort_unstable_by_key(|&(job, ..)| job);
        for (job, transmutes, _) in &mut found {
            let file = closure_loc(hir, checked[*job].0).file;
            diagnostics.extend(
                transmutes
                    .drain(..)
                    .map(|d| flux_hir::Diagnostic { file, ..d }),
            );
        }
        for (job, _, lints) in found {
            let loc = closure_loc(hir, checked[job].0);
            for (name, mut diagnostic) in lints {
                use flux_hir::LintLevel;
                diagnostic.file = loc.file;
                match hir
                    .items
                    .lint_level_at(loc.module, loc.file, diagnostic.range, name)
                {
                    LintLevel::Allow => {}
                    LintLevel::Expect => hir.items.fulfill_lint_expectation_at(
                        loc.module,
                        loc.file,
                        diagnostic.range,
                        name,
                    ),
                    LintLevel::Warn => warnings.push(diagnostic),
                    LintLevel::Deny | LintLevel::Forbid => diagnostics.push(diagnostic),
                }
            }
        }
        let (unfulfilled_errors, unfulfilled_warnings) =
            hir.items.lint_expectation_diagnostics(crate::lint::NAMES);
        diagnostics.extend(unfulfilled_errors);
        warnings.extend(unfulfilled_warnings);
    }
    diagnostics.extend(crate::coroutine::check_recursive_layouts(
        hir,
        &typed.sigs,
        &closures,
    ));
    flux_hir::Diagnostic::sort(&mut diagnostics);
    flux_hir::Diagnostic::sort(&mut warnings);
    let mut mir = FileMir {
        panic_strategy: strategy,
        deferred_functions: Default::default(),
        bodies,
        closures,
        consts,
        const_values,
        discriminants,
        diagnostics,
        warnings,
        bugs,
    };
    if let Some(imported) = imported {
        imported.lend_builtins(&mut mir, lent);
    }
    // Code generation trusts the types of places: check them. The
    // libraries' were checked when they were built.
    if cfg!(debug_assertions) {
        let errors = crate::validate::validate_owners(hir, &typed.sigs, &mir, &|owner| {
            shared(owner).is_none()
        });
        assert!(
            errors.is_empty(),
            "ill-typed MIR:\n  {}",
            errors.join("\n  ")
        );
    }
    mir
}

/// The functions that `bodies` call, name as values or put in vtables, in order
/// and with repeats.
fn references<'a>(
    items: &flux_hir::ItemTree,
    bodies: impl Iterator<Item = &'a Body>,
) -> Vec<FunctionId> {
    let mut found = Vec::new();
    for body in bodies {
        found.extend(body.callees());
        found.extend(body.object_methods(items));
    }
    found
}

/// Builds the MIR of `functions` and their closures on `workers` threads, this
/// one included, and on idle slots. Each result is what [`Built::function`]
/// returns for the function, whichever thread builds it, with its references.
fn build_functions_ahead(
    hir: &Hir,
    typed: &TypedFile,
    imported: Option<&crate::imported::ImportedMir>,
    strategy: crate::PanicStrategy,
    functions: &[FunctionId],
    workers: usize,
) -> rustc_hash::FxHashMap<FunctionId, (Built, Vec<FunctionId>)> {
    if functions.len() < 2 * MIN_BODY_CHECKS_PER_WORKER {
        return Default::default();
    }
    // Start large bodies first, so that no worker ends with one alone.
    let mut queue = functions.to_vec();
    queue.sort_by_cached_key(|&id| {
        std::cmp::Reverse(hir.body(id).map_or(0, |(body, _)| body.exprs.len()))
    });
    let (own, helpers) = share_checks(hir, typed, queue.len(), workers, |next| {
        let mut built = Vec::new();
        while let Some(job) = next() {
            let id = queue[job];
            let function = Built::function(hir, typed, id, strategy, imported);
            let closures = function.closures.iter().map(|closure| &closure.body);
            let bodies = std::iter::once(&function.body).chain(closures);
            let references = references(&hir.items, bodies);
            built.push((id, (function, references)));
        }
        built
    });
    let mut built: rustc_hash::FxHashMap<_, _> = own.into_iter().collect();
    // A body whose building panicked is built again in its turn, where the
    // panic reaches the caller as it always did.
    built.extend(helpers.into_iter().flatten().flatten());
    built
}

/// Shares jobs that query the types of one crate. This thread has the caches
/// for that already, and each helper makes its own.
fn share_checks<T: Send>(
    hir: &Hir,
    typed: &TypedFile,
    jobs: usize,
    workers: usize,
    work: impl Fn(&mut dyn FnMut() -> Option<usize>) -> T + Sync,
) -> (T, Vec<std::thread::Result<T>>) {
    let per_thread = MIN_BODY_CHECKS_PER_WORKER;
    flux_hir::workers::share(jobs, workers, per_thread, |next, helps| {
        if !helps {
            return work(next);
        }
        let _queries = flux_solve::remember_solver_queries(&hir.items, &typed.sigs);
        let _fields = flux_solve::remember_field_types(&typed.sigs);
        let _headers = flux_solve::remember_impl_headers(&hir.items, &typed.sigs);
        flux_ty::regions::with_projection_outlives_cache(&hir.items, &typed.sigs, || work(next))
    })
}

/// Checks the methods of trait `impl` blocks against their traits' methods.
fn check_impl_methods(
    hir: &Hir,
    typed: &TypedFile,
    first: u32,
    workers: usize,
) -> Vec<flux_hir::Diagnostic> {
    let methods = crate::borrowck::impl_methods(&hir.items, first);
    let (mut failed, helpers) = share_checks(hir, typed, methods.len(), workers, |next| {
        let mut failed = Vec::new();
        while let Some(job) = next() {
            if let Some(diagnostic) = methods[job].check(&hir.items, &typed.sigs) {
                failed.push((job, diagnostic));
            }
        }
        failed
    });
    for helper in helpers {
        failed.extend(helper.expect("impl method checker panicked"));
    }
    failed.sort_unstable_by_key(|&(job, _)| job);
    failed
        .into_iter()
        .map(|(_, diagnostic)| diagnostic)
        .collect()
}

/// Checks functions in parallel and returns their diagnostics in arena order.
fn check_functions_in_parallel<'a>(
    hir: &Hir,
    typed: &TypedFile,
    bodies: impl Iterator<Item = (FunctionId, &'a Body)>,
    workers: usize,
    check: impl Fn(FunctionId, &Body) -> Vec<flux_hir::Diagnostic> + Sync,
) -> Vec<flux_hir::Diagnostic> {
    let mut queue: Vec<_> = bodies.collect();
    // Start large bodies early so one worker does not inherit them all near
    // the end. Merge diagnostics independently of the work queue order.
    queue.sort_unstable_by_key(|(_, body)| std::cmp::Reverse(body.locals.len()));
    let (mut failed, helpers) = share_checks(hir, typed, queue.len(), workers, |next| {
        let mut failed = Vec::new();
        while let Some(job) = next() {
            let (id, body) = queue[job];
            let diagnostics = check(id, body);
            if !diagnostics.is_empty() {
                failed.push((id, diagnostics));
            }
        }
        failed
    });
    for helper in helpers {
        failed.extend(helper.expect("MIR body checker panicked"));
    }
    failed.sort_unstable_by_key(|(id, _)| id.into_raw());
    failed
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .collect()
}

#[test]
fn parallel_body_checks_preserve_closure_diagnostics() {
    use std::fmt::Write;

    let mut source = String::new();
    for index in 0..2 * MIN_BODY_CHECKS_PER_WORKER {
        writeln!(
            source,
            "fn f_{index}(value: String) -> usize {{
                let length = || {{ let inner = || value.len(); inner() }};
                drop(value);
                length()
            }}"
        )
        .unwrap();
    }
    let (_, _, hir) = flux_hir::lower_text("parallel-checks.rs", &source);
    let typed = crate::check_file(&hir);
    assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
    let check = |workers| {
        build_file_inner(
            &hir,
            &typed,
            None,
            &[],
            crate::PanicStrategy::Abort,
            workers,
            None,
        )
    };
    let serial = check(1);
    assert_eq!(serial.diagnostics.len(), 2 * MIN_BODY_CHECKS_PER_WORKER);
    assert_eq!(check(4).diagnostics, serial.diagnostics);
}

#[test]
fn parallel_body_building_gives_the_same_mir() {
    use std::fmt::Write;

    let mut source = String::new();
    for index in 0..4 * MIN_BODY_CHECKS_PER_WORKER {
        writeln!(
            source,
            "fn f_{index}(values: &[u32], text: String) -> usize {{
                let scale = |n: u32| n as usize * {index};
                let total: usize = values.iter().map(|&n| scale(n)).sum();
                let length = move || text.len() + total;
                {moved}
                length()
            }}",
            moved = if index % 5 == 0 { "drop(text);" } else { "" },
        )
        .unwrap();
    }
    let (_, _, hir) = flux_hir::lower_text("parallel-building.rs", &source);
    let typed = crate::check_file(&hir);
    assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
    let build = |workers| {
        let mir = build_file_inner(
            &hir,
            &typed,
            None,
            &[],
            crate::PanicStrategy::Abort,
            workers,
            None,
        );
        let bodies: Vec<_> = hir
            .bodies
            .iter()
            .map(|(id, _)| format!("{:?}", mir.bodies.get(id)))
            .collect();
        let mut closures: Vec<_> = mir
            .closures
            .iter()
            .filter(|((id, _), _)| matches!(id.owner, ClosureOwner::Function(f) if hir.body(f).is_some()))
            .map(|(key, body)| format!("{key:?} {body:?}"))
            .collect();
        closures.sort_unstable();
        (bodies, closures, mir.diagnostics)
    };
    let serial = build(1);
    assert!(!serial.2.is_empty());
    assert!(build(4) == serial);
}

/// What building `bodies`, `closures` and `consts` lowered to
/// `unreachable` because type checking should have ruled it out, as
/// errors.
fn bugs(
    hir: &Hir,
    bodies: &FunctionBodies,
    closures: &rustc_hash::FxHashMap<(flux_ty::ClosureId, flux_ty::ClosureKind), Body>,
    consts: &ArenaMap<flux_hir::Const, Body>,
) -> Vec<flux_hir::Diagnostic> {
    let functions = bodies
        .iter()
        .map(|(id, body)| (hir.items.functions[id].loc.file, body));
    let closures = (closures.iter()).map(|((c, _), body)| (closure_loc(hir, c.owner).file, body));
    let consts = consts
        .iter()
        .map(|(id, body)| (hir.items.consts[id].loc.file, body));
    let mut found: Vec<flux_hir::Diagnostic> = functions
        .chain(closures)
        .chain(consts)
        .flat_map(|(file, body)| {
            body.bugs
                .iter()
                .map(move |&(range, what)| flux_hir::Diagnostic {
                    file,
                    ..flux_hir::Diagnostic::new(range, format!("internal compiler error: {what}"))
                })
        })
        .collect();
    flux_hir::Diagnostic::sort(&mut found);
    found.dedup();
    found
}

/// The initialization and borrow errors of the program's functions whose
/// signatures and bodies have none of `errors`, for when others do:
/// rustc borrow-checks every body that type-checked.
pub fn check_clean_bodies(
    hir: &Hir,
    typed: &TypedFile,
    errors: &[flux_hir::Diagnostic],
) -> Vec<flux_hir::Diagnostic> {
    check_clean_bodies_inner(hir, typed, errors, None)
}

/// Checks clean source bodies against decoded dependency constants and MIR.
pub fn check_clean_bodies_from(
    hir: &Hir,
    typed: &TypedFile,
    errors: &[flux_hir::Diagnostic],
    imported: &crate::imported::ImportedMir,
) -> Vec<flux_hir::Diagnostic> {
    check_clean_bodies_inner(hir, typed, errors, Some(imported))
}

fn check_clean_bodies_inner(
    hir: &Hir,
    typed: &TypedFile,
    errors: &[flux_hir::Diagnostic],
    imported: Option<&crate::imported::ImportedMir>,
) -> Vec<flux_hir::Diagnostic> {
    // Building MIR asks for the layouts and drops of the types it meets.
    if typed.sigs.infinite {
        return Vec::new();
    }
    let (mut diagnostics, failed) = check_clean_patterns(hir, typed, imported);
    for (id, _) in hir.bodies.iter() {
        if failed.contains(&id) {
            continue;
        }
        let Some(result) = typed.bodies.get(id) else {
            continue;
        };
        let data = &hir.items.functions[id];
        let range = data.item_range;
        let tainted = errors.iter().any(|d| {
            d.file == data.loc.file
                && range.start() <= d.range.start()
                && d.range.end() <= range.end()
        });
        let sig = &typed.sigs[id];
        if !hir.is_program(id)
            || tainted
            || !result.diagnostics.is_empty()
            || sig.params.contains(&Ty::ERROR)
            || sig.ret == Ty::ERROR
        {
            continue;
        }
        let body =
            build_function_with_imports(hir, typed, id, crate::PanicStrategy::Abort, imported);
        let file = data.loc.file;
        // Its closures first, for what they require of it.
        let mut found: Vec<ExprId> = result.closures.iter().map(|(e, _)| e).collect();
        found.sort_by_key(|e| e.into_raw());
        let mut requirements = crate::borrowck::Requirements::default();
        let mut errors = Vec::new();
        for expr in found {
            let closure = build_closure_with_imports(
                hir,
                typed,
                ClosureOwner::Function(id),
                expr,
                crate::PanicStrategy::Abort,
                imported,
            );
            let (found, required) = check_body(hir, typed, &closure, false, &requirements);
            errors.extend(found);
            requirements.insert(
                flux_ty::ClosureId {
                    owner: ClosureOwner::Function(id),
                    expr,
                },
                required,
            );
        }
        let (found, _) = check_body(hir, typed, &body, data.is_const, &requirements);
        diagnostics.extend(
            found
                .into_iter()
                .chain(errors)
                .map(|d| flux_hir::Diagnostic { file, ..d }),
        );
    }
    diagnostics
}

/// [`check_patterns`] where other bodies have errors: with the values
/// of the constants that have none, and call only functions that have
/// none. Constants that fail are not reported.
fn check_clean_patterns(
    hir: &Hir,
    typed: &TypedFile,
    imported: Option<&crate::imported::ImportedMir>,
) -> (Vec<flux_hir::Diagnostic>, Vec<FunctionId>) {
    if !has_deferred_patterns(typed) {
        return Default::default();
    }
    let clean = |result: Option<&std::sync::Arc<InferenceResult>>| {
        result.is_some_and(|r| r.diagnostics.is_empty())
    };
    let shared = |owner| crate::imported::SharedMir::of(hir, imported, owner);
    let mut queue = Vec::new();
    let mut consts = ArenaMap::new();
    for (id, _) in hir.const_bodies() {
        if clean(typed.consts.get(id)) && typed.sigs.consts.get(id) != Some(&Ty::ERROR) {
            let body = match shared(ClosureOwner::Const(id)) {
                Some(provider) => {
                    provider
                        .built(&hir.items, &typed.sigs, ClosureOwner::Const(id))
                        .expect("checked constant has MIR")
                        .body
                }
                None => build_const(hir, typed, id, imported),
            };
            queue.extend(body.callees());
            consts.insert(id, body);
        }
    }
    let mut bodies = FunctionBodies::default();
    // The callees whose targets are queued already.
    let mut expanded = rustc_hash::FxHashSet::default();
    while let Some(id) = queue.pop() {
        if bodies.get(id).is_some() || hir.body(id).is_none() || !clean(typed.bodies.get(id)) {
            continue;
        }
        let body = match shared(ClosureOwner::Function(id)) {
            Some(provider) => {
                provider
                    .built(&hir.items, &typed.sigs, ClosureOwner::Function(id))
                    .expect("it has a body")
                    .body
            }
            None => {
                build_function_with_imports(hir, typed, id, crate::PanicStrategy::Abort, imported)
            }
        };
        let mut callees = body.callees();
        callees.extend(body.object_methods(&hir.items));
        for callee in callees {
            if expanded.insert(callee) {
                queue.extend(flux_ty::call_targets(&hir.items, callee));
            }
        }
        bodies.insert(id, body);
    }
    check_patterns(hir, typed, &bodies, &consts, &[], false, imported)
}

/// Whether some body's pattern checks wait for the values of
/// constants.
fn has_deferred_patterns(typed: &TypedFile) -> bool {
    let functions = typed.bodies.iter().map(|(_, r)| r);
    functions
        .chain(typed.consts.iter().map(|(_, r)| r))
        .any(|r| r.deferred_pats)
}

/// Checks one ordinary function using the previous check's constant tables.
/// The caller must establish that its declaration and other inputs are still
/// valid. A failed check or a body requiring cross-body work returns false.
pub fn check_isolated_function(
    hir: &Hir,
    typed: &TypedFile,
    function: FunctionId,
    imported: &ImportedMir,
    baseline: &FileMir,
) -> bool {
    checked_isolated_function(hir, typed, function, imported, baseline).is_some()
}

/// Returns the checked MIR of an ordinary function whose other inputs match.
pub fn checked_isolated_function(
    hir: &Hir,
    typed: &TypedFile,
    function: FunctionId,
    imported: &ImportedMir,
    baseline: &FileMir,
) -> Option<CheckedFunction> {
    let _queries = flux_solve::remember_solver_queries(&hir.items, &typed.sigs);
    let _fields = flux_solve::remember_field_types(&typed.sigs);
    let _headers = flux_solve::remember_impl_headers(&hir.items, &typed.sigs);
    let owner = ClosureOwner::Function(function);
    let result = &typed.bodies[function];
    if !result.reusable()
        || result.deferred_pats
        || !result.opaques.is_empty()
        || !result.missing_lens.is_empty()
        || !result.new_arg_tys.is_empty()
    {
        return None;
    }
    flux_ty::regions::with_projection_outlives_cache(&hir.items, &typed.sigs, || {
        let mut built = Built::function(
            hir,
            typed,
            function,
            baseline.panic_strategy,
            Some(imported),
        );
        let bodies = || {
            std::iter::once(&built.body).chain(built.closures.iter().map(|closure| &closure.body))
        };
        for body in bodies() {
            if !body.bugs.is_empty()
                || !body.promoted.is_empty()
                || !body.inline_constants.is_empty()
                || crate::auto_traits::constructs_coroutine(&hir.items, body)
                || body.const_items().into_iter().any(|constant| {
                    baseline
                        .const_values
                        .get(constant.konst, constant.args)
                        .is_none()
                })
            {
                return None;
            }
            let mut linted = false;
            crate::lint::check(body, &typed.sigs, &baseline.const_values, |_, _| {
                linted = true
            });
            if linted
                || !crate::transmute::check(
                    &hir.items,
                    &typed.sigs,
                    body,
                    &closure_unsized_parameters(hir, owner),
                    &baseline.discriminants,
                )
                .is_empty()
            {
                return None;
            }
        }
        built.check(hir, typed, hir.items.functions[function].loc.file, false);
        built.validate(hir, typed, owner);
        (built.errors.is_empty()
            && built.closure_errors.is_empty()
            && imported.mir().deferred_error().is_none())
        .then_some(CheckedFunction {
            body: built.body,
            closures: built.closures,
        })
    })
}

/// The checks of the patterns that name constants, with the values of
/// the constants, evaluated from `bodies` and `consts` but those in
/// `skip`; and the functions they fail in. With `report`, constants
/// whose evaluation fails are reported, as rustc does (E0080).
fn check_patterns(
    hir: &Hir,
    typed: &TypedFile,
    bodies: &FunctionBodies,
    consts: &ArenaMap<flux_hir::Const, Body>,
    skip: &[ConstId],
    report: bool,
    imported: Option<&crate::imported::ImportedMir>,
) -> (Vec<flux_hir::Diagnostic>, Vec<FunctionId>) {
    if !has_deferred_patterns(typed) {
        return Default::default();
    }
    let items = &hir.items;
    let names = |id: ConstId| items.const_name(id);
    let mut evaluator = crate::eval::Evaluator::new(items, &typed.sigs, bodies, consts, &names);
    if let Some(imported) = imported {
        evaluator = evaluator.with_provider(imported);
    }
    let mut unsupported_patterns = Vec::new();
    let (mut diagnostics, failed) = flux_ty::check_deferred_patterns(hir, typed, &mut |c| {
        if skip.contains(&c.konst) {
            return None;
        }
        fn pattern(
            evaluator: &mut crate::eval::Evaluator<'_>,
            value: crate::eval::Value,
            ty: Ty,
            range: TextRange,
        ) -> Option<flux_ty::PatternConst> {
            use crate::eval::Value;
            use flux_ty::PatternConst;
            let (items, sigs) = (evaluator.items, evaluator.sigs);
            let ty = flux_solve::traits::normalize(items, sigs, &[], ty);
            if !flux_ty::structural_pattern_type(items, sigs, ty) {
                return None;
            }
            if let Some(element) = flux_ty::slice_pattern_element(ty) {
                let values = evaluator.slice_pattern_elements(&value, ty, range).ok()??;
                let fields = values
                    .iter()
                    .cloned()
                    .map(|value| pattern(evaluator, value, element, range))
                    .collect::<Option<Vec<_>>>()?;
                return Some(PatternConst::Slice(fields));
            }
            Some(match value {
                Value::Int { bits, ty } if ty.is_signed() => {
                    PatternConst::Scalar(crate::eval::sign_extend(bits, ty))
                }
                Value::Int { bits, .. } => PatternConst::Scalar(bits as i128),
                Value::Bool(value) => PatternConst::Scalar(value as i128),
                Value::Float { bits, ty } => {
                    let nan = match ty {
                        flux_ty::FloatTy::F32 => f32::from_bits(bits as u32).is_nan(),
                        flux_ty::FloatTy::F64 => f64::from_bits(bits).is_nan(),
                    };
                    if nan {
                        return None;
                    }
                    PatternConst::Float(bits)
                }
                Value::RawAddr(address) if matches!(ty.kind(), TyKind::RawPtr(_, pointee) if !sigs.is_unsized(pointee)) => {
                    PatternConst::Scalar(i128::from(address))
                }
                Value::Aggregate(fields) => {
                    let types = match ty.kind() {
                        TyKind::Array(elem, _) => vec![elem; fields.len()],
                        _ => flux_solve::fields(sigs, ty)?.to_vec(),
                    };
                    PatternConst::Aggregate(
                        fields
                            .iter()
                            .cloned()
                            .zip(types)
                            .map(|(v, t)| pattern(evaluator, v, t, range))
                            .collect::<Option<Vec<_>>>()?,
                    )
                }
                Value::Variant { index, fields, .. } => {
                    let types = flux_solve::variant_fields(sigs, ty, index)?;
                    PatternConst::Variant {
                        index,
                        fields: fields
                            .iter()
                            .cloned()
                            .zip(types)
                            .map(|(v, &t)| pattern(evaluator, v, t, range))
                            .collect::<Option<Vec<_>>>()?,
                    }
                }
                _ => return None,
            })
        }
        let value = evaluator.eval_instance(c).ok()?;
        let ty = flux_solve::traits::normalize(
            items,
            &typed.sigs,
            &[],
            typed.sigs.consts[c.konst].subst(c.args),
        );
        let result = if ty == Ty::new(TyKind::Ref(flux_ty::Mutability::Not, Ty::STR)) {
            evaluator
                .is_string_pattern(&value, items.consts[c.konst].def_range)
                .ok()
                .filter(|&valid| valid)
                .map(|_| flux_ty::PatternConst::Str)
        } else {
            pattern(&mut evaluator, value, ty, items.consts[c.konst].def_range)
        };
        if result.is_none() && !unsupported_patterns.contains(&c.konst) {
            unsupported_patterns.push(c.konst);
        }
        result
    });
    for konst in unsupported_patterns {
        let data = &items.consts[konst];
        diagnostics.push(flux_hir::Diagnostic {
            file: data.loc.file,
            range: data.def_range,
            message:
                "constant patterns with non-structural or unsupported fields are not supported yet"
                    .into(),
        });
    }
    if report {
        diagnostics.extend(eval_failures(items, &evaluator));
    }
    (diagnostics, failed)
}

/// The constants whose evaluation failed, as rustc reports them: at the
/// constant, once each.
pub(crate) fn eval_failures(
    items: &flux_hir::ItemTree,
    evaluator: &crate::eval::Evaluator<'_>,
) -> Vec<flux_hir::Diagnostic> {
    let mut diagnostics: Vec<flux_hir::Diagnostic> = Vec::new();
    for (c, e) in &evaluator.failures {
        let mut d = flux_hir::Diagnostic::new(e.range, e.message.clone());
        d.file = items.consts[c.konst].loc.file;
        if !diagnostics.contains(&d) {
            diagnostics.push(d);
        }
    }
    diagnostics
}

/// A body's initialization and borrow errors, and if it is of a
/// constant or `const fn`, its drops that would run code.
fn check_body(
    hir: &Hir,
    typed: &TypedFile,
    body: &Body,
    is_const: bool,
    requirements: &crate::borrowck::Requirements,
) -> (
    Vec<flux_hir::Diagnostic>,
    crate::borrowck::ClosureRequirements,
) {
    check_body_in(hir, typed, body, is_const, requirements, None)
}

fn check_body_in(
    hir: &Hir,
    typed: &TypedFile,
    body: &Body,
    is_const: bool,
    requirements: &crate::borrowck::Requirements,
    enclosing_function: Option<flux_hir::FunctionId>,
) -> (
    Vec<flux_hir::Diagnostic>,
    crate::borrowck::ClosureRequirements,
) {
    let mut found = body.init_errors.clone();
    for constant in &body.inline_constants {
        let enclosing_function = body.owner.or(enclosing_function);
        found.extend(check_body_in(hir, typed, constant, true, requirements, enclosing_function).0);
    }
    found.extend(crate::alignment::check(body, &hir.items, &typed.sigs));
    let (errors, required) = crate::borrowck::check_with_enclosing(
        body,
        &hir.items,
        &typed.sigs,
        requirements,
        enclosing_function,
    );
    found.extend(errors);
    if is_const {
        found.extend(crate::drops::check_const(body));
    }
    (found, required)
}

/// A body's MIR and its closures', and what checking them found.
#[derive(Clone)]
pub(crate) struct Built {
    pub(crate) body: Body,
    /// Its closures, innermost first.
    pub(crate) closures: Vec<BuiltClosure>,
    /// What checking its closures found, in their order, once checked.
    pub(crate) closure_errors: Vec<flux_hir::Diagnostic>,
    /// What checking it found, with what its closures require of it.
    pub(crate) errors: Vec<flux_hir::Diagnostic>,
}

/// A closure's body, as the method of its own kind's trait, and the
/// shims of the other kinds' methods, which call it.
#[derive(Clone)]
pub(crate) struct BuiltClosure {
    pub(crate) id: flux_ty::ClosureId,
    pub(crate) kind: flux_ty::ClosureKind,
    pub(crate) body: Body,
    pub(crate) shims: Vec<(flux_ty::ClosureKind, Body)>,
}

/// One successfully checked function and the MIR of its closures.
#[derive(Clone)]
pub struct CheckedFunction {
    body: Body,
    closures: Vec<BuiltClosure>,
}

impl CheckedFunction {
    /// Checks whether the function's closures still have the same encoded MIR.
    pub fn unchanged_closures(&self, mir: &FileMir, function: FunctionId) -> bool {
        use flux_hir::flib::{Encode, Encoder};

        let encode = |body: &Body| {
            let mut encoder = Encoder::new();
            body.encode(&mut encoder).ok()?;
            Some(encoder.into_bytes())
        };
        self.closures_match(mir, function, |old, new| {
            encode(old)
                .zip(encode(new))
                .is_some_and(|(old, new)| old == new)
        })
    }

    fn closures_match(
        &self,
        mir: &FileMir,
        function: FunctionId,
        matches: impl Fn(&Body, &Body) -> bool,
    ) -> bool {
        let old_count = mir
            .closures
            .keys()
            .filter(|(id, _)| id.owner == ClosureOwner::Function(function))
            .count();
        let new_count = self
            .closures
            .iter()
            .map(|closure| 1 + closure.shims.len())
            .sum();
        old_count == new_count
            && self.closures.iter().all(|closure| {
                mir.closures
                    .get(&(closure.id, closure.kind))
                    .is_some_and(|body| matches(body, &closure.body))
                    && closure.shims.iter().all(|(mode, shim)| {
                        mir.closures
                            .get(&(closure.id, *mode))
                            .is_some_and(|body| matches(body, shim))
                    })
            })
    }

    /// Replaces an ordinary function and returns its previous body. The set
    /// of constants evaluated by the full crate check stays the same.
    pub fn replace(
        self,
        items: &flux_hir::ItemTree,
        mir: &mut FileMir,
        function: FunctionId,
    ) -> Option<Body> {
        let previous = mir.bodies.get(function)?;
        let restricted = mir.restricted_builtin_functions().is_some();
        let same_inputs = |before: &Body, after: &Body| {
            !crate::auto_traits::constructs_coroutine(items, before)
                && before.promoted.is_empty()
                && before.inline_constants.is_empty()
                && before.const_items() == after.const_items()
                && (!restricted
                    || (before.callees() == after.callees()
                        && before.object_methods(items) == after.object_methods(items)))
        };
        if !same_inputs(previous, &self.body) {
            return None;
        }
        // Restricted built-in providers contain only the bodies reached by
        // the full crate check. Keep that reachability proof for closures too.
        if !self.closures_match(mir, function, same_inputs) {
            return None;
        }
        let previous = mir.bodies.insert(function, self.body);
        mir.closures
            .retain(|(id, _), _| id.owner != ClosureOwner::Function(function));
        for closure in self.closures {
            mir.closures
                .insert((closure.id, closure.kind), closure.body);
            for (mode, body) in closure.shims {
                mir.closures.insert((closure.id, mode), body);
            }
        }
        previous
    }

    /// Retains MIR that can be reused without replaying constant promotion.
    pub fn retain(mir: &FileMir, function: FunctionId, types: &InferenceResult) -> Option<Self> {
        let retain = |body: &Body| {
            (body.promoted.is_empty() && body.inline_constants.is_empty()).then(|| body.clone())
        };
        let body = retain(mir.bodies.get(function)?)?;
        let closures = types
            .closures
            .iter()
            .map(|(expr, info)| {
                use crate::ClosureKind;

                let id = flux_ty::ClosureId {
                    owner: ClosureOwner::Function(function),
                    expr,
                };
                let kind = info.kind;
                let body = retain(mir.closures.get(&(id, kind))?)?;
                let shims = [ClosureKind::Fn, ClosureKind::FnMut, ClosureKind::FnOnce]
                    .into_iter()
                    .filter(|&mode| mode != kind)
                    .filter_map(|mode| {
                        mir.closures
                            .get(&(id, mode))
                            .map(|body| (mode, body.clone()))
                    })
                    .collect();
                Some(BuiltClosure {
                    id,
                    kind,
                    body,
                    shims,
                })
            })
            .collect::<Option<_>>()?;
        Some(Self { body, closures })
    }
}

impl Built {
    /// Constant `konst`'s value and its closures, unchecked.
    pub(crate) fn konst(
        hir: &Hir,
        typed: &TypedFile,
        konst: ConstId,
        strategy: crate::PanicStrategy,
        imported: Option<&ImportedMir>,
    ) -> Built {
        Built::of(
            build_const(hir, typed, konst, imported),
            hir,
            typed,
            ClosureOwner::Const(konst),
            strategy,
            imported,
        )
    }

    /// Function `function`'s body and its closures, unchecked.
    pub(crate) fn function(
        hir: &Hir,
        typed: &TypedFile,
        function: FunctionId,
        strategy: crate::PanicStrategy,
        imported: Option<&ImportedMir>,
    ) -> Built {
        let body = build_function_with_imports(hir, typed, function, strategy, imported);
        Built::of(
            body,
            hir,
            typed,
            ClosureOwner::Function(function),
            strategy,
            imported,
        )
    }

    fn of(
        body: Body,
        hir: &Hir,
        typed: &TypedFile,
        owner: ClosureOwner,
        strategy: crate::PanicStrategy,
        imported: Option<&ImportedMir>,
    ) -> Built {
        let mut found: Vec<ExprId> = closure_types(typed, owner)
            .closures
            .iter()
            .map(|(e, _)| e)
            .collect();
        found.sort_by_key(|e| e.into_raw());
        let closures = found
            .into_iter()
            .map(|expr| BuiltClosure {
                id: flux_ty::ClosureId { owner, expr },
                kind: closure_types(typed, owner).closures[expr].kind,
                body: build_closure_with_imports(hir, typed, owner, expr, strategy, imported),
                shims: if strategy == crate::PanicStrategy::Abort {
                    closure_shims(hir, typed, owner, expr)
                } else {
                    closure_shims_with_panic_strategy(hir, typed, owner, expr, strategy)
                },
            })
            .collect();
        Built {
            body,
            closures,
            closure_errors: Vec::new(),
            errors: Vec::new(),
        }
    }

    /// Checks its closures, then the body, which is `is_const`'s, with
    /// what they require of it; their errors are in `file`. Shims need
    /// no checks.
    pub(crate) fn check(
        &mut self,
        hir: &Hir,
        typed: &TypedFile,
        file: flux_hir::FileId,
        is_const: bool,
    ) {
        let in_file = |found: Vec<flux_hir::Diagnostic>| {
            found
                .into_iter()
                .map(|d| flux_hir::Diagnostic { file, ..d })
                .collect::<Vec<_>>()
        };
        let mut requirements = crate::borrowck::Requirements::default();
        for closure in &self.closures {
            let (found, required) = check_body(hir, typed, &closure.body, false, &requirements);
            self.closure_errors.extend(in_file(found));
            requirements.insert(closure.id, required);
        }
        let (found, _) = check_body(hir, typed, &self.body, is_const, &requirements);
        self.errors = in_file(found);
    }

    /// Panics, in debug builds, if its bodies, `owner`'s, are ill-typed.
    pub(crate) fn validate(&self, hir: &Hir, typed: &TypedFile, owner: ClosureOwner) {
        if !cfg!(debug_assertions) {
            return;
        }
        let validate = |closure, body| {
            crate::validate::validate_in(&hir.items, &typed.sigs, owner, closure, body)
        };
        let mut errors = validate(false, &self.body);
        for closure in &self.closures {
            errors.extend(validate(true, &closure.body));
            for (_, shim) in &closure.shims {
                errors.extend(validate(true, shim));
            }
        }
        assert!(
            errors.is_empty(),
            "ill-typed MIR:\n  {}",
            errors.join("\n  ")
        );
    }
}

/// Evaluates the constants rustc evaluates: enums' discriminants
/// first, as rustc checks enums before evaluating constants, then free
/// constants, and those that code without generic parameters names,
/// with the arguments it gives, whether it is used or not. Errors are
/// E0080, at the value of the constant that failed. The other constants
/// without generic parameters are evaluated for their values only;
/// those with some, for the instances code generation needs.
fn evaluate_consts(
    hir: &Hir,
    typed: &TypedFile,
    bodies: &FunctionBodies,
    consts: &ArenaMap<flux_hir::Const, Body>,
    values: &mut crate::eval::ConstValues,
    discriminants: &mut crate::Discriminants,
    imported: Option<&crate::imported::ImportedMir>,
) -> Vec<flux_hir::Diagnostic> {
    let items = &hir.items;
    let names = |id: ConstId| items.const_name(id);
    let mut evaluator = crate::eval::Evaluator::new(items, &typed.sigs, bodies, consts, &names);
    if let Some(imported) = imported {
        evaluator = evaluator.with_provider(imported);
    }
    let mut checked = evaluate_discriminants(
        items,
        &mut evaluator,
        discriminants,
        imported.map_or(0, |i| i.source_counts().structs),
    );
    let mut wanted: Vec<flux_ty::ConstInstance> = items
        .consts
        .iter()
        .filter(|&(id, data)| data.owner.is_none() && consts.get(id).is_some())
        .map(|(konst, _)| flux_ty::ConstInstance { konst, args: &[] })
        .collect();
    let concrete = bodies
        .iter()
        .filter(|&(id, _)| {
            let data = &items.functions[id];
            data.generics.is_empty()
                && flux_solve::traits::owner_param_count(items, data.owner) == 0
        })
        .map(|(_, body)| body)
        .chain(
            consts
                .iter()
                .filter(|&(id, _)| !is_generic_const(items, id))
                .map(|(_, body)| body),
        );
    for body in concrete {
        for c in body.const_items() {
            if !c.args.iter().any(|a| a.has_params()) && !wanted.contains(&c) {
                wanted.push(c);
            }
        }
    }
    for &c in &wanted {
        if let Ok(value) = evaluator.eval_instance(c) {
            if c.args.is_empty() {
                values.items.insert(c.konst, value);
            } else {
                values.instances.insert(c, value);
            }
        }
    }
    let mut diagnostics = eval_failures(items, &evaluator);
    diagnostics.append(&mut checked);
    for (id, _) in items.consts.iter() {
        if consts.get(id).is_some()
            && !is_generic_const(items, id)
            && values.items.get(id).is_none()
            && let Ok(value) = evaluator.eval_const(id)
        {
            values.items.insert(id, value);
        }
    }
    diagnostics
}

/// Evaluates the discriminants of every enum with some written as
/// expressions other than literals, into `table`, and checks them as
/// rustc does: one counted past the type's maximum is E0370 (and wraps
/// around), and a value assigned more than once E0081, at the enum.
/// Evaluation errors are the evaluator's failures.
fn evaluate_discriminants(
    items: &ItemTree,
    evaluator: &mut crate::eval::Evaluator<'_>,
    table: &mut crate::Discriminants,
    first: u32,
) -> Vec<flux_hir::Diagnostic> {
    let mut diagnostics = Vec::new();
    for (id, s) in items.structs.iter().skip(first as usize) {
        if !s.has_const_discriminants() {
            continue;
        }
        let int = flux_ty::discriminant_ty(items, id);
        let error = |range, message: String| flux_hir::Diagnostic {
            file: s.loc.file,
            range,
            message,
        };
        let mut values: Vec<u128> = Vec::new();
        let mut failed = false;
        for (v, variant) in s.variants.iter().flatten().enumerate() {
            let value = match (variant.discriminant, values.last()) {
                (flux_hir::Discriminant::Const { offset, .. }, Some(&previous)) if offset > 0 => {
                    let next = crate::eval::truncate(previous.wrapping_add(1), int);
                    let wrapped = if int.is_signed() {
                        next == 1u128 << (int.bits() - 1)
                    } else {
                        next == 0
                    };
                    if wrapped {
                        diagnostics.push(error(
                            variant.name_range,
                            "enum discriminant overflowed".to_owned(),
                        ));
                    }
                    next
                }
                _ => match evaluator.discriminant(id, v as u32) {
                    Ok(bits) => bits,
                    Err(_) => {
                        failed = true;
                        break;
                    }
                },
            };
            values.push(value);
        }
        if failed {
            continue;
        }
        let mut reported = Vec::new();
        for (i, &value) in values.iter().enumerate() {
            if values[..i].contains(&value) && !reported.contains(&value) {
                reported.push(value);
                let shown = if int.is_signed() {
                    crate::eval::sign_extend(value, int).to_string()
                } else {
                    value.to_string()
                };
                diagnostics.push(error(
                    s.def_range,
                    format!("discriminant value `{shown}` assigned more than once"),
                ));
            }
        }
        table.insert(id, values.into());
    }
    diagnostics
}

/// Whether constant `id` has generic parameters: one of a trait, or of
/// a generic `impl` block.
fn is_generic_const(items: &flux_hir::ItemTree, id: ConstId) -> bool {
    match items.consts[id].owner {
        Some(flux_hir::Owner::Trait(_)) => true,
        Some(flux_hir::Owner::Impl(imp)) => !items.impls[imp].generics.is_empty(),
        None => false,
    }
}

/// Builds the MIR of constant `konst`'s value: a body without
/// parameters returning it.
pub(crate) fn build_const(
    hir: &Hir,
    typed: &TypedFile,
    konst: ConstId,
    imported: Option<&ImportedMir>,
) -> Body {
    let (body, source_map) = hir.const_body(konst).expect("constants built have values");
    let sig = flux_ty::FnSig {
        params: Box::default(),
        ret: flux_solve::traits::normalize_with_memberships(
            &hir.items,
            &typed.sigs,
            &flux_solve::traits::owner_projections(
                &hir.items,
                &typed.sigs,
                hir.items.consts[konst].owner,
            ),
            &flux_solve::traits::owner_predicates(
                &hir.items,
                &typed.sigs,
                hir.items.consts[konst].owner,
            ),
            typed.sigs.consts[konst],
        ),
    };
    let mut built = build_body(
        hir,
        typed,
        body,
        source_map,
        &typed.consts[konst],
        &sig,
        Item::Const(konst),
        imported,
        None,
    );
    built.constant_owner = Some(konst);
    built
}

/// Builds the MIR of `function`. Its body must have lowered and
/// type-checked without errors; anything erroneous becomes unreachable.
pub fn build(hir: &Hir, typed: &TypedFile, function: FunctionId) -> Body {
    build_with_panic_strategy(hir, typed, function, crate::PanicStrategy::Abort)
}

/// Builds a function's MIR with explicit panic behavior for cleanup analysis.
/// Unwind MIR is not accepted by code generation yet.
pub fn build_with_panic_strategy(
    hir: &Hir,
    typed: &TypedFile,
    function: FunctionId,
    strategy: crate::PanicStrategy,
) -> Body {
    build_function_with_imports(hir, typed, function, strategy, None)
}

pub(crate) fn build_function_with_imports(
    hir: &Hir,
    typed: &TypedFile,
    function: FunctionId,
    strategy: crate::PanicStrategy,
    imported: Option<&ImportedMir>,
) -> Body {
    let (body, source_map) = hir.body(function).expect("functions built have bodies");
    // Its associated types as its bounds and `impl` blocks say.
    let env = flux_solve::traits::projections_of(&hir.items, &typed.sigs, function);
    let memberships = flux_solve::traits::predicates_of(&hir.items, &typed.sigs, function);
    let data = &hir.items.functions[function];
    let unsized_params = flux_solve::unsized_params(&hir.items, data.owner, &data.generics);
    let norm = |ty| {
        flux_solve::traits::normalize_with_memberships_in(
            &hir.items,
            &typed.sigs,
            &env,
            &memberships,
            &unsized_params,
            ty,
        )
    };
    let sig = &typed.sigs[function];
    let sig = &flux_ty::FnSig {
        params: sig.params.iter().map(|&p| norm(p)).collect(),
        // What its body returns: its opaque types' hidden types.
        ret: norm(flux_solve::traits::reveal_own(
            &typed.sigs,
            function,
            sig.ret,
        )),
    };
    let data = &hir.items.functions[function];
    let mut built = build_body(
        hir,
        typed,
        body,
        source_map,
        &typed.bodies[function],
        sig,
        Item::Function(function, strategy),
        imported,
        None,
    );
    built.inherits_overflow_checks = data.inherits_overflow_checks;
    built
}

/// What a body is of.
#[derive(Clone, Copy)]
pub(super) enum Item {
    Function(FunctionId, crate::PanicStrategy),
    Const(ConstId),
    /// The closure expression `expr` in `owner`'s body.
    Closure(ClosureOwner, ExprId, crate::PanicStrategy),
}

/// Builds the closure's own call method with explicit exceptional cleanup.
pub fn build_closure_with_panic_strategy(
    hir: &Hir,
    typed: &TypedFile,
    owner: ClosureOwner,
    expr: ExprId,
    strategy: crate::PanicStrategy,
) -> Body {
    build_closure_with_imports(hir, typed, owner, expr, strategy, None)
}

/// Its captures are read through `self`, and its parameters bound from `args`.
fn build_closure_with_imports(
    hir: &Hir,
    typed: &TypedFile,
    owner: ClosureOwner,
    expr: ExprId,
    strategy: crate::PanicStrategy,
    imported: Option<&ImportedMir>,
) -> Body {
    let (body, source_map) = closure_body(hir, owner);
    let types = closure_types(typed, owner);
    let info = &types.closures[expr];
    let TyKind::Closure(_, args) = info.ty.kind() else {
        unreachable!("closures have closure types")
    };
    let parts = flux_ty::ClosureArgs::split(args);
    let env = closure_projections(hir, typed, owner);
    let norm = |ty| flux_solve::traits::normalize(&hir.items, &typed.sigs, &env, ty);
    let sig = flux_ty::FnSig {
        params: Box::new([closure_self(info.kind, info.ty), norm(parts.params())]),
        ret: norm(parts.ret()),
    };
    build_body(
        hir,
        typed,
        body,
        source_map,
        types,
        &sig,
        Item::Closure(owner, expr, strategy),
        imported,
        None,
    )
}

/// A captured place as written: `x`, `s.a`, `*r`.
fn capture_name(
    body: &flux_hir::Body,
    binding_types: &ArenaMap<Binding, Ty>,
    capture: &flux_ty::Capture,
    sigs: &flux_ty::Signatures,
    items: &ItemTree,
) -> String {
    let mut text = body.bindings[capture.binding].name.to_string();
    let mut ty = binding_types
        .get(capture.binding)
        .copied()
        .unwrap_or(Ty::ERROR);
    let proj = &capture.projection;
    for (i, &p) in proj.iter().enumerate() {
        match p {
            flux_ty::CaptureProj::Deref => {
                if !matches!(proj.get(i + 1), Some(flux_ty::CaptureProj::Field(_))) {
                    text = format!("*{text}");
                }
                ty = match ty.kind() {
                    TyKind::Ref(_, t) | TyKind::RawPtr(_, t) => t,
                    _ => Ty::ERROR,
                };
            }
            flux_ty::CaptureProj::Field(f) => {
                match ty.kind() {
                    TyKind::Adt(adt, _) => {
                        let name = items.structs[adt.strukt].variant(0).fields[f as usize].name;
                        text = format!("{text}.{name}");
                    }
                    _ => text = format!("{text}.{f}"),
                }
                ty = flux_solve::variant_fields(sigs, ty, 0)
                    .and_then(|fields| fields.get(f as usize).copied())
                    .unwrap_or(Ty::ERROR);
            }
        }
    }
    text
}

/// The type of `self` in the method of trait `kind` of a closure of type
/// `ty`.
fn closure_self(kind: flux_ty::ClosureKind, ty: Ty) -> Ty {
    match kind {
        flux_ty::ClosureKind::Fn => Ty::new(TyKind::Ref(Mutability::Not, ty)),
        flux_ty::ClosureKind::FnMut => Ty::new(TyKind::Ref(Mutability::Mut, ty)),
        flux_ty::ClosureKind::FnOnce => ty,
    }
}

/// The bodies of closure `expr` of `owner` as the methods of the traits
/// it implements beyond its own kind's, each a call of that one: as
/// `call_mut` of an `Fn` closure, `call(&*self, args)`; as `call_once`,
/// `call(&self, args)` and then a drop of `self`.
pub fn closure_shims(
    hir: &Hir,
    typed: &TypedFile,
    owner: ClosureOwner,
    expr: ExprId,
) -> Vec<(flux_ty::ClosureKind, Body)> {
    closure_shims_with_panic_strategy(hir, typed, owner, expr, crate::PanicStrategy::Abort)
}

/// Builds call adapters, preserving capture ownership on exceptional exits.
pub fn closure_shims_with_panic_strategy(
    hir: &Hir,
    typed: &TypedFile,
    owner: ClosureOwner,
    expr: ExprId,
    strategy: crate::PanicStrategy,
) -> Vec<(flux_ty::ClosureKind, Body)> {
    use flux_ty::ClosureKind;
    let items = &hir.items;
    let types = closure_types(typed, owner);
    let info = &types.closures[expr];
    let TyKind::Closure(_, args) = info.ty.kind() else {
        return Vec::new();
    };
    let parts = flux_ty::ClosureArgs::split(args);
    let env = closure_projections(hir, typed, owner);
    let norm = |ty| flux_solve::traits::normalize(items, &typed.sigs, &env, ty);
    let (params, ret) = (norm(parts.params()), norm(parts.ret()));
    let range = closure_body(hir, owner)
        .1
        .exprs
        .get(expr)
        .copied()
        .unwrap_or_default();
    let method = |kind: ClosureKind| {
        let t = flux_ty::fn_trait(items, kind)?;
        let name = match kind {
            ClosureKind::Fn => "call",
            ClosureKind::FnMut => "call_mut",
            ClosureKind::FnOnce => "call_once",
        };
        items.traits[t].function(items, Symbol::intern(name))
    };
    let Some(target) = method(info.kind) else {
        return Vec::new();
    };
    let mut shims = Vec::new();
    for mode in [ClosureKind::FnMut, ClosureKind::FnOnce] {
        if mode <= info.kind {
            continue;
        }
        let mut locals = Arena::new();
        locals.alloc(LocalDecl {
            ty: ret,
            kind: LocalKind::Return,
        });
        let this = locals.alloc(LocalDecl {
            ty: closure_self(mode, info.ty),
            kind: LocalKind::Param,
        });
        let tuple = locals.alloc(LocalDecl {
            ty: params,
            kind: LocalKind::Param,
        });
        let borrow = locals.alloc(LocalDecl {
            ty: closure_self(info.kind, info.ty),
            kind: LocalKind::Temp,
        });
        let m = match info.kind {
            ClosureKind::Fn => Mutability::Not,
            _ => Mutability::Mut,
        };
        let place: Place = match mode {
            ClosureKind::FnOnce => this.into(),
            _ => Place::from(this).deref(),
        };
        let mut blocks = Arena::new();
        let after = BasicBlock::from_raw(1);
        let terminator = |kind| Terminator {
            unwind: crate::UnwindAction::Unreachable,
            kind,
            range,
        };
        blocks.alloc(BasicBlockData {
            statements: vec![Statement {
                kind: StatementKind::Assign(
                    borrow.into(),
                    Rvalue::Ref {
                        raw: false,
                        mutability: m,
                        place,
                        two_phase: false,
                    },
                ),
                range,
            }],
            terminator: terminator(TerminatorKind::Call {
                func: target,
                generic_args: Ty::list(&[info.ty, params]),
                args: vec![Operand::Move(borrow.into()), Operand::Move(tuple.into())],
                dest: Body::RETURN.into(),
                target: Some(after),
            }),
        });
        // `self` is dropped once called.
        if mode == ClosureKind::FnOnce {
            blocks.alloc(BasicBlockData {
                statements: Vec::new(),
                terminator: terminator(TerminatorKind::Drop {
                    place: this.into(),
                    target: BasicBlock::from_raw(2),
                }),
            });
        }
        blocks.alloc(BasicBlockData {
            statements: Vec::new(),
            terminator: terminator(TerminatorKind::Return),
        });
        if strategy == crate::PanicStrategy::Unwind {
            use crate::UnwindAction;
            if mode == ClosureKind::FnOnce {
                let resume = blocks.alloc(BasicBlockData {
                    statements: Vec::new(),
                    terminator: terminator(TerminatorKind::UnwindResume),
                });
                let cleanup = blocks.alloc(BasicBlockData {
                    statements: Vec::new(),
                    terminator: Terminator {
                        kind: TerminatorKind::Drop {
                            place: this.into(),
                            target: resume,
                        },
                        unwind: UnwindAction::Terminate,
                        range,
                    },
                });
                blocks[Body::entry()].terminator.unwind = UnwindAction::Cleanup(cleanup);
                blocks[after].terminator.unwind = UnwindAction::Cleanup(resume);
            } else {
                // Borrowed receivers stay owned by the caller. Their adapter
                // has nothing to destroy once its argument tuple has moved.
                blocks[Body::entry()].terminator.unwind = UnwindAction::Continue;
            }
        }
        shims.push((
            mode,
            Body {
                locals,
                call_regions: ArenaMap::new(),
                item_callees: Default::default(),
                item_reifications: Default::default(),
                operand_type_args: ArenaMap::new(),
                region_annotations: Vec::new(),
                region_relations: Vec::new(),
                blocks,
                param_count: 2,
                c_strings: Vec::new(),
                in_core: false,
                inherits_overflow_checks: false,
                live_drops: Vec::new(),
                init_errors: Vec::new(),
                upvars: None,
                capture_uses: Vec::new(),
                owner: None,
                constant_owner: None,
                promoted: Vec::new(),
                inline_constants: Vec::new(),
                bugs: Vec::new(),
                fn_spans: Default::default(),
            },
        ));
    }
    shims
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_body(
    hir: &Hir,
    typed: &TypedFile,
    body: &flux_hir::Body,
    source_map: &flux_hir::BodySourceMap,
    types: &InferenceResult,
    sig: &flux_ty::FnSig,
    item: Item,
    imported: Option<&ImportedMir>,
    inline_root: Option<ExprId>,
) -> Body {
    let module = match item {
        Item::Function(f, _) | Item::Closure(ClosureOwner::Function(f), _, _) => {
            hir.items.functions[f].loc.module
        }
        Item::Const(c) | Item::Closure(ClosureOwner::Const(c), _, _) => {
            hir.items.consts[c].loc.module
        }
    };
    // The bounds in scope, for what is `Copy`.
    let env = match item {
        Item::Function(f, _) | Item::Closure(ClosureOwner::Function(f), _, _) => {
            flux_solve::traits::elaborate(
                &typed.sigs,
                &flux_solve::traits::predicates_of(&hir.items, &typed.sigs, f),
            )
        }
        Item::Const(c) | Item::Closure(ClosureOwner::Const(c), _, _) => {
            flux_solve::traits::elaborate(
                &typed.sigs,
                &flux_solve::traits::owner_predicates(
                    &hir.items,
                    &typed.sigs,
                    hir.items.consts[c].owner,
                ),
            )
        }
    };
    let projections = match item {
        Item::Function(f, _) | Item::Closure(ClosureOwner::Function(f), _, _) => {
            flux_solve::traits::projections_of(&hir.items, &typed.sigs, f)
        }
        Item::Const(c) | Item::Closure(ClosureOwner::Const(c), _, _) => {
            flux_solve::traits::owner_projections(
                &hir.items,
                &typed.sigs,
                hir.items.consts[c].owner,
            )
        }
    };
    let mut b = Builder {
        hir,
        typed,
        imported,
        panic_strategy: match item {
            Item::Function(_, strategy) | Item::Closure(_, _, strategy) => strategy,
            Item::Const(_) => crate::PanicStrategy::Abort,
        },
        cleanup_suffixes: Default::default(),
        value_depth: 0,
        leaving: None,
        unwind_resume: None,
        unwind_can_escape: match item {
            Item::Function(f, _) if !hir.items.functions[f].is_async => {
                hir.items.functions[f].abi.can_unwind()
            }
            // A closure or coroutine body has Rust's unwind contract even
            // when the function that constructs it uses a foreign ABI.
            _ => true,
        },
        items: &hir.items,
        body,
        source_map,
        types,
        const_closure: match item {
            Item::Closure(ClosureOwner::Const(konst), _, _) => Some(konst),
            _ => None,
        },
        const_initializer: inline_root.is_some() || matches!(item, Item::Const(_)),
        const_context: inline_root.is_some()
            || matches!(item, Item::Const(_))
            || matches!(item, Item::Function(f, _) if hir.items.functions[f].is_const),
        dropless_spreads: Default::default(),
        locals: Arena::new(),
        call_regions: ArenaMap::new(),
        item_callees: Default::default(),
        item_reifications: Default::default(),
        operand_type_args: ArenaMap::new(),
        region_annotations: Vec::new(),
        region_relations: Vec::new(),
        blocks: Vec::new(),
        current: None,
        binding_locals: ArenaMap::new(),
        annotation_locals: ArenaMap::new(),
        binding_ranges: ArenaMap::new(),
        guard_places: ArenaMap::new(),
        guard_bindings: Vec::new(),
        tested: None,
        guard_writes: Vec::new(),
        errors: Vec::new(),
        loops: ArenaMap::new(),
        scopes: vec![Scope {
            kind: ScopeKind::Function,
            locals: Vec::new(),
            operands: Vec::new(),
            bindings: Vec::new(),
        }],
        c_strings: Vec::new(),
        temporary_scope_override: None,
        env,
        projections,
        extended_refs: Vec::new(),
        extend_at: None,
        extending: false,
        needs_drop: Default::default(),
        upvars: Vec::new(),
        capture_uses: Vec::new(),
        promoted: Vec::new(),
        inline_constants: Vec::new(),
        item,
        inline_root,
        storage_temps: Default::default(),
        call_arguments: body
            .exprs
            .iter()
            .filter_map(|(_, expr)| match expr {
                Expr::Call { args, .. } | Expr::MethodCall { args, .. } => Some(*args),
                _ => None,
            })
            .flat_map(|args| body.lists[args].iter().copied())
            .collect(),
        bugs: Vec::new(),
        fn_spans: Default::default(),
    };
    b.locals.alloc(LocalDecl {
        ty: sig.ret,
        kind: LocalKind::Return,
    });
    let params: Vec<Local> = sig
        .params
        .iter()
        .map(|&ty| {
            b.locals.alloc(LocalDecl {
                ty,
                kind: LocalKind::Param,
            })
        })
        .collect();
    let entry = b.new_block();
    b.current = Some(entry);
    let (root, param_pats) = if let Some(root) = inline_root {
        (root, &[][..])
    } else {
        match item {
            Item::Closure(_, expr, _) => {
                let Expr::Closure {
                    params: pats,
                    body: closure_body,
                    ..
                } = &body.exprs[expr]
                else {
                    unreachable!("closures are closure expressions")
                };
                // What it captures, through `self`.
                let info = &types.closures[expr];
                if let Some((regions, range)) = &info.return_regions {
                    b.region_annotations
                        .push((Body::RETURN, regions.clone(), *range));
                }
                let this = Place::from(params[0]);
                let env = match info.kind {
                    flux_ty::ClosureKind::FnOnce => this,
                    _ => this.deref(),
                };
                for (i, capture) in info.captures.iter().enumerate() {
                    let field = env.field(i as u32);
                    let place = match capture.mode {
                        flux_ty::CaptureMode::ByValue => field,
                        flux_ty::CaptureMode::ByRef(_) | flux_ty::CaptureMode::Unique => {
                            field.deref()
                        }
                    };
                    b.upvars.push((capture.clone(), place));
                }
                let at = b.range(expr);
                b.scopes[0].locals.push((params[0], at));
                b.scopes[0].locals.push((params[1], at));
                // The parameters, from the tuple of the arguments.
                for (i, &pat) in body.lists[*pats].iter().enumerate() {
                    let range = b.pat_range(pat);
                    let mut place = Place::from(params[1]).field(i as u32);
                    // What a pattern leaves of a parameter drops with that
                    // parameter's bindings, not with the whole tuple.
                    let ty = b.place_ty(&place);
                    if b.needs_drop(ty) && !matches!(body.pats[pat], Pat::Bind { sub: None, .. }) {
                        let param = b.temp(ty);
                        let value = b.read(place);
                        b.assign(&param.into(), Rvalue::Use(value), range);
                        b.scopes[0].locals.push((param, range));
                        place = param.into();
                    }
                    b.declare_bindings(pat);
                    b.annotate_let_bindings(pat);
                    b.annotate_let_source(pat, place.clone());
                    b.match_irrefutable(pat, place.into(), range);
                }
                (*closure_body, &[][..])
            }
            _ => (body.root, &body.lists[body.params]),
        }
    };
    for (&pat, &local) in param_pats.iter().zip(&params) {
        let range = b.pat_range(pat);
        b.scopes[0].locals.push((local, range));
        match body.pats[pat] {
            Pat::Bind { binding, sub: None } if types.pat_refs.get(pat).is_none() => {
                let data = &body.bindings[binding];
                b.locals[local].kind = LocalKind::User {
                    name: data.name,
                    mutable: data.mutable,
                };
                b.binding_locals.insert(binding, local);
            }
            _ => {
                b.declare_bindings(pat);
                b.match_irrefutable(pat, Place::from(local).into(), range);
            }
        }
    }
    let upvars = if inline_root.is_some() {
        None
    } else {
        match item {
            Item::Closure(_, expr, _) => {
                let info = &types.closures[expr];
                Some(crate::Upvars {
                    kind: info.kind,
                    names: info
                        .captures
                        .iter()
                        .map(|c| {
                            capture_name(body, &types.binding_types, c, &typed.sigs, &hir.items)
                        })
                        .collect(),
                    by_ref: info
                        .captures
                        .iter()
                        .map(|c| {
                            matches!(
                                c.mode,
                                flux_ty::CaptureMode::ByRef(_) | flux_ty::CaptureMode::Unique
                            )
                        })
                        .collect(),
                    mutable: info
                        .captures
                        .iter()
                        .map(|c| {
                            body.bindings[c.binding].mutable
                                && !c.projection.contains(&flux_ty::CaptureProj::Deref)
                        })
                        .collect(),
                    annotated_refs: !info.hinted
                        && match &body.exprs[expr] {
                            Expr::Closure { param_types, .. } => body.lists[*param_types]
                                .iter()
                                .flatten()
                                .any(|&t| has_ref(&body.types[t])),
                            _ => false,
                        },
                    fixed_args: {
                        let mut fixed = Vec::new();
                        let mut next = 0;
                        if !info.hinted
                            && let Expr::Closure { params, .. } = &body.exprs[expr]
                            && let TyKind::Tuple(inputs) = sig.params[1].kind()
                        {
                            for (&pat, &ty) in body.lists[*params].iter().zip(inputs) {
                                let slots = flux_ty::regions::slots(&hir.items, ty) as u32;
                                if let Some(context) = types.closure_context_regions.get(pat) {
                                    fixed.extend(context.iter().map(|&index| next + index));
                                } else {
                                    fixed.extend(next..next + slots);
                                }
                                next += slots;
                            }
                        }
                        fixed
                    },
                })
            }
            _ => None,
        }
    };
    let range = b.range(root);
    // A constant's value keeps what it borrows, which is never dropped.
    if b.const_initializer {
        let mut extended = Vec::new();
        b.extending_refs(root, &mut extended);
        b.extended_refs = extended;
        b.extend_at = Some((usize::MAX, 0));
    }
    b.scoped(ScopeKind::Temps, range, |b| {
        if inline_root.is_some() {
            // The surrounding expression applies the root's adjustments.
            b.lower_value(root, &Body::RETURN.into());
        } else {
            b.lower_into(root, &Body::RETURN.into());
        }
    });
    b.leave_scopes(0, false, range);
    b.terminate(TerminatorKind::Return, range);

    let blocks = b
        .blocks
        .into_iter()
        .map(|(statements, terminator)| BasicBlockData {
            statements,
            terminator: terminator.unwrap_or(Terminator {
                unwind: crate::UnwindAction::Unreachable,
                kind: TerminatorKind::Unreachable,
                range: TextRange::default(),
            }),
        });
    let mut arena = Arena::new();
    for block in blocks {
        arena.alloc(block);
    }
    // A type that is an error was reported where it was made, and
    // programs with errors are not compiled: one that reaches MIR
    // without a diagnostic would compile to nonsense.
    if b.locals.values().any(|l| l.ty.has_error()) {
        let at = (types.expr_types.iter())
            .filter(|(_, ty)| ty.has_error())
            .filter_map(|(e, _)| source_map.exprs.get(e).copied())
            .min_by_key(|r| (r.start(), std::cmp::Reverse(r.end())));
        b.bugs.push((
            at.unwrap_or(range),
            "a type that is an error, without a diagnostic",
        ));
    }
    let constant_owner = b.const_closure.filter(|_| {
        b.operand_type_args.iter().any(|(_, args)| {
            args.iter().any(|(_, row)| {
                row.iter()
                    .any(|region| matches!(region, flux_ty::regions::Region::Param(_)))
            })
        })
    });
    let mut built = Body {
        locals: b.locals,
        call_regions: b.call_regions,
        item_callees: b.item_callees,
        item_reifications: b.item_reifications,
        operand_type_args: b.operand_type_args,
        region_annotations: b.region_annotations,
        region_relations: b.region_relations,
        blocks: arena,
        param_count: params.len(),
        c_strings: b.c_strings,
        in_core: hir.items.is_core(module),
        inherits_overflow_checks: false,
        live_drops: Vec::new(),
        init_errors: Vec::new(),
        upvars,
        capture_uses: b.capture_uses,
        owner: if inline_root.is_some() {
            None
        } else {
            match item {
                Item::Function(f, _) | Item::Closure(ClosureOwner::Function(f), _, _) => Some(f),
                Item::Const(_) | Item::Closure(ClosureOwner::Const(_), _, _) => None,
            }
        },
        constant_owner,
        promoted: b.promoted,
        inline_constants: b.inline_constants,
        bugs: b.bugs,
        fn_spans: b.fn_spans,
    };
    built.init_errors = crate::init::check(&built, &hir.items, &typed.sigs);
    built.init_errors.extend(b.errors);
    for (range, before, place, after) in &b.guard_writes {
        let name = crate::place_name(&built, &hir.items, &typed.sigs, place);
        built.init_errors.push(flux_hir::Diagnostic::new(
            *range,
            format!("cannot {before} `{name}` {after}"),
        ));
    }
    let owner = match item {
        Item::Function(f, _) => ClosureOwner::Function(f),
        Item::Const(c) => ClosureOwner::Const(c),
        Item::Closure(owner, _, _) => owner,
    };
    let unsized_parameters = closure_unsized_parameters(hir, owner);
    built.init_errors.extend(crate::transmute::check(
        &hir.items,
        &typed.sigs,
        &built,
        &unsized_parameters,
        &crate::Discriminants::new(),
    ));
    let precise = match item {
        Item::Function(f, _) => hir.items.functions[f].precise_live_drops,
        Item::Const(_) | Item::Closure(..) => false,
    };
    crate::drops::elaborate(
        &mut built,
        &hir.items,
        &typed.sigs,
        &b.env,
        &b.projections,
        precise,
        &b.dropless_spreads,
    );
    crate::switches::join(&mut built);
    crate::drops::share_exits(&mut built);
    if b.panic_strategy == crate::PanicStrategy::Unwind {
        crate::switches::compact_cfg(&mut built);
    }
    built
}
