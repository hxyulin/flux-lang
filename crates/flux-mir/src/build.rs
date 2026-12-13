//! Builds MIR from a type-checked HIR body.

use flux_arena::{Arena, ArenaMap};
use flux_hir::{
    ArithOp, BinaryOp, Binding, BindingId, CmpOp, ConstId, Expr, ExprId, FunctionId, Hir, ItemTree,
    Literal, LogicOp, MatchArm, Pat, PatId, RecordTarget, Res, Stmt, StructId, StructKind, UnaryOp,
};
use flux_intern::Symbol;
use flux_syntax::TextRange;
use flux_ty::{
    ClosureOwner, GenericArgs, InferenceResult, IntTy, Mutability, Ty, TyKind, TypedFile,
};

use crate::imported::ImportedMir;
use crate::{
    AggregateKind, AssertMessage, BasicBlock, BasicBlockData, BinOp, Body, CaptureUse, Constant,
    FileMir, FunctionBodies, Local, LocalDecl, LocalKind, Operand, Place, PlaceTy, ProjectionElem,
    Rvalue, Statement, StatementKind, Terminator, TerminatorKind, UnOp,
};

const MIN_BODY_CHECKS_PER_WORKER: usize = 64;

fn record_variant(target: RecordTarget, ty: Ty) -> Option<(StructId, u32)> {
    match target {
        RecordTarget::Nominal(strukt, variant) => Some((strukt, variant)),
        RecordTarget::Associated(_) => match ty.kind() {
            TyKind::Adt(adt, _) => Some((adt.strukt, 0)),
            _ => None,
        },
    }
}

/// Proves that a constant spread's value carries no destructor work from
/// its constructors. An opaque initializer, including a const call, keeps
/// the ordinary drop check.
fn const_value_is_dropless(
    hir: &Hir,
    typed: &TypedFile,
    body: &flux_hir::Body,
    types: &InferenceResult,
    expr: ExprId,
    active: &mut rustc_hash::FxHashSet<ConstId>,
) -> bool {
    let Some(&ty) = types.expr_types.get(expr) else {
        return false;
    };
    if ty == Ty::ERROR {
        return false;
    }
    if !flux_solve::traits::needs_drop(&hir.items, &typed.sigs, &[], ty) {
        return true;
    }
    let TyKind::Adt(adt, _) = ty.kind() else {
        return false;
    };
    if flux_solve::traits::drop_impl(&hir.items, &typed.sigs, adt.strukt).is_some() {
        return false;
    }
    let mut input_is_dropless =
        |input| const_value_is_dropless(hir, typed, body, types, input, active);
    match body.exprs[expr] {
        Expr::Path(Res::Struct(_) | Res::Variant(..)) => true,
        Expr::Record {
            fields,
            spread: None,
            ..
        } => body.lists[fields]
            .iter()
            .all(|&(_, value)| input_is_dropless(value)),
        Expr::Call { callee, args }
            if matches!(
                body.exprs[callee],
                Expr::Path(Res::Struct(_) | Res::Variant(..))
            ) =>
        {
            body.lists[args].iter().copied().all(input_is_dropless)
        }
        Expr::Block {
            stmts,
            tail: Some(tail),
            ..
        } if body.lists[stmts].is_empty() => input_is_dropless(tail),
        Expr::Path(res @ (Res::Const(_) | Res::Assoc { .. })) => {
            let konst = match (types.consts.get(expr), res) {
                (Some(instance), _) => instance.konst,
                (None, Res::Const(konst)) => konst,
                _ => return false,
            };
            let (Some((body, _)), Some(types)) = (hir.const_body(konst), typed.consts.get(konst))
            else {
                return false;
            };
            if !active.insert(konst) {
                return false;
            }
            let proven = const_value_is_dropless(hir, typed, body, types, body.root, active);
            active.remove(&konst);
            proven
        }
        _ => false,
    }
}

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
    )
}

/// Builds source MIR with already checked dependencies of the selected strategy.
pub fn build_file_from_with_panic_strategy(
    hir: &Hir,
    typed: &TypedFile,
    imported: &crate::imported::ImportedMir,
    required_functions: &[FunctionId],
    strategy: crate::PanicStrategy,
) -> FileMir {
    let mut mir = build_file_inner(
        hir,
        typed,
        Some(imported),
        required_functions,
        strategy,
        1,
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
    let mut add_closures = |built: Vec<BuiltClosure>, queue: &mut Vec<FunctionId>| {
        for closure in built {
            let mut callees = closure.body.callees();
            callees.extend(closure.body.object_methods(&hir.items));
            for callee in callees {
                queue.extend(flux_ty::call_targets(&hir.items, callee));
            }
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
        add_closures(built.closures, &mut queue);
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
    // The callees whose targets are queued already.
    let mut expanded = rustc_hash::FxHashSet::default();
    let mut lent = rustc_hash::FxHashSet::default();
    let mut reused = rustc_hash::FxHashSet::default();
    while let Some(id) = queue.pop() {
        // Their callees were collected by required_functions before source checking.
        if imported.is_some_and(|i| i.mir().has_function_body(id)) {
            continue;
        }
        // A staged suite's function is borrowed, and its body may never be read.
        if let Some(callees) = imported.and_then(|i| i.staged_callees(id)) {
            if lent.insert(id) {
                for callee in callees {
                    if expanded.insert(callee) {
                        queue.extend(flux_ty::call_targets(&hir.items, callee));
                    }
                }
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
        let (body, built_closures) = if provider.is_none()
            && let Some(checked) = checked_body.and_then(|reuse| reuse(id))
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
                None => Built::function(hir, typed, id, strategy, imported),
            };
            (built.body, built.closures)
        };
        let mut callees = body.callees();
        callees.extend(body.object_methods(&hir.items));
        for callee in callees {
            if expanded.insert(callee) {
                queue.extend(flux_ty::call_targets(&hir.items, callee));
            }
        }
        // Its closures, innermost first, and what they call.
        add_closures(built_closures, &mut queue);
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
    diagnostics.extend(crate::borrowck::check_impl_methods_from(
        &hir.items,
        &typed.sigs,
        source.impls,
    ));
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
    if workers > 1 && pending().take(parallel_threshold).count() == parallel_threshold {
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
        // Enum sizes can depend on the discriminants just evaluated.
        let checked = bodies
            .iter()
            .map(|(f, body)| (ClosureOwner::Function(f), body))
            .chain(closures.iter().map(|((c, _), body)| (c.owner, body)))
            .chain(
                consts
                    .iter()
                    .map(|(c, body)| (ClosureOwner::Const(c), body)),
            );
        for (owner, body) in checked {
            if shared(owner).is_some() {
                continue;
            }
            let parameters = closure_unsized_parameters(hir, owner);
            diagnostics.extend(
                crate::transmute::check(&hir.items, &typed.sigs, body, &parameters, &discriminants)
                    .into_iter()
                    .map(|d| flux_hir::Diagnostic {
                        file: closure_loc(hir, owner).file,
                        ..d
                    }),
            );
        }
        // rustc lints associated constants even where they are unused.
        let linted = bodies
            .iter()
            .map(|(id, body)| (hir.items.functions[id].loc, body))
            .chain(
                closures
                    .iter()
                    .map(|((c, _), body)| (closure_loc(hir, c.owner), body)),
            )
            .chain(consts.iter().filter_map(|(id, body)| {
                let data = &hir.items.consts[id];
                data.owner.map(|_| (data.loc, body))
            }));
        for (loc, body) in linted {
            crate::lint::check(body, &typed.sigs, &const_values, |name, mut diagnostic| {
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
            });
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

/// Checks functions in parallel and returns their diagnostics in arena order.
fn check_functions_in_parallel<'a>(
    hir: &Hir,
    typed: &TypedFile,
    bodies: impl Iterator<Item = (FunctionId, &'a Body)>,
    workers: usize,
    check: impl Fn(FunctionId, &Body) -> Vec<flux_hir::Diagnostic> + Sync,
) -> Vec<flux_hir::Diagnostic> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut queue: Vec<_> = bodies.collect();
    let workers = workers.min(queue.len() / MIN_BODY_CHECKS_PER_WORKER);
    // Start large bodies early so one worker does not inherit them all near
    // the end. Merge diagnostics independently of the work queue order.
    queue.sort_unstable_by_key(|(_, body)| std::cmp::Reverse(body.locals.len()));
    let next = AtomicUsize::new(0);
    let drain = || {
        let mut failed = Vec::new();
        while let Some(&(id, body)) = queue.get(next.fetch_add(1, Ordering::Relaxed)) {
            let diagnostics = check(id, body);
            if !diagnostics.is_empty() {
                failed.push((id, diagnostics));
            }
        }
        failed
    };
    let mut failed = std::thread::scope(|scope| {
        let mut helpers = Vec::new();
        for _ in 1..workers {
            let helper = std::thread::Builder::new()
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, || {
                    let _queries = flux_solve::remember_solver_queries(&hir.items, &typed.sigs);
                    let _fields = flux_solve::remember_field_types(&typed.sigs);
                    let _headers = flux_solve::remember_impl_headers(&hir.items, &typed.sigs);
                    flux_ty::regions::with_projection_outlives_cache(&hir.items, &typed.sigs, drain)
                });
            if let Ok(helper) = helper {
                helpers.push(helper);
            } else {
                // The calling worker can finish all remaining jobs.
                break;
            }
        }
        let mut failed = drain();
        for helper in helpers {
            failed.extend(helper.join().expect("MIR body checker panicked"));
        }
        failed
    });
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
    let norm = |ty| {
        flux_solve::traits::normalize_with_memberships(
            &hir.items,
            &typed.sigs,
            &env,
            &memberships,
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
enum Item {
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
fn build_body(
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
        built.discard_unreachable();
    }
    built
}

/// The code of a guard: the statements of `entry` from `from` on, and the
/// blocks `blocks`, which lead to `pass` if the guard holds.
struct GuardCode {
    entry: BasicBlock,
    from: usize,
    blocks: std::ops::Range<usize>,
    pass: BasicBlock,
    /// The places bound by value, which the guard sees by reference, and
    /// the binding's name if the guard uses the place for it.
    values: Vec<(Place, Option<Symbol>)>,
    /// The locals bound before the guard, immutable until it passes.
    fixed: Vec<Local>,
}

/// How a guard changes a place.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GuardWrite {
    Assign,
    Borrow,
}

/// A place a pattern is matched against. In a closure it may be one the
/// closure captures only parts of: `|| match r { S { v } => .. }`
/// captures `(*r).v`, not `r`. Such a place is resolved to what the
/// closure captures as the pattern goes into it, where it is read.
#[derive(Clone)]
enum PatPlace {
    Place(Place),
    Upvar(BindingId, Vec<flux_ty::CaptureProj>),
}

impl PatPlace {
    fn deref(&self) -> PatPlace {
        match self {
            PatPlace::Place(place) => PatPlace::Place(place.deref()),
            PatPlace::Upvar(binding, proj) => {
                let mut proj = proj.clone();
                proj.push(flux_ty::CaptureProj::Deref);
                PatPlace::Upvar(*binding, proj)
            }
        }
    }

    fn field(&self, index: u32) -> PatPlace {
        match self {
            PatPlace::Place(place) => PatPlace::Place(place.field(index)),
            PatPlace::Upvar(binding, proj) => {
                let mut proj = proj.clone();
                proj.push(flux_ty::CaptureProj::Field(index));
                PatPlace::Upvar(*binding, proj)
            }
        }
    }
}

impl From<Place> for PatPlace {
    fn from(place: Place) -> Self {
        PatPlace::Place(place)
    }
}

/// Where control goes once a pattern matched: the block, the place each
/// binding binds, and where to go to try the next way of matching (the
/// next alternative of an or-pattern) if a guard fails.
struct Exit {
    block: BasicBlock,
    binds: Vec<(BindingId, Place, Option<Mutability>)>,
    resume: BasicBlock,
}

/// The patterns of a tuple or tuple struct pattern with the indices of
/// the fields they match, of `count`, around `..` at `rest`.
fn positions(
    pats: &[PatId],
    rest: Option<u32>,
    count: usize,
) -> impl Iterator<Item = (u32, PatId)> + '_ {
    pats.iter().enumerate().map(move |(i, &p)| {
        let index = match rest {
            Some(rest) if i >= rest as usize => count - (pats.len() - i),
            _ => i,
        };
        (index as u32, p)
    })
}

/// A scope whose locals are dropped, in reverse order, when it ends.
struct Scope {
    kind: ScopeKind,
    /// Each with where it was made: its binding, or its expression.
    locals: Vec<(Local, TextRange)>,
    /// The values of operands, which drop before `locals`: each is moved
    /// into the expression it is an operand of, unless a later operand
    /// leaves first.
    operands: Vec<(Local, TextRange)>,
    /// Bindings declared in this scope's copy of the source.
    bindings: Vec<BindingId>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    /// The parameters, which drop after everything else.
    Function,
    /// A block's bindings, which also die (`StorageDead`), and the
    /// temporaries extended to live as long as them.
    Block,
    /// The temporaries of a statement, of a block's tail (dropped before
    /// its bindings, as in edition 2024), or of a condition.
    Temps,
}

#[derive(Clone)]
struct LoopScope {
    break_block: BasicBlock,
    continue_block: BasicBlock,
    /// Where `break value` stores the value.
    dest: Place,
    /// How many scopes were open outside the loop or block; leaving it ends the
    /// others.
    scope_depth: usize,
}

struct Builder<'a> {
    panic_strategy: crate::PanicStrategy,
    unwind_can_escape: bool,
    /// Shared lexical cleanup suffixes, keyed by the local and continuation.
    cleanup_suffixes: rustc_hash::FxHashMap<(Local, BasicBlock), BasicBlock>,
    /// How many values deep the one being made is in its temporary scope's
    /// expression.
    value_depth: u32,
    /// The local a scope's end drops: those declared after it are gone.
    leaving: Option<Local>,
    unwind_resume: Option<BasicBlock>,
    hir: &'a Hir,
    typed: &'a TypedFile,
    imported: Option<&'a ImportedMir>,
    items: &'a ItemTree,
    body: &'a flux_hir::Body,
    source_map: &'a flux_hir::BodySourceMap,
    types: &'a InferenceResult,
    // Function closures have parent region rows. Constant-owned closures
    // still lack an enclosing function namespace for written lifetime args.
    const_closure: Option<flux_hir::ConstId>,
    /// Initializers may retain immutable constant-call temporaries. Const fn
    /// bodies and closure bodies still follow ordinary temporary lifetimes.
    const_initializer: bool,
    const_context: bool,
    /// Temporary spread bases whose actual constructors have trivial drops.
    dropless_spreads: rustc_hash::FxHashSet<Local>,
    locals: Arena<LocalDecl>,
    call_regions: ArenaMap<BasicBlockData, flux_ty::regions::TypeArgRegions>,
    item_callees: ArenaMap<BasicBlockData, Place>,
    item_reifications: ArenaMap<LocalDecl, Local>,
    operand_type_args: ArenaMap<LocalDecl, flux_ty::regions::TypeArgRegions>,
    region_annotations: Vec<(Local, Box<[flux_ty::regions::Region]>, TextRange)>,
    region_relations: Vec<(Place, Place, flux_ty::regions::Variance, TextRange)>,
    /// Blocks under construction; a block is finished once it has a
    /// terminator.
    blocks: Vec<(Vec<Statement>, Option<Terminator>)>,
    /// The block being appended to; `None` right after a terminator, until
    /// code needs a block again (then it starts an unreachable one).
    current: Option<BasicBlock>,
    binding_locals: ArenaMap<Binding, Local>,
    annotation_locals: ArenaMap<Pat, Local>,
    /// Each binding's pattern, where it is reported.
    binding_ranges: ArenaMap<Binding, TextRange>,
    /// While lowering a guard, the bindings of its arm that bind values
    /// that are not `Copy`: the places they will bind, which the guard
    /// reads instead, as rustc's guards see them by reference.
    guard_places: ArenaMap<Binding, Place>,
    /// While lowering a guard, the bindings of it and of the guards around
    /// it, including those of `Copy` values.
    guard_bindings: Vec<BindingId>,
    /// While lowering a `match` with guards, the places its patterns test.
    tested: Option<Vec<Place>>,
    /// The writes in guards of the places matched, and how rustc reports
    /// each: the words before and after the place.
    guard_writes: Vec<(TextRange, &'static str, Place, &'static str)>,
    /// Errors found while building: what a guard may not do.
    errors: Vec<flux_hir::Diagnostic>,
    loops: ArenaMap<Expr, LoopScope>,
    /// The enclosing scopes, innermost last.
    scopes: Vec<Scope>,
    /// A pre-2024 block tail's immediate temporaries belong to its enclosing
    /// temporary scope. Nested statements still introduce their own scopes.
    temporary_scope_override: Option<(usize, usize)>,
    c_strings: Vec<Box<[u8]>>,
    /// The bounds in scope, elaborated: what is `Copy`, and what needs
    /// dropping.
    env: Vec<flux_ty::Predicate>,
    /// What the bounds in scope say associated types are: the types of
    /// fields like `T::Out`.
    projections: Vec<flux_ty::traits::Projection>,
    /// In a `let` initializer, the borrows whose temporaries live as long
    /// as the `let`'s bindings: `&make()` in `let r = &make();`.
    extended_refs: Vec<ExprId>,
    /// Where those temporaries go: a block scope, and the position of the
    /// `let`'s bindings in it, before which they are dropped.
    extend_at: Option<(usize, usize)>,
    /// Lowering the place of one of those borrows: its temporary is
    /// extended.
    extending: bool,
    /// Whether each type asked about needs dropping, which may take the
    /// trait solver.
    needs_drop: std::cell::RefCell<rustc_hash::FxHashMap<Ty, bool>>,
    /// In a closure's body, what it captures and where each is, through
    /// `self`: the place itself if captured by value, else what the
    /// reference to it points to.
    upvars: Vec<(flux_ty::Capture, Place)>,
    /// [`Body::capture_uses`].
    capture_uses: Vec<CaptureUse>,
    /// The temporaries that may be borrowed, which die where their
    /// scope ends.
    storage_temps: rustc_hash::FxHashSet<Local>,
    /// Explicit argument positions whose implicit mutable reborrows reserve
    /// their loans until the call. Explicit `&mut` expressions stay immediate.
    call_arguments: rustc_hash::FxHashSet<ExprId>,
    /// [`Body::promoted`].
    promoted: Vec<crate::eval::Value>,
    inline_constants: Vec<Body>,
    item: Item,
    inline_root: Option<ExprId>,
    /// [`Body::bugs`].
    bugs: Vec<(TextRange, &'static str)>,
    /// [`Body::fn_spans`].
    fn_spans: rustc_hash::FxHashMap<BasicBlock, u32>,
}

/// Whether `expr` denotes a place: a local, a field or element of one, or
/// what a pointer points to.
/// Whether type `ty`, as written, has a reference.
fn has_ref(ty: &flux_hir::TypeRef) -> bool {
    use flux_hir::TypeRef as T;
    match ty {
        T::Ref { .. } => true,
        T::Tuple(list) => list.iter().any(has_ref),
        T::Ptr { pointee, .. } | T::Array { elem: pointee, .. } | T::Slice(pointee) => {
            has_ref(pointee)
        }
        T::Path(path) => path
            .args
            .iter()
            .flatten()
            .any(|a| !a.lifetimes.is_empty() || a.types.iter().any(has_ref)),
        // A trait object's lifetime bound.
        T::Dyn(_) => true,
        T::FnPtr { .. }
        | T::Never
        | T::Infer
        | T::Const(_)
        | T::ImplTrait(_)
        | T::ImplParam(_)
        | T::Opaque(_)
        | T::Error => false,
    }
}

fn is_place(body: &flux_hir::Body, types: &InferenceResult, expr: ExprId) -> bool {
    match body.exprs[expr] {
        Expr::Path(Res::Local(_) | Res::Static(_)) => true,
        Expr::Field { expr: base, .. } | Expr::Index { base, .. } => {
            types.field_derefs.get(expr).is_some()
                || types.overloads.get(expr).is_some()
                || is_place(body, types, base)
        }
        Expr::Unary {
            op: UnaryOp::Deref, ..
        } => true,
        _ => false,
    }
}

impl Builder<'_> {
    fn range(&self, expr: ExprId) -> TextRange {
        self.source_map.exprs.get(expr).copied().unwrap_or_default()
    }

    fn pat_range(&self, pat: PatId) -> TextRange {
        self.source_map.pats.get(pat).copied().unwrap_or_default()
    }

    /// The type of `expr`'s value where it is used: a function item that
    /// coerces to a pointer is the pointer.
    fn expr_ty(&self, expr: ExprId) -> Ty {
        self.types
            .reified
            .get(expr)
            .copied()
            .unwrap_or_else(|| self.own_ty(expr))
    }

    /// The type of `expr` itself, before coercions.
    fn own_ty(&self, expr: ExprId) -> Ty {
        self.types
            .expr_types
            .get(expr)
            .copied()
            .unwrap_or(Ty::ERROR)
    }

    /// The type of the value `expr` gives its context: an array reference
    /// unsized to a slice reference is one, a `&mut T` reborrowed as a
    /// `&T` is that, and a `&&T` deref-coerced to a `&T` is that.
    fn value_ty(&self, expr: ExprId) -> Ty {
        if let Some(&ty) = self.types.never_coercions.get(expr) {
            return ty;
        }
        if let Some(&ty) = self.types.unsizes.get(expr) {
            return ty;
        }
        let ty = self.expr_ty(expr);
        let Some(&m) = self.types.reborrows.get(expr) else {
            return ty;
        };
        let derefs = self.types.deref_coercions.get(expr).copied().unwrap_or(1);
        let overloads = self.types.coercion_derefs.get(expr).map_or(&[][..], |s| s);
        let mut pointee = ty;
        for step in 0..derefs {
            if let Some(o) = overloads.iter().find(|o| o.step == step) {
                pointee = o.target;
                continue;
            }
            match pointee.kind() {
                TyKind::Ref(_, inner) => pointee = inner,
                TyKind::Adt(..) if let Some(inner) = flux_solve::box_pointee(pointee) => {
                    pointee = inner
                }
                _ => return ty,
            }
        }
        Ty::new(TyKind::Ref(m, pointee))
    }

    fn new_block(&mut self) -> BasicBlock {
        self.blocks.push((Vec::new(), None));
        BasicBlock::from_raw(self.blocks.len() as u32 - 1)
    }

    /// The block to append to, starting a fresh (unreachable) one after a
    /// terminator.
    fn block(&mut self) -> BasicBlock {
        match self.current {
            Some(block) => block,
            None => {
                let block = self.new_block();
                self.current = Some(block);
                block
            }
        }
    }

    fn temp(&mut self, ty: Ty) -> Local {
        self.locals.alloc(LocalDecl {
            ty,
            kind: LocalKind::Temp,
        })
    }

    fn temporary_scope(&self) -> usize {
        match self.temporary_scope_override {
            Some((depth, target)) if self.scopes.len() == depth => target,
            _ => self.scopes.len() - 1,
        }
    }

    /// A temporary holding `expr`'s value, evaluated now, for an expression
    /// to use as an operand. If its type needs it, it is dropped where the
    /// innermost scope ends, before the places borrowed there.
    fn temp_for(&mut self, expr: ExprId) -> Local {
        let ty = self.value_ty(expr);
        let temp = self.temp(ty);
        self.lower_into(expr, &temp.into());
        if self.needs_drop(ty) {
            self.drop_operand(temp, self.range(expr));
        }
        temp
    }

    /// Drops `operand` when its expression's scope ends, if that comes
    /// before it is moved. The scope of a temporary scope's own expression
    /// is the one its temporaries are in too.
    fn drop_operand(&mut self, operand: Local, range: TextRange) {
        let scope = self.temporary_scope();
        let scope = &mut self.scopes[scope];
        if self.value_depth == 1 {
            scope.locals.push((operand, range));
        } else {
            scope.operands.push((operand, range));
        }
    }

    fn needs_drop(&self, ty: Ty) -> bool {
        if let Some(&known) = self.needs_drop.borrow().get(&ty) {
            return known;
        }
        let needs = flux_solve::traits::needs_drop(self.items, &self.typed.sigs, &self.env, ty);
        self.needs_drop.borrow_mut().insert(ty, needs);
        needs
    }

    /// Runs `f` in a new scope of `kind`, then ends it.
    fn scoped<R>(
        &mut self,
        kind: ScopeKind,
        range: TextRange,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.scopes.push(Scope {
            kind,
            locals: Vec::new(),
            operands: Vec::new(),
            bindings: Vec::new(),
        });
        let outer = self.value_depth;
        if kind == ScopeKind::Temps {
            self.value_depth = 0;
        }
        let result = f(self);
        self.value_depth = outer;
        let depth = self.scopes.len() - 1;
        self.leave_scopes(depth, true, range);
        self.pop_scopes(depth);
        result
    }

    fn pop_scopes(&mut self, depth: usize) {
        for scope in self.scopes.drain(depth..) {
            for binding in scope.bindings {
                self.binding_locals.remove(binding);
            }
        }
    }

    /// Drops `place` here.
    fn drop_place(&mut self, place: Place, range: TextRange) {
        if self.current.is_none() {
            return;
        }
        let target = self.new_block();
        self.terminate(TerminatorKind::Drop { place, target }, range);
        self.current = Some(target);
    }

    /// Drops the value in `place`, at `drop_range`, and stores `value` there,
    /// also if the drop unwinds: `place`'s owner drops what it holds.
    fn drop_and_replace(
        &mut self,
        place: &Place,
        value: Operand,
        drop_range: TextRange,
        range: TextRange,
    ) {
        let block = self.block();
        self.drop_place(place.clone(), drop_range);
        if let Some(Terminator {
            unwind: crate::UnwindAction::Cleanup(cleanup),
            ..
        }) = self.blocks[block.index()].1
        {
            let replace = self.new_block();
            self.blocks[replace.index()] = (
                vec![Statement {
                    kind: StatementKind::Assign(place.clone(), Rvalue::Use(value.clone())),
                    range,
                }],
                Some(Terminator {
                    kind: TerminatorKind::Goto(cleanup),
                    unwind: crate::UnwindAction::Unreachable,
                    range,
                }),
            );
            let drop = self.blocks[block.index()]
                .1
                .as_mut()
                .expect("just terminated");
            drop.unwind = crate::UnwindAction::Cleanup(replace);
        }
        self.assign(place, Rvalue::Use(value), range);
    }

    fn assign(&mut self, dest: &Place, rvalue: Rvalue, range: TextRange) {
        let block = self.block();
        self.blocks[block.index()].0.push(Statement {
            kind: StatementKind::Assign(dest.clone(), rvalue),
            range,
        });
    }

    /// Stores `()` in `dest`, unless the code is unreachable or `dest` is
    /// of type `!`: the end of a block that diverged.
    fn assign_unit(&mut self, dest: &Place, range: TextRange) {
        if self.current.is_none() || self.place_ty(dest) == Ty::NEVER {
            return;
        }
        self.assign(dest, Rvalue::Use(Operand::Const(Constant::Unit)), range);
    }

    /// Reads `place`: copies a `Copy` value, moves any other.
    fn read(&self, place: Place) -> Operand {
        let ty = self.place_ty(&place);
        if flux_solve::traits::is_copy(self.items, &self.typed.sigs, &self.env, ty) {
            Operand::Copy(place)
        } else {
            Operand::Move(place)
        }
    }

    fn place_ty(&self, place: &Place) -> Ty {
        PlaceTy::from(self.locals[place.local].ty).project_path(
            &place.projection,
            &self.typed.sigs,
            |ty| self.normalize(ty),
        )
    }

    /// Leaves the scopes from `depth` in, if the code is reachable:
    /// drops their locals, innermost first, and with `kill`, ends their
    /// bindings' storage, at `range`.
    fn leave_scopes(&mut self, depth: usize, kill: bool, range: TextRange) {
        let locals: Vec<(Local, TextRange, bool)> = self.scopes[depth..]
            .iter()
            .rev()
            .flat_map(|scope| {
                let block = scope.kind == ScopeKind::Block;
                (scope.locals.iter().chain(&scope.operands).rev()).map(move |&(l, r)| (l, r, block))
            })
            .collect();
        for (local, at, block) in locals {
            if self.current.is_none() {
                return;
            }
            self.end_local(local, at, kill, block, range);
        }
    }

    fn end_local(
        &mut self,
        local: Local,
        at: TextRange,
        kill: bool,
        block: bool,
        range: TextRange,
    ) {
        if self.needs_drop(self.locals[local].ty) {
            let outer = self.leaving.replace(local);
            self.drop_place(local.into(), at);
            self.leaving = outer;
        }
        if !kill {
            return;
        }
        let user = matches!(self.locals[local].kind, LocalKind::User { .. });
        let dead_at = if block && user {
            range
        } else if self.storage_temps.contains(&local) {
            // Report a temporary dropped while borrowed where it was made.
            at
        } else {
            return;
        };
        let block = self.block();
        self.blocks[block.index()].0.push(Statement {
            kind: StatementKind::StorageDead(local),
            range: dead_at,
        });
    }

    fn terminate(&mut self, kind: TerminatorKind, range: TextRange) {
        let block = self.block();
        let can_unwind = self.panic_strategy == crate::PanicStrategy::Unwind
            && match &kind {
                TerminatorKind::Call { func, .. } => self.items.functions[*func].abi.can_unwind(),
                TerminatorKind::CallIndirect { callee, .. } => {
                    let ty = match callee {
                        Operand::Copy(place) | Operand::Move(place) => self.place_ty(place),
                        Operand::Const(constant) => constant.ty(),
                    };
                    ty.fn_sig()
                        .expect("indirect callee is a function pointer")
                        .abi
                        .can_unwind()
                }
                TerminatorKind::Drop { .. } | TerminatorKind::Assert { .. } => true,
                _ => false,
            };
        let unwind = if can_unwind {
            crate::UnwindAction::Cleanup(self.cleanup_ladder(range))
        } else {
            crate::UnwindAction::Unreachable
        };
        self.blocks[block.index()].1 = Some(Terminator {
            unwind,
            kind,
            range,
        });
        self.current = None;
    }

    /// A panic owns every still-live local in reverse scope order. Drop
    /// elaboration removes moved values and guards conditional initialization.
    fn cleanup_ladder(&mut self, range: TextRange) -> BasicBlock {
        let mut next = if let Some(resume) = self.unwind_resume {
            resume
        } else {
            let resume = self.new_block();
            self.blocks[resume.index()].1 = Some(Terminator {
                kind: if self.unwind_can_escape {
                    TerminatorKind::UnwindResume
                } else {
                    TerminatorKind::UnwindTerminate
                },
                unwind: crate::UnwindAction::Unreachable,
                range,
            });
            self.unwind_resume = Some(resume);
            resume
        };
        // The return slot is not a lexical local. Like rustc, unwinding an
        // epilogue cleans up the active scopes without dropping that slot.
        let mut locals: Vec<(Local, TextRange)> = self
            .scopes
            .iter()
            .flat_map(|scope| scope.locals.iter().chain(&scope.operands).copied())
            .filter(|(local, _)| self.needs_drop(self.locals[*local].ty))
            .collect();
        if let Some(leaving) = self.leaving
            && let Some(last) = locals.iter().position(|&(local, _)| local == leaving)
        {
            locals.truncate(last + 1);
        }
        for (local, at) in locals {
            next = if let Some(&block) = self.cleanup_suffixes.get(&(local, next)) {
                block
            } else {
                let block = self.new_block();
                self.blocks[block.index()].1 = Some(Terminator {
                    kind: TerminatorKind::Drop {
                        place: local.into(),
                        target: next,
                    },
                    unwind: crate::UnwindAction::Terminate,
                    range: at,
                });
                self.cleanup_suffixes.insert((local, next), block);
                block
            };
        }
        next
    }

    fn goto(&mut self, target: BasicBlock, range: TextRange) {
        if self.current.is_some() {
            self.terminate(TerminatorKind::Goto(target), range);
        }
    }

    /// Evaluates `expr` to an operand: constants directly, anything else
    /// into a new temporary.
    fn lower_operand(&mut self, expr: ExprId) -> Operand {
        // A constant reference to an array coerced to one to a slice
        // (`f(b"ab")`) is unsized first.
        if self.types.unsizes.get(expr).is_some() || self.types.never_coercions.get(expr).is_some()
        {
            let temp = self.temp_for(expr);
            return self.read(temp.into());
        }
        self.direct_operand(expr)
    }

    /// `expr`'s value as an operand, without its coercions: a constant
    /// itself, anything else read from a temporary.
    fn direct_operand(&mut self, expr: ExprId) -> Operand {
        match &self.body.exprs[expr] {
            Expr::Literal(literal) => Operand::Const(self.constant(literal, expr)),
            Expr::Tuple(fields) if fields.is_empty() => Operand::Const(Constant::Unit),
            // A negated literal is one constant, as in rustc: `-128i8`
            // does not negate 128.
            Expr::Unary {
                op: UnaryOp::Neg,
                operand,
            } if matches!(
                self.body.exprs[*operand],
                Expr::Literal(Literal::Int { .. })
            ) =>
            {
                let (Expr::Literal(Literal::Int { value, .. }), Some(ty)) =
                    (&self.body.exprs[*operand], self.expr_ty(expr).as_int())
                else {
                    unreachable!("checked above")
                };
                Operand::Const(Constant::int((*value as i128).wrapping_neg(), ty))
            }
            Expr::Path(Res::ConstParam(_))
                if let Some(&param) = self.types.const_params.get(expr) =>
            {
                Operand::Const(Constant::of_ty_const(param, self.expr_ty(expr)))
            }
            Expr::Path(res @ (Res::Const(_) | Res::Assoc { .. }))
                if self.types.reborrows.get(expr).is_none()
                    && self.types.const_arg_regions.get(expr).is_none()
                    && let Some(c) = self.const_of(expr, *res) =>
            {
                Operand::Const(Constant::Item {
                    id: c.konst,
                    args: c.args,
                    ty: self.expr_ty(expr),
                })
            }
            _ => {
                let temp = self.temp_for(expr);
                self.read(temp.into())
            }
        }
    }

    /// The place `expr` denotes: itself if it is a place expression,
    /// otherwise a temporary holding its value.
    fn lower_place(&mut self, expr: ExprId) -> Place {
        if let Some(place) = self.upvar_place(expr) {
            return place;
        }
        match self.body.exprs[expr] {
            Expr::Path(Res::Local(binding)) if self.guard_places.get(binding).is_some() => {
                self.guard_places[binding].clone()
            }
            Expr::Path(Res::Local(binding)) if self.binding_locals.get(binding).is_some() => {
                self.binding_locals[binding].into()
            }
            Expr::Field { expr: base, .. } => {
                let derefs = self.types.field_derefs.get(expr).copied().unwrap_or(0);
                let overloads = self.overloads_of(expr);
                self.lower_place_deref(base, derefs, &overloads)
                    .field(self.field_index(expr))
            }
            Expr::Unary {
                op: UnaryOp::Deref,
                operand,
            } => {
                let overloads = self.overloads_of(expr);
                self.lower_place_deref(operand, 1, &overloads)
            }
            Expr::Index { base, index } if let Some(&instance) = self.types.overloads.get(expr) => {
                self.overloaded_index(expr, (base, index), instance)
            }
            Expr::Index { base, index } => {
                let derefs = self.types.field_derefs.get(expr).copied().unwrap_or(0);
                let overloads = self.overloads_of(expr);
                let place = self.lower_place_deref(base, derefs, &overloads);
                self.index(place, index, self.range(expr))
            }
            Expr::Path(Res::Static(id)) => self.static_place(id, self.range(expr)),
            // Neither declared here nor captured: evaluating it for a
            // temporary would come back here.
            Expr::Path(Res::Local(_)) => {
                let range = self.range(expr);
                self.bug("a local neither declared nor captured", range);
                self.temp(self.value_ty(expr)).into()
            }
            _ => {
                // A temporary that may be borrowed dies where its scope
                // ends (`StorageDead`), whether it needs dropping or not.
                let temp = match (std::mem::take(&mut self.extending), self.extend_at) {
                    (true, Some((scope, at))) => {
                        let ty = self.value_ty(expr);
                        let temp = self.temp(ty);
                        self.lower_into(expr, &temp.into());
                        if scope != usize::MAX {
                            let range = self.range(expr);
                            let at = at.min(self.scopes[scope].locals.len());
                            self.scopes[scope].locals.insert(at, (temp, range));
                            self.extend_at = Some((scope, at + 1));
                        }
                        temp
                    }
                    _ => {
                        let temp = self.temp(self.value_ty(expr));
                        self.lower_into(expr, &temp.into());
                        let range = self.range(expr);
                        let scope = self.temporary_scope();
                        self.scopes[scope].locals.push((temp, range));
                        temp
                    }
                };
                self.storage_temps.insert(temp);
                temp.into()
            }
        }
    }

    /// `base[index]` through `Index::index(&base, index)` or
    /// `IndexMut::index_mut(&mut base, index)`, as type checking chose:
    /// the place the reference it returns points to. As in rustc, the
    /// base is borrowed before the index is evaluated, and not two-phase
    /// (`&mut a[..a.len()]` is E0502); it is unsized if it is an array
    /// indexed as a slice.
    fn overloaded_index(
        &mut self,
        expr: ExprId,
        (base, index): (ExprId, ExprId),
        instance: flux_ty::Instance,
    ) -> Place {
        // Promote the receiver's storage before indexing. The index and its
        // bounds checks still evaluate at runtime.
        let promoted = if self.types.field_derefs.get(expr).copied().unwrap_or(0) == 0
            && self.overloads_of(expr).is_empty()
        {
            if self.items.functions[instance.function].name.as_str() == "index_mut" {
                self.promoted_literal_place(base, Mutability::Mut)
            } else {
                self.promoted_const_place(base)
            }
        } else {
            None
        };
        self.overloaded_index_from(expr, (base, index), instance, promoted)
    }

    fn overloaded_index_from(
        &mut self,
        expr: ExprId,
        (base, index): (ExprId, ExprId),
        instance: flux_ty::Instance,
        promoted_base: Option<Place>,
    ) -> Place {
        let range = self.range(expr);
        let derefs = self.types.field_derefs.get(expr).copied().unwrap_or(0);
        let overloads = self.overloads_of(expr);
        let place =
            promoted_base.unwrap_or_else(|| self.lower_place_deref(base, derefs, &overloads));
        let mutability = if self.items.functions[instance.function].name.as_str() == "index_mut" {
            Mutability::Mut
        } else {
            Mutability::Not
        };
        let ty = self.place_ty(&place);
        let reference = self.temp(Ty::new(TyKind::Ref(mutability, ty)));
        let borrow = Rvalue::Ref {
            raw: false,
            mutability,
            place,
            two_phase: false,
        };
        self.assign(&reference.into(), borrow, range);
        let mut receiver = reference;
        if self.types.unsized_indices.get(expr).is_some()
            && let TyKind::Array(elem, _) = ty.kind()
        {
            let slice = Ty::new(TyKind::Ref(mutability, Ty::slice(elem)));
            let unsized_ = self.temp(slice);
            let operand = self.read(reference.into());
            self.assign(&unsized_.into(), Rvalue::Unsize(operand, slice), range);
            receiver = unsized_;
        }
        // Only the base of an extended borrow's operand is extended.
        self.extending = false;
        let index = self.lower_operand(index);
        let output = Ty::new(TyKind::Ref(mutability, self.expr_ty(expr)));
        let result = self.temp(output);
        self.locals[result].kind = LocalKind::Overloaded { index: true, ty };
        let args = vec![Operand::Move(receiver.into()), index];
        if let (Some(block), Some(bracket)) = (self.current, self.source_map.ops.get(expr)) {
            self.fn_spans.insert(block, bracket.start());
        }
        self.call(
            instance.function,
            instance.args,
            args,
            &result.into(),
            range,
        );
        Place::from(result).deref()
    }

    /// The element of the array or slice at `place` at `index`, after
    /// the check that `index` is within it, at `range`.
    fn index(&mut self, place: Place, index: ExprId, range: TextRange) -> Place {
        let usize = Ty::int(IntTy::Usize);
        let local = self.temp(usize);
        // Only the base of an extended borrow's operand is extended.
        self.extending = false;
        self.lower_into(index, &local.into());
        let len = match self.place_ty(&place).kind() {
            TyKind::Array(_, len) => Operand::Const(Constant::of_ty_const(len, usize)),
            _ => {
                let len = self.temp(usize);
                let rvalue = Rvalue::Len {
                    place: place.clone(),
                    borrows: false,
                };
                self.assign(&len.into(), rvalue, range);
                Operand::Copy(len.into())
            }
        };
        let within = self.temp(Ty::BOOL);
        let index = Operand::Copy(local.into());
        self.assign(
            &within.into(),
            Rvalue::BinaryOp(BinOp::Lt, index.clone(), len.clone()),
            range,
        );
        let msg = AssertMessage::BoundsCheck { len, index };
        self.assert(Operand::Copy(within.into()), true, msg, range);
        place.index(local)
    }

    /// The place `expr` denotes, dereferenced `derefs` times, as an
    /// autoderef (`r.get()`, `r.v`, `r[i]`) or a reborrow (`&*r`) does.
    /// In a closure, that place may be in what the closure captures when
    /// `expr`'s own place is not: `|| r.get()` captures `*r`, not `r`.
    /// Of the dereferences, `overloads` are calls of `Deref::deref` or
    /// `DerefMut::deref_mut`, each of a borrow of the place so far, whose
    /// result is the place dereferenced.
    fn lower_place_deref(
        &mut self,
        expr: ExprId,
        derefs: u32,
        overloads: &[flux_ty::OverloadedDeref],
    ) -> Place {
        // Through references, up to the first overloaded dereference.
        let builtin = overloads.first().map_or(derefs, |o| o.step);
        let mut done = None;
        if builtin > 0
            && !self.upvars.is_empty()
            && let Some((binding, mut proj)) = self.hir_place(expr)
            && self.binding_locals.get(binding).is_none()
        {
            proj.extend((0..builtin).map(|_| flux_ty::CaptureProj::Deref));
            if let Some(place) = self.capture_source(binding, &proj) {
                done = Some(place);
            }
        }
        let (mut place, start) = match done {
            Some(place) => (place, builtin),
            None => (self.lower_place(expr), 0),
        };
        let range = self.range(expr);
        for step in start..derefs {
            place = match overloads.iter().find(|o| o.step == step) {
                Some(o) => self.overloaded_deref(place, *o, range),
                None => {
                    let ty = self.place_ty(&place);
                    place.deref_of(ty)
                }
            };
        }
        place
    }

    /// `*Deref::deref(&place)`, or `*DerefMut::deref_mut(&mut place)`.
    fn overloaded_deref(
        &mut self,
        place: Place,
        o: flux_ty::OverloadedDeref,
        range: TextRange,
    ) -> Place {
        let Some(function) = flux_ty::deref_fn(self.items, o.mutability) else {
            self.bug("an overloaded dereference without `Deref`", range);
            return place.deref();
        };
        let ty = self.place_ty(&place);
        let reference = self.temp(Ty::new(TyKind::Ref(o.mutability, ty)));
        let borrow = Rvalue::Ref {
            raw: false,
            mutability: o.mutability,
            place,
            two_phase: false,
        };
        self.assign(&reference.into(), borrow, range);
        let result = self.temp(Ty::new(TyKind::Ref(o.mutability, o.target)));
        self.locals[result].kind = LocalKind::Overloaded { index: false, ty };
        let args = vec![Operand::Move(reference.into())];
        self.call(function, Ty::list(&[ty]), args, &result.into(), range);
        Place::from(result).deref()
    }

    /// The overloaded dereferences among `expr`'s autoderef.
    fn overloads_of(&self, expr: ExprId) -> Vec<flux_ty::OverloadedDeref> {
        self.types
            .overloaded_derefs
            .get(expr)
            .cloned()
            .unwrap_or_default()
    }

    /// The place `expr` denotes, for a pattern to match: in a closure,
    /// perhaps one that is not captured itself but whose parts are.
    fn pat_place(&mut self, expr: ExprId) -> PatPlace {
        if let Some((binding, proj)) = self.hir_place(expr)
            && self.binding_locals.get(binding).is_none()
            && self.guard_places.get(binding).is_none()
            && self.capture_source(binding, &proj).is_none()
        {
            return PatPlace::Upvar(binding, proj);
        }
        PatPlace::Place(self.lower_place(expr))
    }

    /// `place` as a place here, which a pattern reads or binds.
    fn resolve(&mut self, place: PatPlace, range: TextRange) -> Place {
        match place {
            PatPlace::Place(place) => place,
            PatPlace::Upvar(binding, proj) => match self.capture_source(binding, &proj) {
                Some(place) => place,
                None => {
                    let ty = self.pat_place_ty(&PatPlace::Upvar(binding, proj));
                    self.bug(
                        "a pattern reads a place its closure does not capture",
                        range,
                    );
                    self.temp(ty).into()
                }
            },
        }
    }

    fn is_enum(&self, ty: Ty) -> bool {
        matches!(ty.kind(), TyKind::Adt(adt, _) if self.items.structs[adt.strukt].is_enum())
    }

    fn pat_place_ty(&self, place: &PatPlace) -> Ty {
        match place {
            PatPlace::Place(place) => self.place_ty(place),
            PatPlace::Upvar(binding, proj) => {
                let ty = self.types.binding_types.get(*binding).copied();
                let ty = PlaceTy::from(ty.unwrap_or(Ty::ERROR));
                let ty = proj.iter().fold(ty, |ty, &p| {
                    let elem = match p {
                        flux_ty::CaptureProj::Deref if flux_solve::box_pointee(ty.ty).is_some() => {
                            ProjectionElem::BoxDeref
                        }
                        flux_ty::CaptureProj::Deref => ProjectionElem::Deref,
                        flux_ty::CaptureProj::Field(i) => ProjectionElem::Field(i),
                    };
                    let ty = if matches!(p, flux_ty::CaptureProj::Field(_)) && self.is_enum(ty.ty) {
                        ty.project(ProjectionElem::Downcast(0), &self.typed.sigs)
                    } else {
                        ty
                    };
                    let ty = ty.project(elem, &self.typed.sigs);
                    PlaceTy {
                        ty: self.normalize(ty.ty),
                        ..ty
                    }
                });
                ty.ty
            }
        }
    }

    /// Code that type checking rules out, which MIR building lowers to
    /// `unreachable` and records in [`Body::bugs`]: expected where the
    /// program has errors (bodies are built to check them, or to
    /// evaluate constants, before all errors are known), and a bug in
    /// flux anywhere else, which [`build_file`] reports.
    fn bug(&mut self, what: &'static str, range: TextRange) {
        self.bugs.push((range, what));
        self.terminate(TerminatorKind::Unreachable, range);
    }

    /// Static `id`, as a place: behind a temporary holding its address,
    /// `&T`, or `*mut T` for a `static mut`, as in rustc.
    fn static_place(&mut self, id: flux_hir::ConstId, range: TextRange) -> Place {
        let ty = self.typed.sigs.consts.get(id).copied().unwrap_or(Ty::ERROR);
        let ty = self.normalize(ty);
        let pointer = if self.items.consts[id].is_static_mut() {
            Ty::raw_ptr(Mutability::Mut, ty)
        } else {
            Ty::new(TyKind::Ref(Mutability::Not, ty))
        };
        let temp = self.locals.alloc(LocalDecl {
            ty: pointer,
            kind: LocalKind::Static(id),
        });
        let address = Operand::Const(Constant::Static { id, ty: pointer });
        self.assign(&temp.into(), Rvalue::Use(address), range);
        Place::from(temp).deref()
    }

    /// In a closure's body, the place `expr` denotes if it is in a place
    /// the closure captures.
    fn upvar_place(&self, expr: ExprId) -> Option<Place> {
        if self.upvars.is_empty() {
            return None;
        }
        let (binding, proj) = self.hir_place(expr)?;
        if self.binding_locals.get(binding).is_some() {
            return None;
        }
        self.capture_source(binding, &proj)
    }

    /// The place of binding `binding`, then `proj`, here: in a guard's
    /// scrutinee alias, a local, or in what a closure captures.
    fn capture_source(&self, binding: BindingId, proj: &[flux_ty::CaptureProj]) -> Option<Place> {
        let (mut place, rest) = match self.guard_places.get(binding) {
            Some(place) => (place.clone(), proj),
            None => match self.binding_locals.get(binding) {
                Some(&local) => (Place::from(local), proj),
                None => {
                    let (capture, place) = self
                        .upvars
                        .iter()
                        .find(|(c, _)| c.binding == binding && proj.starts_with(&c.projection))?;
                    (place.clone(), &proj[capture.projection.len()..])
                }
            },
        };
        for &p in rest {
            place = match p {
                flux_ty::CaptureProj::Deref => {
                    let ty = self.place_ty(&place);
                    place.deref_of(ty)
                }
                // Of an enum, a field of its only variant.
                flux_ty::CaptureProj::Field(i) if self.is_enum(self.place_ty(&place)) => {
                    place.downcast(0).field(i)
                }
                flux_ty::CaptureProj::Field(i) => place.field(i),
            };
        }
        Some(place)
    }

    /// The binding `expr` is a place in, and the path to it, if it is a
    /// place expression.
    fn hir_place(&self, expr: ExprId) -> Option<(BindingId, Vec<flux_ty::CaptureProj>)> {
        match self.body.exprs[expr] {
            Expr::Path(Res::Local(binding)) => Some((binding, Vec::new())),
            // Not through an overloaded dereference, which calls code.
            Expr::Field { .. } | Expr::Unary { .. }
                if self.types.overloaded_derefs.get(expr).is_some() =>
            {
                None
            }
            Expr::Field { expr: base, .. } => {
                let (binding, mut proj) = self.hir_place(base)?;
                let derefs = self.types.field_derefs.get(expr).copied().unwrap_or(0);
                proj.extend((0..derefs).map(|_| flux_ty::CaptureProj::Deref));
                proj.push(flux_ty::CaptureProj::Field(self.field_index(expr)));
                Some((binding, proj))
            }
            Expr::Unary {
                op: UnaryOp::Deref,
                operand,
            } => {
                let (binding, mut proj) = self.hir_place(operand)?;
                proj.push(flux_ty::CaptureProj::Deref);
                Some((binding, proj))
            }
            _ => None,
        }
    }

    /// `|..| body`: the closure, from what it captures, each read or
    /// borrowed here.
    fn lower_closure(&mut self, expr: ExprId, dest: &Place, range: TextRange) {
        let Some(info) = self.types.closures.get(expr) else {
            self.bug("a closure without capture analysis", range);
            return;
        };
        let mut operands = Vec::new();
        for capture in info.captures.iter() {
            let Some(place) = self.capture_source(capture.binding, &capture.projection) else {
                self.bug("a capture of a place not found here", range);
                return;
            };
            // Even bindings initialized before the guard (Copy values and
            // references) are immutable until it passes. Deferred bindings
            // may also belong to an enclosing guard.
            let guarded = self.guard_places.get(capture.binding).is_some()
                || self.guard_bindings.contains(&capture.binding);
            let operand = match capture.mode {
                flux_ty::CaptureMode::ByValue => {
                    let operand = self.read(place);
                    if guarded && let Operand::Move(place) = operand {
                        let name = self.body.bindings[capture.binding].name;
                        self.errors.push(flux_hir::Diagnostic::new(
                            capture.range,
                            format!("cannot move out of `{name}` in pattern guard"),
                        ));
                        // As for a direct guard read, leave the scrutinee
                        // initialized after diagnosing the invalid move.
                        Operand::Copy(place)
                    } else {
                        operand
                    }
                }
                mode @ (flux_ty::CaptureMode::ByRef(_) | flux_ty::CaptureMode::Unique) => {
                    let mutability = match mode {
                        flux_ty::CaptureMode::ByRef(m) => m,
                        flux_ty::CaptureMode::Unique => Mutability::Mut,
                        flux_ty::CaptureMode::ByValue => unreachable!(),
                    };
                    let temp = self.temp(capture.upvar_ty());
                    let rvalue = Rvalue::Ref {
                        raw: false,
                        mutability,
                        place,
                        two_phase: false,
                    };
                    self.capture_uses.push(CaptureUse {
                        local: temp,
                        range: capture.range,
                        assigned: capture.assigned,
                        unique: mode == flux_ty::CaptureMode::Unique,
                    });
                    self.assign(&temp.into(), rvalue, range);
                    Operand::Move(temp.into())
                }
            };
            operands.push(operand);
        }
        self.assign(
            dest,
            Rvalue::Aggregate(AggregateKind::Closure, operands),
            range,
        );
    }

    /// A method's receiver, or the value a call of a value calls,
    /// dereferenced and borrowed or moved as type checking said, in a
    /// temporary, so that errors about it point at it.
    fn adjusted_receiver(
        &mut self,
        call: ExprId,
        receiver: ExprId,
        method: flux_ty::Method,
    ) -> Operand {
        let receiver_range = self.range(receiver);
        let overloads = self.overloads_of(call);
        // Autoref borrows the receiver's allocation just as an explicit
        // `&literal` does. Promote only the pure receiver, never the method
        // call, a local place, or a value reached through overloaded Deref.
        let promoted = if method.derefs == 0
            && overloads.is_empty()
            && !is_place(self.body, self.types, receiver)
        {
            match method.autoref {
                Some(Mutability::Not) => self.promoted_const_place(receiver),
                Some(Mutability::Mut) => self.promoted_literal_place(receiver, Mutability::Mut),
                None => None,
            }
        } else {
            None
        };
        let place =
            promoted.unwrap_or_else(|| self.lower_place_deref(receiver, method.derefs, &overloads));
        let ty = match method.autoref {
            Some(m) => Ty::new(TyKind::Ref(m, self.place_ty(&place))),
            None => self.place_ty(&place),
        };
        let temp = self.temp(ty);
        // A receiver taken by value is moved in now, so it is
        // dropped if an argument leaves first.
        if method.autoref.is_none() && self.needs_drop(ty) {
            self.drop_operand(temp, receiver_range);
        }
        // rustc's two-phase borrows are for autoref alone, not unsizing:
        // `arr.swap(0, arr.len() - 1)` is E0502.
        let rvalue = match method.autoref {
            Some(mutability) => Rvalue::Ref {
                raw: false,
                mutability,
                place,
                two_phase: mutability == Mutability::Mut && !method.unsize,
            },
            None => Rvalue::Use(self.read(place)),
        };
        self.assign(&temp.into(), rvalue, receiver_range);
        // `arr.iter()`: the reference to the array, as one to a slice.
        if method.unsize
            && let TyKind::Ref(m, pointee) = ty.kind()
            && let TyKind::Array(elem, _) = pointee.kind()
        {
            let slice = Ty::new(TyKind::Ref(m, Ty::new(TyKind::Slice(elem))));
            let unsized_ = self.temp(slice);
            let operand = self.read(temp.into());
            self.assign(
                &unsized_.into(),
                Rvalue::Unsize(operand, slice),
                receiver_range,
            );
            return self.read(unsized_.into());
        }
        self.read(temp.into())
    }

    /// `ty` with its associated types normalized by the bounds in scope.
    fn normalize(&self, ty: Ty) -> Ty {
        flux_solve::traits::normalize_with_memberships(
            self.items,
            &self.typed.sigs,
            &self.projections,
            &self.env,
            ty,
        )
    }

    fn field_index(&self, expr: ExprId) -> u32 {
        self.types.field_indices.get(expr).copied().unwrap_or(0)
    }

    /// The index of field `name` of `strukt`, or of its variant `variant`.
    fn struct_field(&self, strukt: StructId, variant: u32, name: Symbol) -> u32 {
        self.items.structs[strukt]
            .variant(variant)
            .field(name)
            .map_or(0, |(i, _)| i as u32)
    }

    /// The aggregate that builds `strukt`, or its variant `variant`.
    fn aggregate(&self, strukt: StructId, variant: u32) -> AggregateKind {
        if self.items.structs[strukt].is_enum() {
            AggregateKind::Variant(strukt, variant)
        } else {
            AggregateKind::Struct(strukt)
        }
    }

    fn float_literal(&self, text: Symbol, expr: ExprId) -> Constant {
        self.promoted_float(text, self.expr_ty(expr))
    }

    fn constant(&mut self, literal: &Literal, expr: ExprId) -> Constant {
        match (literal, self.expr_ty(expr).as_int()) {
            (Literal::Float { text, .. }, _) => self.float_literal(*text, expr),
            (Literal::Int { value, .. }, Some(ty)) => Constant::int(*value as i128, ty),
            (Literal::Bool(value), _) => Constant::Bool(*value),
            (Literal::Char(c), _) => Constant::Char(*c),
            // A string's text and a byte string's bytes are promoted, as
            // rustc keeps them in static memory.
            (Literal::Str(_) | Literal::ByteStr(_), _) => {
                let value = text_value(literal).expect("a string literal");
                let index = self.promoted.len() as u32;
                self.promoted.push(value);
                Constant::Promoted {
                    index,
                    ty: self.expr_ty(expr),
                }
            }
            (Literal::CStr(bytes), _) => {
                self.c_strings.push(bytes.clone());
                Constant::CStr(self.c_strings.len() as u32 - 1)
            }
            _ => Constant::Unit,
        }
    }

    /// Borrow a projection of a constant or promotable literal root in
    /// read-only storage. Retain the full allocation and its alignment;
    /// indexing still evaluates its ordinary bounds checks and trait call.
    fn promoted_const_place(&mut self, expr: ExprId) -> Option<Place> {
        let written = self.types.const_arg_regions.get(expr);
        if written
            .is_some_and(|rows| !matches!(rows.as_slice(), [(flux_ty::regions::IMPL_SELF_ARG, _)]))
        {
            return None;
        }
        match self.body.exprs[expr] {
            Expr::Path(res) => {
                let constant = self.const_of(expr, res)?;
                let ty = self.own_ty(expr);
                if (self.needs_drop(ty)
                    || flux_solve::traits::has_interior_mutability(
                        self.items,
                        &self.typed.sigs,
                        ty,
                    ))
                    && self.promotable(expr).is_none()
                {
                    return None;
                }
                if !constant.args.is_empty() || written.is_some() {
                    let reference = Ty::new(TyKind::Ref(Mutability::Not, ty));
                    let pointer = self.temp(reference);
                    if let Some(written) = written {
                        self.operand_type_args.insert(pointer, written.clone());
                    }
                    self.assign(
                        &pointer.into(),
                        Rvalue::Use(Operand::Const(Constant::ItemRef {
                            id: constant.konst,
                            args: constant.args,
                            ty: reference,
                        })),
                        self.range(expr),
                    );
                    return Some(Place::from(pointer).deref());
                }
                Some(self.static_place(constant.konst, self.range(expr)))
            }
            Expr::Field { expr: base, .. }
                if self.types.field_derefs.get(expr).copied().unwrap_or(0) == 0 =>
            {
                let place = self.promoted_const_place(base)?;
                Some(place.field(self.field_index(expr)))
            }
            Expr::Index { base, index }
                if self.types.field_derefs.get(expr).copied().unwrap_or(0) == 0 =>
            {
                let place = self.promoted_const_place(base)?;
                if let Some(&instance) = self.types.overloads.get(expr) {
                    Some(self.overloaded_index_from(expr, (base, index), instance, Some(place)))
                } else {
                    Some(self.index(place, index, self.range(expr)))
                }
            }
            _ => self.promoted_literal_place(expr, Mutability::Not),
        }
    }

    /// Pure literal storage shared by explicit projections and implicit
    /// receiver borrows. Mutable promotion is limited to the literal `[]`;
    /// there is no stored payload to mutate, drop, or constrain invariantly.
    fn promoted_literal_place(&mut self, expr: ExprId, mutability: Mutability) -> Option<Place> {
        let value = if mutability == Mutability::Mut {
            match self.body.exprs[expr] {
                Expr::Array(fields) if self.body.lists[fields].is_empty() => {
                    crate::eval::Value::Aggregate(Default::default())
                }
                _ => return None,
            }
        } else {
            self.promotable(expr)?
        };
        self.check_promoted_functions(expr);
        let index = self.promoted.len() as u32;
        self.promoted.push(value);
        let ty = Ty::new(TyKind::Ref(mutability, self.own_ty(expr)));
        let pointer = self.temp(ty);
        self.assign(
            &pointer.into(),
            Rvalue::Use(Operand::Const(Constant::Promoted { index, ty })),
            self.range(expr),
        );
        Some(Place::from(pointer).deref())
    }

    /// Coercing a `*mut` pointer to a `*const` one keeps its pointee's
    /// lifetimes, which a cast written with `as` may change.
    fn relate_pointer_coercion(&mut self, source: Local, dest: &Place, range: TextRange) {
        if let TyKind::RawPtr(_, pointee) = self.locals[source].ty.kind()
            && let TyKind::RawPtr(_, target) = self.place_ty(dest).kind()
            && pointee == target
        {
            let covariant = flux_ty::regions::Variance::Covariant;
            self.region_relations
                .push((source.into(), dest.clone(), covariant, range));
        }
    }

    /// Evaluates `expr` and stores its value in `dest`, reborrowing it if
    /// type checking said so.
    fn lower_into(&mut self, expr: ExprId, dest: &Place) {
        if self.own_ty(expr) == Ty::NEVER && self.types.never_coercions.get(expr).is_some() {
            // Evaluate the diverging expression with its own type. Its caller
            // uses a destination of the coerced type only on unreachable paths.
            let never = self.temp(Ty::NEVER);
            self.lower_value(expr, &never.into());
            return;
        }
        // A binder/free-region coercion of a pointer is represented even
        // though both signatures have the same machine pointer layout.
        if self.types.reified.get(expr).is_some()
            && matches!(self.own_ty(expr).kind(), TyKind::FnPtr(_))
            && self.own_ty(expr) != self.place_ty(dest)
        {
            let source = self.temp(self.own_ty(expr));
            self.lower_value(expr, &source.into());
            let value = self.read(source.into());
            self.assign(
                dest,
                Rvalue::Cast(value, self.place_ty(dest)),
                self.range(expr),
            );
            return;
        }
        // A function item coerced to a pointer: the item is evaluated,
        // for what its expression does, then its address taken.
        if self.types.reified.get(expr).is_some()
            && let TyKind::FnDef(def) = self.own_ty(expr).kind()
        {
            let item = self.temp(self.own_ty(expr));
            self.lower_value(expr, &item.into());
            let ty = self.place_ty(dest);
            let pointer = self.reify_item(expr, def, ty, Some(item));
            self.assign(dest, Rvalue::Use(pointer), self.range(expr));
            return;
        }
        // A closure that captures nothing coerced to a pointer: to its
        // `call_once`, which takes nothing for it.
        if self.types.reified.get(expr).is_some()
            && let Some(instance) = self.closure_pointer(self.own_ty(expr))
        {
            let closure = self.own_ty(expr);
            let item = self.temp(closure);
            self.lower_value(expr, &item.into());
            let ty = self.place_ty(dest);
            let pointer = Constant::Fn {
                function: instance.function,
                args: instance.args,
                ty,
            };
            self.assign(dest, Rvalue::Use(Operand::Const(pointer)), self.range(expr));
            return;
        }
        // A reference to an array as one to a slice: the reference, then
        // its unsizing; a reference as a raw pointer, the same.
        if let Some(&ty) = self.types.unsizes.get(expr) {
            if let Some((from_pointer, pointer)) =
                flux_solve::pin_pointer(self.items, self.expr_ty(expr))
                    .zip(flux_solve::pin_pointer(self.items, ty))
                && let TyKind::Adt(pin, _) = ty.kind()
            {
                // Move only the pointer wrapper. The pinned payload stays at
                // its address, and the ordinary inner unsize checks its regions.
                let source = self.temp(self.expr_ty(expr));
                self.lower_value(expr, &source.into());
                let place = Place::from(source).field(0);
                let value = if let (
                    TyKind::Ref(Mutability::Mut, pointee),
                    TyKind::Ref(Mutability::Not, _),
                ) = (from_pointer.kind(), pointer.kind())
                {
                    let reference = self.temp(Ty::new(TyKind::Ref(Mutability::Not, pointee)));
                    self.assign(
                        &reference.into(),
                        Rvalue::Ref {
                            raw: false,
                            mutability: Mutability::Not,
                            place: place.deref_of(from_pointer),
                            two_phase: false,
                        },
                        self.range(expr),
                    );
                    self.read(reference.into())
                } else {
                    self.read(place)
                };
                let target = self.temp(pointer);
                self.assign(
                    &target.into(),
                    Rvalue::Unsize(value, pointer),
                    self.range(expr),
                );
                let value = self.read(target.into());
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Struct(pin.strukt), vec![value]),
                    self.range(expr),
                );
                return;
            }
            let reference = match self.types.reborrows.get(expr) {
                Some(&m) => {
                    let pointee = match self.expr_ty(expr).kind() {
                        TyKind::Ref(_, pointee) => pointee,
                        _ => Ty::ERROR,
                    };
                    Ty::new(TyKind::Ref(m, pointee))
                }
                None => self.expr_ty(expr),
            };
            let temp = self.temp(reference);
            self.lower_reborrowed(expr, &temp.into());
            let mut operand = self.read(temp.into());
            let to_object =
                matches!(ty.kind(), TyKind::Ref(_, p) | TyKind::RawPtr(_, p) if p.is_dyn());
            let pointee = |ty: Ty| match ty.kind() {
                TyKind::Ref(_, p) | TyKind::RawPtr(_, p) => Some(p),
                _ => None,
            };
            let structural = pointee(reference)
                .zip(pointee(ty))
                .is_some_and(|(a, b)| flux_solve::array_unsize(&self.typed.sigs, a, b).is_some());
            // Normalize pointer kind and mutability before adding metadata.
            if let TyKind::RawPtr(m, _) = ty.kind()
                && (to_object || structural)
                && let Some(pointee) = pointee(reference)
            {
                let raw_ty = Ty::raw_ptr(m, pointee);
                if reference != raw_ty {
                    let raw = self.temp(raw_ty);
                    self.assign(&raw.into(), Rvalue::Cast(operand, raw_ty), self.range(expr));
                    self.relate_pointer_coercion(temp, &raw.into(), self.range(expr));
                    operand = self.read(raw.into());
                }
            }
            let rvalue = if let TyKind::RawPtr(..) = ty.kind()
                && !to_object
                && !structural
            {
                self.relate_pointer_coercion(temp, dest, self.range(expr));
                Rvalue::Cast(operand, ty)
            } else {
                Rvalue::Unsize(operand, ty)
            };
            // At the value a block ends with, where rustc reports what
            // the coercion needs.
            let mut at = expr;
            while let Expr::Block {
                tail: Some(tail), ..
            } = self.body.exprs[at]
            {
                at = tail;
            }
            self.assign(dest, rvalue, self.range(at));
            return;
        }
        self.lower_reborrowed(expr, dest);
    }

    /// Late outputs use a tied register conservatively. Seed that register
    /// without reading the possibly uninitialized output place.
    fn asm_output_seed(&mut self, ty: Ty, range: TextRange) -> Operand {
        let value = match ty.kind() {
            TyKind::Int(int) => return Operand::Const(Constant::int(0, int)),
            TyKind::Float(float) => return Operand::Const(Constant::Float { bits: 0, ty: float }),
            TyKind::RawPtr(..) => Rvalue::Cast(Operand::Const(Constant::int(0, IntTy::Usize)), ty),
            TyKind::Array(elem, length) => {
                let zero = self.asm_output_seed(elem, range);
                Rvalue::Repeat(zero, length)
            }
            TyKind::Adt(adt, _) => {
                let fields = flux_solve::fields(&self.typed.sigs, ty).unwrap_or_default();
                let values = fields
                    .iter()
                    .map(|&ty| self.asm_output_seed(ty, range))
                    .collect();
                Rvalue::Aggregate(AggregateKind::Struct(adt.strukt), values)
            }
            _ => unreachable!("checked assembly output type"),
        };
        let local = self.temp(ty);
        self.assign(&local.into(), value, range);
        self.read(local.into())
    }

    /// Whether `ty` is a number, `bool` or `char`.
    fn is_scalar(&self, ty: Ty) -> bool {
        ty.scalar_int().is_some() || ty.as_float().is_some() || ty == Ty::BOOL
    }

    /// Whether a borrow of `lhs op rhs` may evaluate it at compile time: if
    /// its operands are numbers, and it cannot panic or overflow.
    fn promotable_operator(&self, op: BinaryOp, lhs: ExprId, rhs: ExprId) -> bool {
        if !matches!(op, BinaryOp::Arith(_) | BinaryOp::Cmp(_)) || !self.is_scalar(self.own_ty(lhs))
        {
            return false;
        }
        let float = self.own_ty(lhs).as_float().is_some();
        let divides = matches!(op, BinaryOp::Arith(ArithOp::Div | ArithOp::Rem));
        // Operands known here would have been evaluated already.
        float || !divides && (self.promotable(lhs).is_none() || self.promotable(rhs).is_none())
    }

    /// Whether a borrow of a call of `function` may evaluate it at compile
    /// time: those of `core` that rustc marks `#[rustc_promotable]`.
    fn promotable_function(&self, function: FunctionId) -> bool {
        let data = &self.items.functions[function];
        self.items.is_core(data.loc.module)
            && data.is_const
            && match data.name.as_str() {
                "size_of" | "align_of" | "min_value" | "max_value" => data.params.is_empty(),
                "new" => matches!(
                    self.typed.sigs[function].ret.kind(),
                    TyKind::Adt(adt, _) if adt.name.as_str() == "RangeInclusive"
                ),
                _ => false,
            }
    }

    /// Qualifies an immutable temporary for static storage. Const
    /// initializers can evaluate calls. Implicit promotion requires a value
    /// whose construction does not call user code.
    /// User locals, mutation, destructors and interior-mutable stored fields
    /// cannot acquire static storage through this path.
    fn const_temporary(&self, expr: ExprId, const_initializer: bool) -> bool {
        let mut expressions = vec![expr];
        let mut seen_exprs = rustc_hash::FxHashSet::default();
        let mut seen_types = rustc_hash::FxHashSet::default();
        while let Some(expr) = expressions.pop() {
            if !seen_exprs.insert(expr) {
                continue;
            }
            // An independently promoted shared reference already has
            // static storage. Its active value can qualify even when another
            // variant of its pointee would drop or use interior mutability.
            // An operator whose value is known does not panic.
            if matches!(
                self.body.exprs[expr],
                Expr::Ref { mutable: false, .. } | Expr::Binary { .. }
            ) && self.promotable(expr).is_some()
            {
                continue;
            }
            let ty = self
                .types
                .expr_types
                .get(expr)
                .copied()
                .unwrap_or(Ty::ERROR);
            let active_fields_are_written = const_initializer
                && match self.body.exprs[expr] {
                    Expr::Tuple(_) | Expr::Array(_) | Expr::Repeat { .. } => true,
                    Expr::Record { spread: None, .. }
                    | Expr::Path(Res::Struct(_) | Res::Variant(..)) => {
                        matches!(ty.kind(), TyKind::Adt(adt, _) if !self.items.structs[adt.strukt].is_union)
                    }
                    Expr::Call { callee, .. } => matches!(
                        self.body.exprs[callee],
                        Expr::Path(Res::Struct(_) | Res::Variant(..))
                    ),
                    _ => false,
                };
            let mut types = Vec::new();
            if active_fields_are_written {
                // The expression walk qualifies each constructed field,
                // including const call results. Inactive variants need no
                // qualification, but the aggregate's own destructor does.
                if ty == Ty::ERROR || !self.promotion_root_is_dropless_and_immutable(ty) {
                    return false;
                }
            } else {
                types.push(ty);
            }
            while let Some(ty) = types.pop() {
                if !seen_types.insert(ty) {
                    continue;
                }
                if self.needs_drop(ty) {
                    return false;
                }
                match ty.kind() {
                    TyKind::Param(_)
                    | TyKind::Infer(_)
                    | TyKind::Alias(_)
                    | TyKind::Opaque(_)
                    | TyKind::Error => return false,
                    TyKind::Adt(adt, _) => {
                        if ["cell", "ref_cell", "unsafe_cell"]
                            .iter()
                            .any(|lang| flux_solve::is_lang_struct(self.items, adt.strukt, lang))
                        {
                            return false;
                        }
                        let Some(fields) = flux_solve::contents(&self.typed.sigs, ty) else {
                            return false;
                        };
                        types.extend_from_slice(fields);
                    }
                    TyKind::Array(element, _) => types.push(element),
                    TyKind::Tuple(fields) => types.extend_from_slice(fields),
                    _ => {}
                }
            }
            // An explicit const block evaluates its own body at compile time.
            // Promotion only needs to qualify the value it produces.
            if self.body.const_blocks.get(expr).is_some() {
                continue;
            }
            let args = match &self.body.exprs[expr] {
                Expr::Literal(_) | Expr::Path(Res::Const(_) | Res::ConstParam(_)) => continue,
                Expr::Path(res @ Res::Assoc { .. })
                    if const_initializer || self.const_of(expr, *res).is_some() =>
                {
                    continue;
                }
                Expr::Path(Res::Static(id))
                    if const_initializer
                        && !self.items.consts[*id].is_static_mut()
                        && self.items.consts[*id].extern_symbol.is_none() =>
                {
                    continue;
                }
                Expr::Path(Res::Struct(id))
                    if self.items.structs[*id].variant(0).kind == StructKind::Unit =>
                {
                    continue;
                }
                Expr::Path(Res::Variant(id, variant))
                    if self.items.structs[*id].variant(*variant).kind == StructKind::Unit =>
                {
                    continue;
                }
                Expr::Array(fields) | Expr::Tuple(fields) => *fields,
                Expr::Field { expr: base, .. }
                    if self.types.field_derefs.get(expr).copied().unwrap_or(0) == 0 =>
                {
                    expressions.push(*base);
                    continue;
                }
                Expr::Record { fields, spread, .. } => {
                    expressions.extend(self.body.lists[*fields].iter().map(|&(_, field)| field));
                    expressions.extend(*spread);
                    continue;
                }
                Expr::Call { callee, args } => {
                    let constructor = matches!(
                        self.body.exprs[*callee],
                        Expr::Path(Res::Struct(_) | Res::Variant(..))
                    );
                    let const_call = self.types.calls.get(*callee).is_some_and(|instance| {
                        if const_initializer {
                            self.items.functions[instance.function].is_const
                        } else {
                            self.promotable_function(instance.function)
                        }
                    });
                    if !constructor && !const_call {
                        return false;
                    }
                    *args
                }
                Expr::MethodCall { receiver, args, .. } => {
                    if !const_initializer
                        || !self.types.calls.get(expr).is_some_and(|instance| {
                            self.items.functions[instance.function].is_const
                        })
                    {
                        return false;
                    }
                    expressions.push(*receiver);
                    *args
                }
                Expr::Block {
                    stmts,
                    tail: Some(tail),
                    ..
                } if self.body.lists[*stmts].is_empty() => {
                    expressions.push(*tail);
                    continue;
                }
                Expr::Ref {
                    mutable: false,
                    expr,
                }
                | Expr::Cast { expr, .. } => {
                    // A pointer has no address at compile time.
                    if !const_initializer && ty.as_int().is_some() {
                        let from = self.own_ty(*expr);
                        let enum_ = matches!(from.kind(), TyKind::Adt(..));
                        if !enum_ && !self.is_scalar(from) {
                            return false;
                        }
                    }
                    expressions.push(*expr);
                    continue;
                }
                Expr::Repeat { value, .. } => {
                    expressions.push(*value);
                    continue;
                }
                // Constructing a capture-free closure is harmless in a
                // const call. MIR still reifies its pointer when needed.
                Expr::Closure {
                    is_async: false, ..
                } if self
                    .types
                    .closures
                    .get(expr)
                    .is_some_and(|info| info.captures.is_empty()) =>
                {
                    continue;
                }
                Expr::Unary { operand, op }
                    if (const_initializer || *op != UnaryOp::Deref)
                        && self.types.overloads.get(expr).is_none() =>
                {
                    expressions.push(*operand);
                    continue;
                }
                Expr::Binary { op, lhs, rhs }
                    if self.types.overloads.get(expr).is_none()
                        && (const_initializer || self.promotable_operator(*op, *lhs, *rhs)) =>
                {
                    expressions.extend([*lhs, *rhs]);
                    continue;
                }
                _ => return false,
            };
            expressions.extend(self.body.lists[args].iter().copied());
        }
        true
    }

    /// The value of `expr` if rustc would promote a borrow of it to a
    /// constant: literals and aggregates built without executing user code.
    /// Every stored field and nested reference must itself be promotable;
    /// runtime inputs, destructors and interior mutability keep local storage.
    fn promotable(&self, expr: ExprId) -> Option<crate::eval::Value> {
        self.promotable_in(self.body, self.types, expr, &mut Vec::new())
    }

    fn closure_pointer(&self, closure: Ty) -> Option<flux_ty::Instance> {
        let TyKind::Closure(_, args) = closure.kind() else {
            return None;
        };
        let once = flux_ty::fn_trait(self.items, flux_ty::ClosureKind::FnOnce)?;
        let function = self.items.traits[once].function(self.items, Symbol::intern("call_once"))?;
        let params = flux_ty::ClosureArgs::split(args).params();
        Some(flux_ty::Instance {
            function,
            args: Ty::list(&[closure, params]),
        })
    }

    /// Retain an immediate item's instantiation separately from its erased
    /// address. A distinct temporary prevents a later assignment from borrowing
    /// the proof attached to another reification of the same local.
    fn reify_item(
        &mut self,
        expr: ExprId,
        def: flux_ty::FnDefTy,
        ty: Ty,
        source: Option<Local>,
    ) -> Operand {
        let pointer = Operand::Const(Constant::Fn {
            function: def.function,
            args: def.args,
            ty,
        });
        let written = self.types.call_regions.get(expr);
        let path = matches!(
            self.body.exprs[expr],
            Expr::Path(Res::Function(_) | Res::Assoc { .. })
        );
        let inferred = matches!(ty.kind(), TyKind::FnPtr(sig) if
            sig.regions.is_some_and(|regions| regions.free != 0))
            && self.body.inferred_function_path(expr) == Some(def.function);
        let stored = source.filter(|&local| {
            !path && !inferred && flux_ty::regions::slots(self.items, self.locals[local].ty) != 0
        });
        if stored.is_none()
            && !inferred
            && (!path
                || (written.is_none()
                    && !def
                        .args
                        .iter()
                        .any(|&ty| flux_ty::regions::slots(self.items, ty) != 0)))
        {
            return pointer;
        }
        let local = self.temp(ty);
        if let Some(source) = stored {
            self.item_reifications.insert(local, source);
        }
        let tables = written.cloned().unwrap_or_default();
        if self.const_closure.is_some()
            && tables.iter().any(|(_, row)| {
                row.iter()
                    .any(|r| matches!(r, flux_ty::regions::Region::Param(_)))
            })
        {
            self.errors.push(flux_hir::Diagnostic::new(
                self.range(expr),
                "named type argument lifetimes in constant closures are not supported yet",
            ));
        } else {
            self.operand_type_args.insert(local, tables);
        }
        self.assign(&local.into(), Rvalue::Use(pointer), self.range(expr));
        self.read(local.into())
    }

    /// Promotion removes ordinary value evaluation, but must retain each
    /// function item's region proof against its exact destination signature.
    fn check_promoted_functions(&mut self, expr: ExprId) {
        let mut pending = vec![expr];
        while let Some(expr) = pending.pop() {
            if let Some(&ty) = self.types.reified.get(expr)
                && let TyKind::FnDef(def) = self.own_ty(expr).kind()
            {
                let pointer = self.reify_item(expr, def, ty, None);
                // A reification without generic region arguments still needs
                // its signature proof when the aggregate itself is promoted.
                if matches!(pointer, Operand::Const(_)) {
                    let local = self.temp(ty);
                    self.assign(&local.into(), Rvalue::Use(pointer), self.range(expr));
                }
            } else if let Some(&ty) = self.types.reified.get(expr)
                && matches!(self.body.exprs[expr], Expr::Closure { .. })
            {
                let local = self.temp(ty);
                self.lower_into(expr, &local.into());
            } else {
                // Only the pure expression forms admitted by promotable_in
                // can reach this walk. Named constants check their own bodies.
                match &self.body.exprs[expr] {
                    Expr::Tuple(fields) | Expr::Array(fields) => {
                        pending.extend(self.body.lists[*fields].iter().copied());
                    }
                    Expr::Repeat { value, .. } => pending.push(*value),
                    Expr::Block { tail, .. } => pending.extend(*tail),
                    Expr::Record { fields, spread, .. } => {
                        pending.extend(self.body.lists[*fields].iter().map(|(_, value)| *value));
                        pending.extend(*spread);
                    }
                    Expr::Call { args, .. } => {
                        pending.extend(self.body.lists[*args].iter().copied())
                    }
                    Expr::Ref { expr, .. } | Expr::Field { expr, .. } | Expr::Cast { expr, .. } => {
                        pending.push(*expr)
                    }
                    Expr::Index { base, index } => pending.extend([*base, *index]),
                    Expr::Binary { lhs, rhs, .. } => pending.extend([*lhs, *rhs]),
                    Expr::Unary { operand, .. } => pending.push(*operand),
                    _ => {}
                }
            }
        }
    }

    /// Qualifies referenced constants using the same rules as their uses.
    /// The active path prevents cycles from recursing during qualification;
    /// normal constant evaluation remains responsible for cycle diagnostics.
    fn promotable_in(
        &self,
        body: &flux_hir::Body,
        types: &InferenceResult,
        expr: ExprId,
        active: &mut Vec<ConstId>,
    ) -> Option<crate::eval::Value> {
        use crate::eval::Value;
        // A written annotation relates the value's own regions.
        if types.expr_regions.get(expr).is_some() || types.const_arg_regions.get(expr).is_some() {
            return None;
        }
        let ty = types.expr_types.get(expr).copied().unwrap_or(Ty::ERROR);
        if types.reified.get(expr).is_some() {
            if matches!(body.exprs[expr], Expr::Closure { .. })
                && let TyKind::Closure(_, args) = ty.kind()
                && flux_ty::ClosureArgs::split(args).upvars == Ty::UNIT
            {
                return self.closure_pointer(ty).map(Value::Function);
            }
            if matches!(
                body.exprs[expr],
                Expr::Path(Res::Function(_) | Res::Assoc { .. })
            ) && let TyKind::FnDef(def) = ty.kind()
                && self.typed.sigs.regions.fns.get(def.function).is_some()
            {
                // Reification stores the address, even when the item's impl
                // declares lifetimes. Check the instantiated pointer separately.
                return Some(Value::Function(flux_ty::Instance {
                    function: def.function,
                    args: def.args,
                }));
            }
            return None;
        }
        // Array-to-slice coercion retains the same promoted allocation.
        // Other coercions may change the value's representation or call code.
        if let Some(&target) = types.unsizes.get(expr) {
            let array_slice = match (ty.kind(), target.kind()) {
                (TyKind::Ref(Mutability::Not, from), TyKind::Ref(Mutability::Not, to)) => {
                    matches!((from.kind(), to.kind()), (TyKind::Array(a, _), TyKind::Slice(b)) if a == b)
                }
                _ => false,
            };
            if !array_slice {
                return None;
            }
        }
        // Qualify the active value recursively: another enum variant's
        // payload does not run a destructor or expose interior mutability.
        // An explicit destructor or an interior-mutable root still forbids it.
        if !self.promotion_root_is_dropless_and_immutable(ty) {
            return None;
        }
        match &body.exprs[expr] {
            // An explicit cast can reify an item to exactly the same pointer
            // type as an implicit coercion. Keep the item's instance and
            // check its signature in check_promoted_functions.
            Expr::Cast { expr: inner, .. }
                if matches!(ty.kind(), TyKind::FnPtr(_))
                    && types.reified.get(*inner) == Some(&ty) =>
            {
                self.promotable_in(body, types, *inner, active)
            }
            // A function item is a zero-sized value. Its type, not its
            // storage, names the function selected by a callable coercion.
            Expr::Path(Res::Function(_)) if matches!(ty.kind(), TyKind::FnDef(def) if def.args.is_empty()) => {
                Some(Value::unit())
            }
            Expr::Path(res @ (Res::Const(_) | Res::Assoc { .. })) => {
                let instance = types.consts.get(expr).copied().or(match res {
                    Res::Const(konst) => Some(flux_ty::ConstInstance {
                        konst: *konst,
                        args: &[],
                    }),
                    _ => None,
                })?;
                if !instance.args.is_empty() {
                    return None;
                }
                self.promotable_named_const(instance.konst, active)
            }
            Expr::Block {
                stmts,
                tail: Some(tail),
                ..
            } if body.lists[*stmts].is_empty() => self.promotable_in(body, types, *tail, active),
            Expr::Field { expr: base, .. }
                if types.field_derefs.get(expr).copied().unwrap_or(0) == 0 =>
            {
                let value = self.promotable_in(body, types, *base, active)?;
                let field = types.field_indices.get(expr).copied()? as usize;
                match value {
                    Value::Aggregate(fields) | Value::Variant { fields, .. } => {
                        fields.get(field).cloned()
                    }
                    _ => None,
                }
            }
            Expr::Index { base, index }
                if matches!(
                    types.expr_types.get(*base).map(|ty| ty.kind()),
                    Some(TyKind::Array(..))
                ) && types.overloads.get(expr).is_none() =>
            {
                let Value::Aggregate(fields) = self.promotable_in(body, types, *base, active)?
                else {
                    return None;
                };
                let Value::Int { bits, .. } = self.promotable_in(body, types, *index, active)?
                else {
                    return None;
                };
                fields.get(usize::try_from(bits).ok()?).cloned()
            }
            Expr::Path(Res::Variant(strukt, index))
                if !matches!(ty.kind(), TyKind::FnDef(_))
                    && self.items.structs[*strukt]
                        .variant(*index)
                        .fields
                        .is_empty() =>
            {
                Some(Value::Variant {
                    strukt: *strukt,
                    index: *index,
                    fields: Default::default(),
                })
            }
            Expr::Path(Res::Struct(strukt))
                if self.items.structs[*strukt].variant(0).fields.is_empty() =>
            {
                Some(Value::unit())
            }
            Expr::Call { callee, args } => {
                let (strukt, index) = match body.exprs[*callee] {
                    Expr::Path(Res::Struct(id)) => (id, 0),
                    Expr::Path(Res::Variant(id, index)) => (id, index),
                    Expr::Path(Res::Function(_) | Res::Assoc { .. }) => {
                        let function = types.calls.get(*callee)?.function;
                        if self
                            .items
                            .lang_fns
                            .get(&Symbol::intern("raw_waker_vtable_new"))
                            != Some(&function)
                        {
                            return None;
                        }
                        // This core constructor only stores four function pointers.
                        // General const calls retain their existing promotion boundary.
                        let TyKind::Adt(adt, _) = ty.kind() else {
                            return None;
                        };
                        (adt.strukt, 0)
                    }
                    _ => return None,
                };
                let fields = body.lists[*args]
                    .iter()
                    .map(|&arg| self.promotable_in(body, types, arg, active))
                    .collect::<Option<Vec<_>>>()?;
                Some(self.promoted_aggregate(strukt, index, fields))
            }
            Expr::Record {
                target,
                fields,
                spread,
            } => {
                let (strukt, variant) = record_variant(*target, ty)?;
                if self.items.structs[strukt].is_union {
                    return None;
                }
                let count = self.items.structs[strukt].variant(variant).fields.len();
                let mut values = if let Some(base) = spread {
                    match self.promotable_in(body, types, *base, active)? {
                        Value::Aggregate(fields) | Value::Variant { fields, .. } => {
                            fields.iter().cloned().map(Some).collect()
                        }
                        _ => return None,
                    }
                } else {
                    vec![None; count]
                };
                for &(name, value) in &body.lists[*fields] {
                    let index = self.struct_field(strukt, variant, name) as usize;
                    values[index] = Some(self.promotable_in(body, types, value, active)?);
                }
                Some(self.promoted_aggregate(
                    strukt,
                    variant,
                    values.into_iter().collect::<Option<Vec<_>>>()?,
                ))
            }
            Expr::Ref {
                mutable: false,
                expr: inner,
            } => {
                if let Some((id, path)) =
                    self.promotable_const_projection(body, types, *inner, active)
                {
                    return Some(if path.is_empty() {
                        Value::Static(id)
                    } else {
                        Value::StaticPart {
                            id,
                            path: path.into(),
                        }
                    });
                }
                Some(Value::Ref(std::sync::Arc::new(
                    self.promotable_in(body, types, *inner, active)?,
                )))
            }
            Expr::Literal(Literal::Float { text, .. }) => match self.promoted_float(*text, ty) {
                Constant::Float { bits, ty } => Some(Value::Float { bits, ty }),
                _ => unreachable!("float literal constant"),
            },
            Expr::Literal(Literal::Int { value, .. }) => Some(Value::Int {
                bits: Constant::int(*value as i128, ty.as_int()?).int_bits()?,
                ty: ty.as_int()?,
            }),
            Expr::Literal(Literal::Bool(b)) => Some(Value::Bool(*b)),
            Expr::Literal(Literal::Char(c)) => Some(Value::Int {
                bits: u128::from(*c),
                ty: IntTy::U32,
            }),
            Expr::Literal(literal @ (Literal::Str(_) | Literal::ByteStr(_))) => {
                Some(Value::Ref(std::sync::Arc::new(text_value(literal)?)))
            }
            Expr::Binary { op, lhs, rhs } if types.overloads.get(expr).is_none() => {
                // What would panic is left to run where it is written.
                let op = match op {
                    BinaryOp::Arith(op) => arithmetic_binop(*op),
                    BinaryOp::Cmp(op) => comparison_binop(*op),
                    BinaryOp::Logic(_) | BinaryOp::Assign(_) => return None,
                };
                let left = self.promotable_in(body, types, *lhs, active)?;
                let right = self.promotable_in(body, types, *rhs, active)?;
                let scalars = match (&left, &right) {
                    (Value::Float { ty: a, .. }, Value::Float { ty: b, .. }) => a == b,
                    (Value::Int { .. }, Value::Int { .. }) | (Value::Bool(_), Value::Bool(_)) => {
                        true
                    }
                    _ => false,
                };
                scalars
                    .then(|| crate::eval::binary(op, &left, &right).ok())
                    .flatten()
            }
            Expr::Cast { expr: inner, .. } => {
                let value = self.promotable_in(body, types, *inner, active)?;
                let bits = match value {
                    Value::Float { .. } | Value::Int { .. } | Value::Bool(_)
                        if let Some(value) = crate::eval::float_cast(&value, ty) =>
                    {
                        return Some(value);
                    }
                    Value::Int { bits, ty } => crate::eval::sign_extend(bits, ty) as u128,
                    Value::Bool(value) => u128::from(value),
                    _ => return None,
                };
                let ty = ty.scalar_int()?;
                Some(Value::Int {
                    bits: crate::eval::truncate(bits, ty),
                    ty,
                })
            }
            Expr::Unary {
                op: UnaryOp::Neg,
                operand,
            } => match &body.exprs[*operand] {
                Expr::Literal(Literal::Float { text, .. }) => {
                    match self.promoted_float(*text, ty) {
                        Constant::Float { bits, ty } => Some(Value::Float {
                            bits: bits ^ (1u64 << (ty.bits() - 1)),
                            ty,
                        }),
                        _ => unreachable!("float literal constant"),
                    }
                }
                Expr::Literal(Literal::Int { value, .. }) => {
                    let int = ty.as_int()?;
                    Some(Value::Int {
                        bits: Constant::int((*value as i128).wrapping_neg(), int).int_bits()?,
                        ty: int,
                    })
                }
                _ if types.overloads.get(expr).is_some() => None,
                _ => match self.promotable_in(body, types, *operand, active)? {
                    Value::Float { bits, ty } => Some(Value::Float {
                        bits: bits ^ (1u64 << (ty.bits() - 1)),
                        ty,
                    }),
                    value @ Value::Int { ty, .. } => {
                        let zero = Value::Int { bits: 0, ty };
                        crate::eval::binary(BinOp::Sub, &zero, &value).ok()
                    }
                    _ => None,
                },
            },
            Expr::Unary {
                op: UnaryOp::Not,
                operand,
            } if types.overloads.get(expr).is_none() => {
                match self.promotable_in(body, types, *operand, active)? {
                    Value::Bool(value) => Some(Value::Bool(!value)),
                    Value::Int { bits, ty } => Some(Value::Int {
                        bits: crate::eval::truncate(!bits, ty),
                        ty,
                    }),
                    _ => None,
                }
            }
            Expr::Repeat { value, .. } => {
                ty.array_len()?;
                // Even a zero repeat evaluates its operand, so it must pass
                // the same pure-value qualification instead of discarding
                // effects or destructors.
                self.promotable_in(body, types, *value, active)?
                    .repeated(ty)
            }
            Expr::Closure {
                is_async: false, ..
            } if matches!(ty.kind(), TyKind::Closure(..))
                && types
                    .closures
                    .get(expr)
                    .is_some_and(|closure| closure.captures.is_empty()) =>
            {
                // Construction has no effects or borrowed environment. The
                // closure body still runs only when the promoted value is called.
                Some(Value::Aggregate(Default::default()))
            }
            Expr::Tuple(fields) | Expr::Array(fields) => {
                let values: Option<Vec<Value>> = body.lists[*fields]
                    .iter()
                    .map(|&f| self.promotable_in(body, types, f, active))
                    .collect();
                Some(Value::Aggregate(values?.into()))
            }
            _ => None,
        }
    }

    fn promotable_named_const(
        &self,
        id: ConstId,
        active: &mut Vec<ConstId>,
    ) -> Option<crate::eval::Value> {
        if active.len() >= 128 || active.contains(&id) {
            return None;
        }
        active.push(id);
        let value = match (self.hir.const_body(id), self.typed.consts.get(id)) {
            (Some((body, _)), Some(types)) => self.promotable_in(body, types, body.root, active),
            _ => self.promotable_imported_const(id, active),
        };
        active.pop();
        value
    }

    /// A decoded constant's evaluated value alone cannot qualify it for
    /// promotion. Require a straight-line initializer of literal construction
    /// and previously qualified constant operands.
    fn promotable_imported_const(
        &self,
        id: ConstId,
        active: &mut Vec<ConstId>,
    ) -> Option<crate::eval::Value> {
        let imported = self.imported?;
        let body = imported.konst(id)?;
        let operand_ty = |operand: &Operand| match operand {
            Operand::Copy(place) | Operand::Move(place) => body.locals[place.local].ty,
            Operand::Const(constant) => constant.ty(),
        };
        let mut pure_operand = |operand: &Operand| match operand {
            Operand::Copy(place) | Operand::Move(place) => place.projection.is_empty(),
            Operand::Const(Constant::Item { id, args: [], .. }) => {
                self.promotable_named_const(*id, active).is_some()
            }
            Operand::Const(constant) => matches!(
                constant,
                Constant::Float { .. }
                    | Constant::Int { .. }
                    | Constant::Bool(_)
                    | Constant::Char(_)
                    | Constant::Unit
                    | Constant::CStr(_)
                    | Constant::Promoted { .. }
            ),
        };
        let mut block = Body::entry();
        // A linear chain cannot visit more blocks than the body contains.
        for _ in 0..body.blocks.len() {
            let data = body.blocks.get(block)?;
            for statement in &data.statements {
                let pure = match &statement.kind {
                    StatementKind::Assign(place, value) if place.projection.is_empty() => {
                        match value {
                            Rvalue::Use(operand) => pure_operand(operand),
                            Rvalue::Cast(operand, target)
                                if operand_ty(operand).as_int().is_some()
                                    && target.as_int().is_some() =>
                            {
                                pure_operand(operand)
                            }
                            Rvalue::Aggregate(
                                AggregateKind::Tuple
                                | AggregateKind::Array(_)
                                | AggregateKind::Struct(_)
                                | AggregateKind::Variant(_, _),
                                operands,
                            ) => operands.iter().all(&mut pure_operand),
                            _ => false,
                        }
                    }
                    StatementKind::StorageDead(_) => true,
                    _ => false,
                };
                if !pure {
                    return None;
                }
            }
            match data.terminator.kind {
                TerminatorKind::Goto(next) => block = next,
                TerminatorKind::Return => {
                    let sigs = &self.typed.sigs;
                    let value = imported
                        .mir()
                        .const_values
                        .get_checked(id, &[], self.items, sigs)
                        .ok()??;
                    let ty = *sigs.consts.get(id)?;
                    return self
                        .promotion_payload_is_immutable_and_dropless(ty, value)
                        .then(|| value.clone());
                }
                _ => return None,
            }
        }
        None
    }

    fn promotion_root_is_dropless_and_immutable(&self, ty: Ty) -> bool {
        let TyKind::Adt(adt, _) = ty.kind() else {
            return true;
        };
        flux_solve::traits::drop_impl(self.items, &self.typed.sigs, adt.strukt).is_none()
            && !["cell", "ref_cell", "unsafe_cell"]
                .iter()
                .any(|lang| flux_solve::is_lang_struct(self.items, adt.strukt, lang))
    }

    fn promotion_payload_is_immutable_and_dropless(
        &self,
        ty: Ty,
        value: &crate::eval::Value,
    ) -> bool {
        use crate::eval::Value;
        use flux_solve::traits::{has_interior_mutability, needs_drop};

        let sigs = &self.typed.sigs;
        let ty = flux_solve::traits::normalize(self.items, sigs, &[], ty);
        if ty.has_params() || ty.has_aliases() || ty.has_error() {
            return false;
        }
        if !needs_drop(self.items, sigs, &[], ty) && !has_interior_mutability(self.items, sigs, ty)
        {
            return true;
        }
        if !self.promotion_root_is_dropless_and_immutable(ty) {
            return false;
        }
        let (types, values) = match (ty.kind(), value) {
            (
                TyKind::Adt(adt, _),
                Value::Variant {
                    strukt,
                    index,
                    fields,
                },
            ) if adt.strukt == *strukt => (flux_solve::variant_fields(sigs, ty, *index), fields),
            (TyKind::Array(element, _), Value::Aggregate(fields)) => {
                return fields
                    .iter()
                    .all(|field| self.promotion_payload_is_immutable_and_dropless(element, field));
            }
            (_, Value::Aggregate(fields)) => (flux_solve::fields(sigs, ty), fields),
            _ => return false,
        };
        types.is_some_and(|types| {
            types.len() == values.len()
                && types
                    .iter()
                    .zip(values.iter())
                    .all(|(&ty, value)| self.promotion_payload_is_immutable_and_dropless(ty, value))
        })
    }

    /// A shared borrow of a named constant retains its whole allocation,
    /// including root alignment and field offsets, rather than copying only
    /// the borrowed field into a new allocation.
    fn promotable_const_projection(
        &self,
        body: &flux_hir::Body,
        types: &InferenceResult,
        expr: ExprId,
        active: &mut Vec<ConstId>,
    ) -> Option<(ConstId, Vec<crate::eval::StaticProjection>)> {
        use crate::eval::{StaticProjection, Value};
        match &body.exprs[expr] {
            Expr::Path(Res::Static(id)) if !self.items.consts[*id].is_static_mut() => {
                Some((*id, Vec::new()))
            }
            Expr::Path(res @ (Res::Const(_) | Res::Assoc { .. })) => {
                let constant = types.consts.get(expr).copied().or(match res {
                    Res::Const(konst) => Some(flux_ty::ConstInstance {
                        konst: *konst,
                        args: &[],
                    }),
                    _ => None,
                })?;
                let ty = types.expr_types.get(expr).copied()?;
                if !constant.args.is_empty()
                    || ((self.needs_drop(ty)
                        || flux_solve::traits::has_interior_mutability(
                            self.items,
                            &self.typed.sigs,
                            ty,
                        ))
                        && self.promotable_in(body, types, expr, active).is_none())
                {
                    return None;
                }
                Some((constant.konst, Vec::new()))
            }
            Expr::Field { expr: base, .. }
                if types.field_derefs.get(expr).copied().unwrap_or(0) == 0 =>
            {
                let (id, mut path) =
                    self.promotable_const_projection(body, types, *base, active)?;
                path.push(StaticProjection::Field(
                    types.field_indices.get(expr).copied()?,
                ));
                Some((id, path))
            }
            Expr::Index { base, index } if types.overloads.get(expr).is_none() => {
                let TyKind::Array(_, length) = types.expr_types.get(*base)?.kind() else {
                    return None;
                };
                let Value::Int { bits, .. } = self.promotable_in(body, types, *index, active)?
                else {
                    return None;
                };
                let index = u64::try_from(bits).ok()?;
                if index >= length.as_usize()? {
                    return None;
                }
                let (id, mut path) =
                    self.promotable_const_projection(body, types, *base, active)?;
                path.push(StaticProjection::Index(index));
                Some((id, path))
            }
            _ => None,
        }
    }

    fn promoted_float(&self, text: Symbol, ty: Ty) -> Constant {
        let ty = ty.as_float().expect("typed float literal");
        let bits = match ty {
            flux_ty::FloatTy::F32 => u64::from(
                text.as_str()
                    .parse::<f32>()
                    .expect("validated float")
                    .to_bits(),
            ),
            flux_ty::FloatTy::F64 => text
                .as_str()
                .parse::<f64>()
                .expect("validated float")
                .to_bits(),
        };
        Constant::Float { bits, ty }
    }

    /// Constructor identity and declaration field order are retained in the
    /// promoted allocation, including enum payloads and their discriminant.
    fn promoted_aggregate(
        &self,
        strukt: StructId,
        index: u32,
        fields: Vec<crate::eval::Value>,
    ) -> crate::eval::Value {
        if self.items.structs[strukt].is_enum() {
            crate::eval::Value::Variant {
                strukt,
                index,
                fields: fields.into(),
            }
        } else {
            crate::eval::Value::Aggregate(fields.into())
        }
    }

    /// Evaluates `expr` and stores its value in `dest`, reborrowing it if
    /// type checking said so.
    fn lower_reborrowed(&mut self, expr: ExprId, dest: &Place) {
        let Some(&mutability) = self.types.reborrows.get(expr) else {
            return self.lower_value(expr, dest);
        };
        // `&**r` for a deref coercion.
        let derefs = self.types.deref_coercions.get(expr).copied().unwrap_or(1);
        let overloads = self
            .types
            .coercion_derefs
            .get(expr)
            .cloned()
            .unwrap_or_default();
        // A projection can be borrowed directly even when its base needs a
        // temporary. Reading the projection first would move the reference
        // out of that temporary, which is illegal for an indexed array.
        let place = if is_place(self.body, self.types, expr)
            || matches!(
                self.body.exprs[expr],
                Expr::Field { .. } | Expr::Index { .. }
            ) {
            self.lower_place_deref(expr, derefs, &overloads)
        } else {
            let temp = self.temp(self.expr_ty(expr));
            self.lower_value(expr, &temp.into());
            let range = self.range(expr);
            let mut place = Place::from(temp);
            for step in 0..derefs {
                place = match overloads.iter().find(|o| o.step == step) {
                    Some(o) => self.overloaded_deref(place, *o, range),
                    None => {
                        let ty = self.place_ty(&place);
                        place.deref_of(ty)
                    }
                };
            }
            place
        };
        let rvalue = Rvalue::Ref {
            raw: false,
            mutability,
            place,
            two_phase: mutability == Mutability::Mut
                && self.call_arguments.contains(&expr)
                && !matches!(self.body.exprs[expr], Expr::Ref { mutable: true, .. }),
        };
        // A block's is its value's, where rustc reports it.
        let mut at = expr;
        while let Expr::Block {
            tail: Some(tail), ..
        } = self.body.exprs[at]
        {
            at = tail;
        }
        self.assign(dest, rvalue, self.range(at));
    }

    /// The constant path `expr`, resolved as `res`, names: with its
    /// owner's generic arguments if it has any.
    fn const_of(&self, expr: ExprId, res: Res) -> Option<flux_ty::ConstInstance> {
        if let Some(&c) = self.types.consts.get(expr) {
            return Some(c);
        }
        match res {
            Res::Const(konst) => Some(flux_ty::ConstInstance { konst, args: &[] }),
            _ => None,
        }
    }

    fn inline_parameters(&self) -> usize {
        let owner = match self.item {
            Item::Function(function, _) => ClosureOwner::Function(function),
            Item::Const(constant) => ClosureOwner::Const(constant),
            Item::Closure(owner, _, _) => owner,
        };
        crate::inline_consts::parameters(self.items, owner)
    }

    /// Registers a closed inline constant for evaluation in each instance.
    fn closed_inline_constant(&mut self, expr: ExprId) -> Option<Operand> {
        if self.body.const_blocks.get(expr).is_none() || self.inline_root == Some(expr) {
            return None;
        }
        self.register_inline_constant(expr, self.inline_parameters())
    }

    fn register_inline_constant(&mut self, expr: ExprId, parameters: usize) -> Option<Operand> {
        let ty = self.own_ty(expr);
        let sig = flux_ty::FnSig {
            params: Box::default(),
            ret: ty,
        };
        let mut constant = build_body(
            self.hir,
            self.typed,
            self.body,
            self.source_map,
            self.types,
            &sig,
            self.item,
            self.imported,
            Some(expr),
        );
        // A promoted borrow's operand is the function's own arithmetic.
        constant.inherits_overflow_checks = !matches!(self.body.exprs[expr], Expr::Ref { .. });
        if !crate::inline_consts::closed(&constant, parameters)
            || !crate::inline_consts::borrowed_storage_supported(self.items, &self.typed.sigs, ty)
        {
            return None;
        }
        let index = self.inline_constants.len() as u32;
        self.inline_constants.push(constant);
        Some(Operand::Const(Constant::Inline { index, ty }))
    }

    /// Evaluates `expr` and stores its value in `dest`.
    fn lower_value(&mut self, expr: ExprId, dest: &Place) {
        self.value_depth += 1;
        match self.types.expr_regions.get(expr) {
            Some(regions) => self.lower_annotated(expr, regions, dest),
            None => self.lower_value_as_is(expr, dest),
        }
        self.value_depth -= 1;
    }

    /// A constructor whose path writes lifetimes, `S::<'a> { .. }`: built
    /// in a temporary whose type is exactly the written one, as rustc's
    /// user type annotation has it, then moved into `dest`, which may
    /// be a subtype.
    fn lower_annotated(
        &mut self,
        expr: ExprId,
        regions: &[flux_ty::regions::Region],
        dest: &Place,
    ) {
        let range = self.range(expr);
        if self.const_closure.is_some()
            && regions
                .iter()
                .any(|r| matches!(r, flux_ty::regions::Region::Param(_)))
        {
            self.errors.push(flux_hir::Diagnostic::new(
                range,
                "named lifetime arguments in constant closures are not supported yet",
            ));
            return self.lower_value_as_is(expr, dest);
        }
        let ty = self.own_ty(expr);
        let value = self.temp(ty);
        self.lower_value_as_is(expr, &value.into());
        let annotation = self.locals.alloc(LocalDecl {
            ty,
            kind: LocalKind::Temp,
        });
        self.region_annotations
            .push((annotation, regions.into(), range));
        self.region_relations.push((
            value.into(),
            annotation.into(),
            flux_ty::regions::Variance::Invariant,
            range,
        ));
        let value = self.read(value.into());
        self.assign(dest, Rvalue::Use(value), range);
    }

    fn lower_value_as_is(&mut self, expr: ExprId, dest: &Place) {
        let range = self.range(expr);
        if let Some(rows) = self.types.const_arg_regions.get(expr) {
            if let Some(konst) = self.const_closure {
                let names = self.items.consts[konst]
                    .owner
                    .and_then(flux_hir::Owner::as_impl)
                    .and_then(|owner| self.typed.sigs.regions.impls.get(owner))
                    .map_or(0, |regions| regions.names.len());
                if rows.iter().any(|(_, row)| {
                    row.iter().any(|region| {
                        matches!(region, flux_ty::regions::Region::Param(index) if *index as usize >= names)
                    })
                }) {
                    self.errors.push(flux_hir::Diagnostic::new(
                        range,
                        "named lifetime arguments in constant closures are not supported yet",
                    ));
                }
            }
            let instance = self.types.consts[expr];
            let ty = self.own_ty(expr);
            let local = self.temp(ty);
            self.operand_type_args.insert(local, rows.clone());
            self.assign(
                &local.into(),
                Rvalue::Use(Operand::Const(Constant::Item {
                    id: instance.konst,
                    args: instance.args,
                    ty,
                })),
                range,
            );
            let operand = self.read(local.into());
            self.assign(dest, Rvalue::Use(operand), range);
            return;
        }
        let body = self.body;
        match &body.exprs[expr] {
            Expr::Pin(inner) => {
                self.extending = self.extended_refs.contains(&expr);
                let place = self.lower_place(*inner);
                self.extending = false;
                let reference =
                    self.temp(Ty::new(TyKind::Ref(Mutability::Mut, self.place_ty(&place))));
                self.assign(
                    &reference.into(),
                    Rvalue::Ref {
                        raw: false,
                        mutability: Mutability::Mut,
                        place,
                        two_phase: false,
                    },
                    range,
                );
                let pointer = self.read(reference.into());
                let TyKind::Adt(pin, _) = self.own_ty(expr).kind() else {
                    return;
                };
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Struct(pin.strukt), vec![pointer]),
                    range,
                );
            }
            Expr::OffsetOf { .. } => {
                if let Some((ty, fields)) = self.types.offsets.get(expr) {
                    self.assign(dest, Rvalue::OffsetOf(*ty, fields.clone()), range);
                }
            }
            Expr::InlineAsm(asm) => {
                let mut places = Vec::new();
                let mut inputs = Vec::new();
                let mut tys = Vec::new();
                for (index, (&operand, register)) in body.lists[asm.operands]
                    .iter()
                    .zip(asm.registers.iter())
                    .enumerate()
                {
                    if register.input_only() {
                        let input = match register {
                            flux_hir::AsmRegister::Const if asm.options.naked => {
                                let Item::Function(function, _) = self.item else {
                                    unreachable!("naked assembly is in a function body");
                                };
                                let parameters = crate::inline_consts::parameters(
                                    self.items,
                                    ClosureOwner::Function(function),
                                );
                                self.register_inline_constant(operand, parameters)
                                    .unwrap_or_else(|| self.lower_operand(operand))
                            }
                            flux_hir::AsmRegister::Const => self
                                .closed_inline_constant(operand)
                                .unwrap_or_else(|| self.lower_operand(operand)),
                            flux_hir::AsmRegister::Sym => {
                                let ty = self.own_ty(operand);
                                Operand::Const(match (&body.exprs[operand], ty.kind()) {
                                    (Expr::Path(Res::Static(id)), _) => Constant::Static {
                                        id: *id,
                                        ty: Ty::raw_ptr(Mutability::Not, ty),
                                    },
                                    (_, TyKind::FnDef(def)) => Constant::Fn {
                                        function: def.function,
                                        args: def.args,
                                        ty: Ty::new(TyKind::FnPtr(def.sig)),
                                    },
                                    _ => unreachable!("naked assembly symbols were type checked"),
                                })
                            }
                            _ => self.lower_operand(operand),
                        };
                        if *register == flux_hir::AsmRegister::Const
                            && !matches!(
                                input,
                                Operand::Const(
                                    Constant::Int { .. }
                                        | Constant::Item { .. }
                                        | Constant::Inline { .. }
                                        | Constant::TyConst { .. }
                                )
                            )
                        {
                            self.errors.push(flux_hir::Diagnostic::new(
                                self.range(operand),
                                "expected an integer constant for assembly operand",
                            ));
                        }
                        inputs.push(input);
                        continue;
                    }
                    let output = asm
                        .outputs
                        .iter()
                        .find(|(i, _)| *i as usize == index)
                        .map(|(_, expr)| *expr);
                    let separate_input = output.filter(|_| !register.output_only()).map(|_| {
                        let input = self.lower_operand(operand);
                        let snapshot = self.temp(self.own_ty(operand));
                        // Output-place evaluation may change the input's source.
                        self.assign(&snapshot.into(), Rvalue::Use(input), range);
                        self.read(snapshot.into())
                    });
                    let place = match output {
                        Some(None) => self.temp(self.own_ty(operand)).into(),
                        Some(Some(output)) => self.lower_place(output),
                        None => self.lower_place(operand),
                    };
                    let ty = self.place_ty(&place);
                    let snapshot = self.temp(ty);
                    let input = if register.output_only() {
                        self.asm_output_seed(ty, range)
                    } else {
                        if let Some(input) = separate_input {
                            input
                        } else {
                            Operand::Copy(place.clone())
                        }
                    };
                    self.assign(&snapshot.into(), Rvalue::Use(input), range);
                    places.push(place);
                    inputs.push(self.read(snapshot.into()));
                    tys.push(ty);
                }
                let result = self.temp(Ty::tuple(&tys));
                self.assign(
                    &result.into(),
                    Rvalue::InlineAsm {
                        template: asm.template.clone(),
                        registers: asm.registers.clone(),
                        options: asm.options,
                        inputs,
                    },
                    range,
                );
                for (i, place) in places.iter().enumerate() {
                    let value = Place::from(result).field(i as u32);
                    self.assign(place, Rvalue::Use(self.read(value)), range);
                }
                if asm.options.noreturn {
                    self.terminate(TerminatorKind::Unreachable, range);
                } else {
                    self.assign_unit(dest, range);
                }
            }
            Expr::Path(Res::Const(_) | Res::ConstParam(_)) => {
                let operand = self.direct_operand(expr);
                self.assign(dest, Rvalue::Use(operand), range);
            }
            Expr::Path(Res::Assoc { .. }) if self.types.associated_variants.get(expr).is_some() => {
                let &(strukt, variant) = &self.types.associated_variants[expr];
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Variant(strukt, variant), Vec::new()),
                    range,
                );
            }
            Expr::Path(Res::Assoc { .. }) if self.types.consts.get(expr).is_some() => {
                let operand = self.direct_operand(expr);
                self.assign(dest, Rvalue::Use(operand), range);
            }
            // A function item has no value but its type, a tuple
            // struct's or variant's constructor too.
            Expr::Path(
                Res::Function(_) | Res::Assoc { .. } | Res::Struct(_) | Res::Variant(..),
            ) if matches!(self.own_ty(expr).kind(), TyKind::FnDef(_)) => {
                let item = Constant::FnItem(self.own_ty(expr));
                self.assign(dest, Rvalue::Use(Operand::Const(item)), range);
            }
            Expr::Missing | Expr::Path(Res::Function(_) | Res::Assoc { .. } | Res::Err) => {
                self.bug("a missing or unresolved expression", range);
            }
            Expr::Literal(_) => {
                let operand = self.direct_operand(expr);
                self.assign(dest, Rvalue::Use(operand), range);
            }
            Expr::Tuple(fields) => {
                let operands = self.body.lists[*fields]
                    .iter()
                    .map(|&f| self.lower_operand(f))
                    .collect();
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Tuple, operands),
                    range,
                );
            }
            Expr::Path(Res::Struct(strukt)) => {
                // Only unit structs type-check as values.
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Struct(*strukt), Vec::new()),
                    range,
                );
            }
            Expr::Path(Res::Variant(strukt, variant)) => {
                // Only unit variants type-check as values.
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Variant(*strukt, *variant), Vec::new()),
                    range,
                );
            }
            Expr::Let { .. } => {
                // Only in conditions, which lower them as branches.
                self.bug("`let` outside a condition", range);
            }
            Expr::Match { scrutinee, arms } => {
                self.lower_match(*scrutinee, &self.body.lists[*arms], dest, range);
            }
            Expr::Closure { .. } => self.lower_closure(expr, dest, range),
            Expr::Path(Res::Local(binding))
                if self.binding_locals.get(*binding).is_none()
                    && self.guard_places.get(*binding).is_none()
                    && self.upvar_place(expr).is_none() =>
            {
                self.bug("a local neither declared nor captured", range);
            }
            Expr::Path(Res::Local(binding))
                if let Some(place) = self.guard_places.get(*binding).cloned()
                    && matches!(self.read(place), Operand::Move(_)) =>
            {
                let name = body.bindings[*binding].name;
                self.errors.push(flux_hir::Diagnostic::new(
                    range,
                    format!("cannot move out of `{name}` in pattern guard"),
                ));
                // Moves nothing, as in rustc, so later uses are not errors
                // too; the program does not compile.
                let place = self.lower_place(expr);
                self.assign(dest, Rvalue::Use(Operand::Copy(place)), range);
            }
            // Reads of places, including fields of values that are not
            // places: `make().x`.
            Expr::Path(Res::Local(_) | Res::Static(_))
            | Expr::Field { .. }
            | Expr::Index { .. }
            | Expr::Unary {
                op: UnaryOp::Deref, ..
            } => {
                let place = self.lower_place(expr);
                let operand = self.read(place);
                self.assign(dest, Rvalue::Use(operand), range);
            }
            Expr::Ref {
                mutable,
                expr: inner,
            } => {
                // Only a literal empty array may be mutably promoted here.
                // It has no elements to mutate or drop, even for generic T
                // or T: Drop. Other zero-sized values (including [(); 1])
                // still need ordinary exclusive loans and local storage.
                let promoted = if *mutable {
                    match &body.exprs[*inner] {
                        Expr::Array(fields) if body.lists[*fields].is_empty() => {
                            Some(crate::eval::Value::Aggregate(Default::default()))
                        }
                        _ => None,
                    }
                } else if self
                    .promotable_const_projection(body, self.types, *inner, &mut Vec::new())
                    .is_some()
                {
                    // The place path below preserves a named constant's
                    // whole allocation. Promoting only its field value here
                    // would discard the root's alignment and field offset.
                    None
                } else {
                    self.promotable(*inner)
                };
                // A promoted value lives forever, as rustc's does.
                if let Some(value) = promoted {
                    self.check_promoted_functions(*inner);
                    let index = self.promoted.len() as u32;
                    self.promoted.push(value);
                    let ty = self.own_ty(expr);
                    let constant = Constant::Promoted { index, ty };
                    self.assign(dest, Rvalue::Use(Operand::Const(constant)), range);
                    return;
                }
                // Inline constants and aggregate fields can require
                // evaluation in this instance before promotion.
                if !*mutable
                    && !self.const_initializer
                    && (body.const_blocks.get(*inner).is_some()
                        || matches!(
                            body.exprs[*inner],
                            Expr::Array(_)
                                | Expr::Repeat { .. }
                                | Expr::Record { .. }
                                | Expr::Tuple(_)
                                | Expr::Call { .. }
                                | Expr::Binary { .. }
                                | Expr::Unary { .. }
                                | Expr::Cast { .. }
                                | Expr::Block { .. }
                                | Expr::Path(Res::ConstParam(_))
                        ))
                    && self.const_temporary(*inner, false)
                    && let Some(constant) =
                        self.register_inline_constant(expr, self.inline_parameters())
                {
                    self.assign(dest, Rvalue::Use(constant), range);
                    return;
                }
                // A record of already promotable values can still require
                // per-instance evaluation for function and constant addresses.
                if !*mutable
                    && !self.const_initializer
                    && let Item::Function(function, _) = self.item
                    && let Expr::Record { fields, spread: None, .. } = body.exprs[*inner]
                    && let parameters = crate::inline_consts::parameters(
                        self.items,
                        ClosureOwner::Function(function),
                    )
                    && parameters != 0
                    && !self.needs_drop(self.own_ty(*inner))
                    && body.lists[fields].iter().all(|&(_, field)| {
                        self.promotable(field).is_some()
                            || match body.exprs[field] {
                                Expr::Ref { mutable: false, expr } => {
                                    matches!(body.exprs[expr], Expr::Path(res) if self.const_of(expr, res).is_some())
                                        && self.const_temporary(expr, false)
                                }
                                Expr::Path(res) => (self.types.reified.get(field).is_some()
                                    && matches!(self.own_ty(field).kind(), TyKind::FnDef(_)))
                                    || (self.const_of(field, res).is_some()
                                        && self.const_temporary(field, false)),
                                _ => false,
                            }
                    })
                    && let Some(constant) = self.register_inline_constant(expr, parameters)
                {
                    self.assign(dest, Rvalue::Use(constant), range);
                    return;
                }
                let promoted_place = if !*mutable {
                    self.promoted_const_place(*inner)
                } else {
                    None
                };
                let retain = self.const_initializer
                    && !*mutable
                    && promoted_place.is_none()
                    && self.const_temporary(*inner, true);
                let saved_extension = self.extend_at;
                if retain {
                    self.extend_at = Some((usize::MAX, 0));
                }
                self.extending = retain || self.extended_refs.contains(&expr);
                let place = promoted_place.unwrap_or_else(|| self.lower_place(*inner));
                self.extending = false;
                if retain {
                    self.extend_at = saved_extension;
                }
                let mutability = if *mutable {
                    Mutability::Mut
                } else {
                    Mutability::Not
                };
                let rvalue = Rvalue::Ref {
                    raw: false,
                    mutability,
                    place,
                    two_phase: false,
                };
                self.assign(dest, rvalue, range);
            }
            // A reference, at once cast to a raw pointer: the place is
            // accessed as a borrow of it is, but no loan outlives it.
            Expr::RawRef {
                mutable,
                expr: inner,
            } => {
                let mutability = if *mutable {
                    Mutability::Mut
                } else {
                    Mutability::Not
                };
                let place = self.lower_place(*inner);
                self.assign(
                    dest,
                    Rvalue::Ref {
                        raw: true,
                        mutability,
                        place,
                        two_phase: false,
                    },
                    range,
                );
            }
            Expr::Record {
                target,
                fields,
                spread,
            } => {
                let (strukt, variant) = record_variant(*target, self.own_ty(expr))
                    .expect("type checking resolved the record constructor");
                self.lower_record(
                    strukt,
                    variant,
                    &self.body.lists[*fields],
                    *spread,
                    dest,
                    range,
                );
            }
            Expr::Array(elements) => {
                let elem = match self.expr_ty(expr).kind() {
                    TyKind::Array(elem, _) => elem,
                    _ => Ty::ERROR,
                };
                let operands = self.body.lists[*elements]
                    .iter()
                    .map(|&e| self.lower_operand(e))
                    .collect();
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Array(elem), operands),
                    range,
                );
            }
            Expr::Repeat { value, .. } => {
                let (elem, count) = match self.expr_ty(expr).kind() {
                    TyKind::Array(elem, count) => (elem, count),
                    _ => (Ty::ERROR, Ty::usize_value(0)),
                };
                let operand = self.lower_operand(*value);
                if count.as_usize() == Some(0)
                    && !self.body.repeat_const_operand(*value)
                    && self.needs_drop(elem)
                {
                    // A non-constant operand is evaluated once even for an
                    // empty array. Its value has no element to own it.
                    let temp = self.temp(elem);
                    self.assign(&temp.into(), Rvalue::Use(operand), range);
                    self.drop_place(temp.into(), range);
                    self.assign(
                        dest,
                        Rvalue::Aggregate(AggregateKind::Array(elem), Vec::new()),
                        range,
                    );
                } else {
                    self.assign(dest, Rvalue::Repeat(operand, count), range);
                }
            }
            Expr::Block { stmts, tail, .. } => {
                if let Some(constant) = self.closed_inline_constant(expr) {
                    self.assign(dest, Rvalue::Use(constant), range);
                    return;
                }
                self.scoped(ScopeKind::Block, range, |b| {
                    for stmt in self.body.lists[*stmts].iter() {
                        b.scoped(ScopeKind::Temps, range, |b| {
                            b.value_depth = 1;
                            b.lower_stmt(stmt);
                        });
                    }
                    match tail {
                        Some(tail) => {
                            if matches!(
                                b.source_map.editions.get(expr),
                                Some(
                                    flux_syntax::Edition::E2015
                                        | flux_syntax::Edition::E2018
                                        | flux_syntax::Edition::E2021
                                )
                            ) {
                                let target = b.scopes[..b.scopes.len() - 1]
                                    .iter()
                                    .rposition(|s| s.kind == ScopeKind::Temps)
                                    .unwrap_or(0);
                                let saved =
                                    b.temporary_scope_override.replace((b.scopes.len(), target));
                                b.lower_into(*tail, dest);
                                b.temporary_scope_override = saved;
                            } else {
                                b.scoped(ScopeKind::Temps, range, |b| b.lower_into(*tail, dest));
                            }
                        }
                        None => b.assign_unit(dest, range),
                    }
                });
                // An inline constant's value cannot borrow its evaluation
                // frame, even if nothing uses the value.
                if self.body.const_blocks.get(expr).is_some()
                    && let Some(block) = self.current
                {
                    self.blocks[block.index()].0.push(Statement {
                        kind: StatementKind::PlaceMention(dest.clone()),
                        range,
                    });
                }
            }
            Expr::If {
                condition,
                then_branch,
                else_branch,
            } if self.has_let(*condition) => {
                self.lower_if_let(
                    *condition,
                    *then_branch,
                    *else_branch,
                    dest,
                    range,
                    matches!(
                        self.source_map.editions.get(expr),
                        Some(
                            flux_syntax::Edition::E2015
                                | flux_syntax::Edition::E2018
                                | flux_syntax::Edition::E2021
                        )
                    ),
                );
            }
            Expr::If {
                condition,
                then_branch,
                else_branch,
            } => {
                if let Some(enabled) = self.panic_strategy_condition(*condition) {
                    if enabled {
                        self.lower_into(*then_branch, dest);
                    } else if let Some(branch) = else_branch {
                        self.lower_into(*branch, dest);
                    } else {
                        self.assign_unit(dest, range);
                    }
                    return;
                }
                let cond = self.scoped(ScopeKind::Temps, range, |b| b.lower_operand(*condition));
                let then_block = self.new_block();
                let else_block = self.new_block();
                let join = self.new_block();
                self.terminate(
                    TerminatorKind::SwitchInt {
                        discr: cond,
                        targets: vec![(0, else_block)],
                        otherwise: then_block,
                        variants: None,
                    },
                    range,
                );
                self.current = Some(then_block);
                self.lower_into(*then_branch, dest);
                self.goto(join, range);
                self.current = Some(else_block);
                match else_branch {
                    Some(else_branch) => self.lower_into(*else_branch, dest),
                    None => self.assign_unit(dest, range),
                }
                self.goto(join, range);
                self.current = Some(join);
            }
            Expr::Loop {
                body: loop_body,
                source,
            } => {
                let head = self.new_block();
                let exit = self.new_block();
                self.goto(head, range);
                self.current = Some(head);
                self.loops.insert(
                    expr,
                    LoopScope {
                        break_block: exit,
                        continue_block: head,
                        dest: dest.clone(),
                        scope_depth: self.scopes.len(),
                    },
                );
                if *source == flux_hir::LoopSource::Block {
                    self.lower_into(*loop_body, dest);
                } else {
                    // A loop body is a temporary scope for each iteration.
                    // Pre-2024 tail expressions may outlive the body's block
                    // locals, but must end before the next iteration begins.
                    self.scoped(ScopeKind::Temps, range, |b| {
                        b.lower_operand(*loop_body);
                    });
                }
                self.loops.remove(expr);
                self.goto(
                    if *source == flux_hir::LoopSource::Block {
                        exit
                    } else {
                        head
                    },
                    range,
                );
                self.current = Some(exit);
            }
            Expr::Break { value, target } => {
                let scope = target.and_then(|t| self.loops.get(t).cloned());
                let Some(scope) = scope else {
                    self.bug("`break` outside a loop", range);
                    return;
                };
                match value {
                    Some(value) => self.lower_into(*value, &scope.dest),
                    None => self.assign_unit(&scope.dest, range),
                }
                self.leave_scopes(scope.scope_depth, true, range);
                self.goto(scope.break_block, range);
            }
            Expr::Continue { target } => match target.and_then(|t| self.loops.get(t).cloned()) {
                Some(scope) => {
                    self.leave_scopes(scope.scope_depth, true, range);
                    self.goto(scope.continue_block, range);
                }
                None => self.bug("`continue` outside a loop", range),
            },
            Expr::Return { value } => {
                let ret = Body::RETURN.into();
                match value {
                    Some(value) => self.lower_into(*value, &ret),
                    None => self.assign_unit(&ret, range),
                }
                self.leave_scopes(0, false, range);
                self.terminate(TerminatorKind::Return, range);
            }
            Expr::Call { callee, args } if let Some(&method) = self.types.methods.get(expr) => {
                let receiver = self.adjusted_receiver(expr, *callee, method);
                // The arguments, as the tuple the trait's method takes.
                let instance = self.types.calls[expr];
                let tupled = instance.args.get(1).copied().unwrap_or(Ty::UNIT);
                let tupled = self.normalize(tupled);
                let operands = self.body.lists[*args]
                    .iter()
                    .map(|&arg| self.lower_operand(arg))
                    .collect();
                let tuple = self.temp(tupled);
                self.assign(
                    &tuple.into(),
                    Rvalue::Aggregate(AggregateKind::Tuple, operands),
                    range,
                );
                let operands = vec![receiver, Operand::Move(tuple.into())];
                self.record_call_regions(expr);
                self.call(instance.function, instance.args, operands, dest, range);
            }
            Expr::Call { args, .. }
                if let Some(&(strukt, variant)) = self.types.associated_variants.get(expr) =>
            {
                let operands = self.body.lists[*args]
                    .iter()
                    .map(|&arg| self.lower_operand(arg))
                    .collect();
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Variant(strukt, variant), operands),
                    range,
                );
            }
            Expr::Call { callee, args } => match body.exprs[*callee] {
                Expr::Path(Res::Function(_) | Res::Assoc { .. })
                    if self.types.consts.get(*callee).is_none() =>
                {
                    let Some(&instance) = self.types.calls.get(*callee) else {
                        self.bug("a call of a function not resolved", range);
                        return;
                    };
                    if self.items.functions[instance.function].intrinsic
                        == Some(flux_hir::Intrinsic::CoroutineAwait)
                    {
                        let argument = self.body.lists[*args][0];
                        let Expr::Ref { expr: future, .. } = self.body.exprs[argument] else {
                            unreachable!("await owns a borrowed temporary");
                        };
                        // HIR wraps the operand in a synthetic block to make
                        // its moved value a place for polling. Keep the
                        // operand's temporaries in the enclosing scope.
                        let Expr::Block {
                            tail: Some(operand),
                            ..
                        } = self.body.exprs[future]
                        else {
                            unreachable!("await has a synthetic operand block");
                        };
                        self.lower_await(instance, *callee, operand, dest, range);
                        return;
                    }
                    let args = self.body.lists[*args]
                        .iter()
                        .map(|&arg| self.lower_operand(arg))
                        .collect();
                    self.record_call_regions(*callee);
                    self.call(instance.function, instance.args, args, dest, range);
                }
                Expr::Path(Res::Struct(strukt)) => {
                    let operands = self.body.lists[*args]
                        .iter()
                        .map(|&arg| self.lower_operand(arg))
                        .collect();
                    self.assign(
                        dest,
                        Rvalue::Aggregate(AggregateKind::Struct(strukt), operands),
                        range,
                    );
                }
                Expr::Path(Res::Variant(strukt, variant)) => {
                    let operands = self.body.lists[*args]
                        .iter()
                        .map(|&arg| self.lower_operand(arg))
                        .collect();
                    self.assign(
                        dest,
                        Rvalue::Aggregate(AggregateKind::Variant(strukt, variant), operands),
                        range,
                    );
                }
                // A value of a function item's or pointer's type.
                _ => {
                    let adjusted = self.types.field_derefs.get(expr).copied().map(|count| {
                        let overloads = self.overloads_of(expr);
                        self.lower_place_deref(*callee, count, &overloads)
                    });
                    let mut callable = adjusted
                        .as_ref()
                        .map_or_else(|| self.expr_ty(*callee), |place| self.place_ty(place));
                    let mut derefs = 0;
                    while let TyKind::Ref(_, pointee) = callable.kind() {
                        callable = pointee;
                        derefs += 1;
                    }
                    match callable.kind() {
                        TyKind::FnDef(def) => {
                            let place = if flux_ty::regions::slots(self.items, callable) != 0 {
                                let place = adjusted.or_else(|| {
                                    (derefs != 0)
                                        .then(|| self.lower_place_deref(*callee, derefs, &[]))
                                });
                                let value = match place {
                                    Some(place) => self.read(place),
                                    None => self.lower_operand(*callee),
                                };
                                match value {
                                    Operand::Copy(place) | Operand::Move(place) => Some(place),
                                    Operand::Const(_) => {
                                        self.bug("missing function item place", range);
                                        return;
                                    }
                                }
                            } else {
                                self.lower_operand(*callee);
                                None
                            };
                            let args = self.body.lists[*args]
                                .iter()
                                .map(|&arg| self.lower_operand(arg))
                                .collect();
                            if let Some(place) = place {
                                let block = self.block();
                                self.item_callees.insert(block, place);
                            }
                            self.call(def.function, def.args, args, dest, range);
                        }
                        TyKind::FnPtr(sig) => {
                            let callee = if let Some(place) = adjusted {
                                self.read(place)
                            } else if derefs == 0 {
                                self.lower_operand(*callee)
                            } else {
                                let place = self.lower_place_deref(*callee, derefs, &[]);
                                self.read(place)
                            };
                            let args = self.body.lists[*args]
                                .iter()
                                .map(|&arg| self.lower_operand(arg))
                                .collect();
                            let target = (sig.ret() != Ty::NEVER).then(|| self.new_block());
                            self.terminate(
                                TerminatorKind::CallIndirect {
                                    callee,
                                    args,
                                    dest: dest.clone(),
                                    target,
                                },
                                range,
                            );
                            self.current = target;
                        }
                        _ => self.bug("a call of a value that is not callable", range),
                    }
                }
            },
            Expr::MethodCall { receiver, args, .. }
                if let Some(&method) = self.types.methods.get(expr) =>
            {
                let receiver = self.adjusted_receiver(expr, *receiver, method);
                let mut operands = vec![receiver];
                operands.extend(
                    self.body.lists[*args]
                        .iter()
                        .map(|&arg| self.lower_operand(arg)),
                );
                let instance = self.types.calls[expr];
                if let (Some(block), Some(name)) =
                    (self.current, self.source_map.expr_fields.get(expr))
                    && let Some(name) = name.first()
                {
                    self.fn_spans.insert(block, name.start());
                }
                self.record_call_regions(expr);
                self.call(instance.function, instance.args, operands, dest, range);
            }
            Expr::MethodCall { receiver, args, .. } => {
                // CStr::as_ptr erases the length metadata from its reference.
                let receiver = self.lower_operand(*receiver);
                for &arg in self.body.lists[*args].iter() {
                    self.lower_operand(arg);
                }
                let ty = self.place_ty(dest);
                self.assign(dest, Rvalue::Cast(receiver, ty), range);
            }
            Expr::Unary { .. } | Expr::Binary { .. }
                if let Some(&instance) = self.types.overloads.get(expr) =>
            {
                self.lower_overloaded(expr, instance, dest, range);
            }
            Expr::Unary {
                op: UnaryOp::Neg,
                operand: inner,
            } if matches!(body.exprs[*inner], Expr::Literal(Literal::Int { .. })) => {
                let operand = self.lower_operand(expr);
                self.assign(dest, Rvalue::Use(operand), range);
            }
            Expr::Unary { op, operand } => {
                let operand = self.lower_operand(*operand);
                let op = match op {
                    UnaryOp::Neg => UnOp::Neg,
                    _ => UnOp::Not,
                };
                self.assign(dest, Rvalue::UnaryOp(op, operand), range);
            }
            Expr::Binary { op, lhs, rhs } => match op {
                BinaryOp::Logic(logic) => self.lower_logic(*logic, *lhs, *rhs, dest, range),
                BinaryOp::Arith(arith) => {
                    let lhs_ty = self.expr_ty(*lhs);
                    let l = self.lower_operand(*lhs);
                    let r = self.lower_operand(*rhs);
                    let rvalue = self.arith(*arith, l, r, lhs_ty, range);
                    self.assign(dest, rvalue, range);
                }
                BinaryOp::Cmp(cmp) => {
                    let l = self.lower_operand(*lhs);
                    // Reading an uninhabited operand cannot reach the comparison.
                    // Keep the read for initialization checking and end the path.
                    if self.value_ty(*lhs) == Ty::NEVER {
                        if self.current.is_some() {
                            self.terminate(TerminatorKind::Unreachable, self.range(*lhs));
                        }
                        return;
                    }
                    let r = self.lower_operand(*rhs);
                    if self.value_ty(*rhs) == Ty::NEVER {
                        if self.current.is_some() {
                            self.terminate(TerminatorKind::Unreachable, self.range(*rhs));
                        }
                        return;
                    }
                    self.assign(dest, Rvalue::BinaryOp(comparison_binop(*cmp), l, r), range);
                }
                BinaryOp::Assign(arith) => {
                    self.lower_assign(*arith, *lhs, *rhs, range);
                    self.assign_unit(dest, range);
                }
            },
            Expr::Try { expr: operand } => self.lower_try(expr, *operand, dest, range),
            Expr::Cast { expr: inner, .. } => {
                let ty = self.expr_ty(expr);
                // Raw pointer casts can change nested reference lifetimes
                // even when their erased types agree. Preserve the cast so
                // region checking does not turn it into a reference coercion.
                if self.value_ty(*inner) == ty && !matches!(ty.kind(), TyKind::RawPtr(..)) {
                    self.lower_into(*inner, dest);
                    return;
                }
                // A unit variant's path is its discriminant, as in rustc,
                // which needs the value of that variant's discriminant only;
                // other values of a fieldless enum are cast through it.
                let operand = if let Expr::Path(Res::Variant(strukt, variant)) =
                    self.body.exprs[*inner]
                {
                    self.variant_discriminant(strukt, variant, range)
                } else if matches!(self.normalize(self.expr_ty(*inner)).kind(), TyKind::Adt(..)) {
                    // The cast takes the value: moves it unless it is `Copy`.
                    let mut place = self.lower_place(*inner);
                    if let Operand::Move(_) = self.read(place.clone()) {
                        let value = self.temp(self.expr_ty(*inner));
                        self.assign(&value.into(), Rvalue::Use(Operand::Move(place)), range);
                        place = value.into();
                    }
                    let int = self
                        .typed
                        .sigs
                        .discriminant_ty(self.normalize(self.expr_ty(*inner)));
                    let discriminant = self.temp(Ty::int(int.unwrap_or(IntTy::Isize)));
                    self.assign(&discriminant.into(), Rvalue::Discriminant(place), range);
                    Operand::Copy(discriminant.into())
                } else {
                    self.lower_operand(*inner)
                };
                self.assign(dest, Rvalue::Cast(operand, ty), range);
            }
        }
    }

    /// An operator on a type other than the integers and `bool`: a call
    /// of its trait's method, `instance`, with the operands by value, by
    /// reference for comparisons (`PartialEq::eq(&a, &b)`), or as they
    /// are for comparisons of references, whose referents are compared,
    /// and the left one by mutable reference for compound assignments.
    fn lower_overloaded(
        &mut self,
        expr: ExprId,
        instance: flux_ty::Instance,
        dest: &Place,
        range: TextRange,
    ) {
        let args = match self.body.exprs[expr] {
            Expr::Unary { operand, .. } => vec![self.lower_operand(operand)],
            Expr::Binary {
                op: BinaryOp::Cmp(cmp),
                lhs,
                rhs,
            } if self.types.compared_refs.get(expr).is_some() => {
                if !matches!(cmp, CmpOp::Eq | CmpOp::Ne)
                    && let TyKind::Ref(Mutability::Mut, _) = self.expr_ty(lhs).kind()
                {
                    self.mut_ordered_operands(lhs, rhs)
                } else {
                    vec![self.shared_operand(lhs), self.shared_operand(rhs)]
                }
            }
            Expr::Binary {
                op: BinaryOp::Cmp(_),
                lhs,
                rhs,
            } => vec![
                self.borrow(lhs, Mutability::Not),
                self.borrow(rhs, Mutability::Not),
            ],
            Expr::Binary {
                op: BinaryOp::Assign(_),
                lhs,
                rhs,
            } => {
                let lhs = self.borrow(lhs, Mutability::Mut);
                vec![lhs, self.lower_operand(rhs)]
            }
            Expr::Binary { lhs, rhs, .. } => {
                vec![self.lower_operand(lhs), self.lower_operand(rhs)]
            }
            _ => unreachable!("only operators are overloaded"),
        };
        self.call(instance.function, instance.args, args, dest, range);
    }

    /// `expr`, a reference, as a shared one: a `&mut` is reborrowed
    /// (`&*r`), as rustc's `impl PartialEq<&mut B> for &A` takes it by
    /// reference rather than moving it.
    fn shared_operand(&mut self, expr: ExprId) -> Operand {
        let TyKind::Ref(Mutability::Mut, pointee) = self.expr_ty(expr).kind() else {
            return self.lower_operand(expr);
        };
        let range = self.range(expr);
        let place = self.lower_place_deref(expr, 1, &[]);
        let temp = self.temp(Ty::new(TyKind::Ref(Mutability::Not, pointee)));
        let rvalue = Rvalue::Ref {
            raw: false,
            mutability: Mutability::Not,
            place,
            two_phase: false,
        };
        self.assign(&temp.into(), rvalue, range);
        Operand::Copy(temp.into())
    }

    /// The operands of `a < b` where `a` and `b` are `&mut` references:
    /// as rustc's `PartialOrd::lt(&a, &mut *b)`, which borrows `a` and
    /// reborrows `b` mutably, so `m < m` is E0502; then shared
    /// references to what they point to, which `core`'s impl for `&mut`
    /// would pass on.
    fn mut_ordered_operands(&mut self, lhs: ExprId, rhs: ExprId) -> Vec<Operand> {
        let place = self.lower_place(lhs);
        let ty = Ty::new(TyKind::Ref(Mutability::Not, self.place_ty(&place)));
        let l = self.temp(ty);
        let rvalue = Rvalue::Ref {
            raw: false,
            mutability: Mutability::Not,
            place,
            two_phase: false,
        };
        self.assign(&l.into(), rvalue, self.range(lhs));
        let place = self.lower_place_deref(rhs, 1, &[]);
        let ty = Ty::new(TyKind::Ref(Mutability::Mut, self.place_ty(&place)));
        let r = self.temp(ty);
        let rvalue = Rvalue::Ref {
            raw: false,
            mutability: Mutability::Mut,
            place,
            two_phase: false,
        };
        self.assign(&r.into(), rvalue, self.range(rhs));
        [
            (Place::from(l).deref().deref(), lhs),
            (Place::from(r).deref(), rhs),
        ]
        .into_iter()
        .map(|(place, expr)| {
            let ty = Ty::new(TyKind::Ref(Mutability::Not, self.place_ty(&place)));
            let temp = self.temp(ty);
            let rvalue = Rvalue::Ref {
                raw: false,
                mutability: Mutability::Not,
                place,
                two_phase: false,
            };
            self.assign(&temp.into(), rvalue, self.range(expr));
            Operand::Copy(temp.into())
        })
        .collect()
    }

    /// `operand?`: moves the `Option` or `Result` into a temporary, as
    /// rustc's `Try::branch(operand)` takes it, and tests its variant.
    /// The `Some` or `Ok` value goes to `dest`; otherwise the function
    /// returns `None`, or `Err` with the error, converted by `From::from`
    /// if type checking said so, dropping what is in scope as `return`
    /// does. Either way the temporary is moved out of, so it needs no
    /// drop.
    /// `operand?`: its value, or a return of what it breaks with. A
    /// `Poll` operand wraps its `Result` in `Poll::Ready` and maybe
    /// `Option::Some`, whose other variants are the value's; a `Poll`
    /// return type wraps the residual the same way.
    fn lower_try(&mut self, expr: ExprId, operand: ExprId, dest: &Place, range: TextRange) {
        let ty = self.expr_ty(operand);
        let temp = self.temp(ty);
        self.lower_into(operand, &temp.into());
        let (layers, base_ty) = self.try_layers(ty);
        let TyKind::Adt(adt, _) = base_ty.kind() else {
            self.bug("`?` on neither `Option` nor `Result`", range);
            return;
        };
        let strukt = adt.strukt;
        let lang = |name: &str| self.items.lang_enums.get(&Symbol::intern(name)) == Some(&strukt);
        let option = lang("Option");
        let (value, residual) = if option {
            ("Some", "None")
        } else if lang("ControlFlow") {
            ("Continue", "Break")
        } else {
            ("Ok", "Err")
        };
        let data = &self.items.structs[strukt];
        let (Some(value), Some(residual)) = (
            data.variant_named(Symbol::intern(value)),
            data.variant_named(Symbol::intern(residual)),
        ) else {
            self.bug("`?` without its variants", range);
            return;
        };
        // The types of the output's layers, outermost first, then its
        // value's.
        let mut out_types = vec![self.expr_ty(expr)];
        for _ in &layers {
            let inner = match out_types.last().map(|t| t.kind()) {
                Some(TyKind::Adt(_, args)) => args.first().copied().unwrap_or(Ty::ERROR),
                _ => Ty::ERROR,
            };
            out_types.push(inner);
        }
        // Where the layers' values meet; without layers, the value
        // continues where it was read.
        let join = (!layers.is_empty()).then(|| self.new_block());
        let mut place = PatPlace::from(Place::from(temp));
        let mut base = Place::from(temp);
        for (i, &(layer, wanted, other)) in layers.iter().enumerate() {
            let pass = self.new_block();
            place = self.test_variant(layer, wanted, place, pass, range);
            let resolved = self.resolve(place, range);
            let next = self.current;
            self.current = Some(pass);
            let other = Rvalue::Aggregate(AggregateKind::Variant(layer, other), Vec::new());
            self.wrap_try(&layers[..i], &out_types, other, dest, range);
            if let Some(join) = join {
                self.goto(join, range);
            }
            self.current = next;
            place = PatPlace::from(resolved.field(0));
            base = base.downcast(wanted).field(0);
        }
        let fail = self.new_block();
        let place = self.test_variant(strukt, value, place, fail, range);
        let place = self.resolve(place, range);
        let output = self.read(place.field(0));
        self.wrap_try(&layers, &out_types, Rvalue::Use(output), dest, range);
        let next = match join {
            Some(join) => {
                self.goto(join, range);
                Some(join)
            }
            None => self.current,
        };
        self.current = Some(fail);
        let fields = if option {
            Vec::new()
        } else {
            let error = self.read(base.downcast(residual).field(0));
            match self.types.try_conversions.get(expr) {
                Some(&instance) => {
                    let converted = self.temp(instance.args[0]);
                    self.call(
                        instance.function,
                        instance.args,
                        vec![error],
                        &converted.into(),
                        range,
                    );
                    vec![self.read(converted.into())]
                }
                None => vec![error],
            }
        };
        let ret_ty = self.locals[Body::RETURN].ty;
        let (ret_layers, ret_base) = self.try_layers(ret_ty);
        let mut ret_types = vec![ret_ty];
        let mut ty = ret_ty;
        for _ in &ret_layers {
            ty = match ty.kind() {
                TyKind::Adt(_, args) => args.first().copied().unwrap_or(Ty::ERROR),
                _ => Ty::ERROR,
            };
            ret_types.push(ty);
        }
        let ret_strukt = match ret_base.kind() {
            TyKind::Adt(adt, _) => adt.strukt,
            _ => strukt,
        };
        let rvalue = Rvalue::Aggregate(AggregateKind::Variant(ret_strukt, residual), fields);
        self.wrap_try(&ret_layers, &ret_types, rvalue, &Body::RETURN.into(), range);
        self.leave_scopes(0, false, range);
        self.terminate(TerminatorKind::Return, range);
        self.current = next;
    }

    /// The `Poll::Ready` and `Option::Some` layers around the `Result` in
    /// `ty`, outermost first, as (enum, wrapping variant, other variant),
    /// and what they wrap; no layers unless `ty` is a `Poll` of one.
    fn try_layers(&self, ty: Ty) -> (Vec<(StructId, u32, u32)>, Ty) {
        let lang = |name: &str| self.items.lang_enums.get(&Symbol::intern(name)).copied();
        let variants = |strukt: StructId, a: &str, b: &str| {
            let data = &self.items.structs[strukt];
            data.variant_named(Symbol::intern(a))
                .zip(data.variant_named(Symbol::intern(b)))
        };
        let inner = |ty: Ty| match ty.kind() {
            TyKind::Adt(adt, args) => Some((adt.strukt, args.first().copied()?)),
            _ => None,
        };
        let mut layers = Vec::new();
        let Some((poll, ready)) = inner(ty).filter(|&(s, _)| Some(s) == lang("Poll")) else {
            return (layers, ty);
        };
        let Some((r, p)) = variants(poll, "Ready", "Pending") else {
            return (layers, ty);
        };
        layers.push((poll, r, p));
        let mut base = ready;
        if let Some((option, some)) = inner(ready).filter(|&(s, _)| Some(s) == lang("Option"))
            && inner(some).is_some_and(|(s, _)| Some(s) == lang("Result"))
            && let Some((s, n)) = variants(option, "Some", "None")
        {
            layers.push((option, s, n));
            base = some;
        }
        (layers, base)
    }

    /// Assigns `inner`, of type `types[layers.len()]`, to `dest` inside
    /// the wrapping variants of `layers`, whose types are `types`.
    fn wrap_try(
        &mut self,
        layers: &[(StructId, u32, u32)],
        types: &[Ty],
        inner: Rvalue,
        dest: &Place,
        range: TextRange,
    ) {
        let mut rvalue = inner;
        for (i, &(strukt, wrapping, _)) in layers.iter().enumerate().rev() {
            let temp = self.temp(types[i + 1]);
            self.assign(&temp.into(), rvalue, range);
            let value = self.read(temp.into());
            rvalue = Rvalue::Aggregate(AggregateKind::Variant(strukt, wrapping), vec![value]);
        }
        self.assign(dest, rvalue, range);
    }

    /// A reference to what `expr` denotes, in a temporary.
    fn borrow(&mut self, expr: ExprId, mutability: Mutability) -> Operand {
        let range = self.range(expr);
        let place = self.lower_place(expr);
        let temp = self.temp(Ty::new(TyKind::Ref(mutability, self.place_ty(&place))));
        let rvalue = Rvalue::Ref {
            raw: false,
            mutability,
            place,
            two_phase: mutability == Mutability::Mut,
        };
        self.assign(&temp.into(), rvalue, range);
        self.read(temp.into())
    }

    fn record_call_regions(&mut self, expr: ExprId) {
        let Some(tables) = self.types.call_regions.get(expr) else {
            return;
        };
        if self.const_closure.is_some()
            && tables.iter().any(|(_, table)| {
                table
                    .iter()
                    .any(|r| matches!(r, flux_ty::regions::Region::Param(_)))
            })
        {
            self.errors.push(flux_hir::Diagnostic::new(
                self.range(expr),
                "named type argument lifetimes in constant closures are not supported yet",
            ));
            return;
        }
        let tables = tables.clone();
        let block = self.block();
        self.call_regions.insert(block, tables);
    }

    /// Build both exits before drop elaboration so cancellation uses the same
    /// initialization flags and partial-move analysis as ordinary scope exit.
    /// The constant-false fork is a compiler marker: coroutine specialization
    /// enters its cleanup arm only when the suspended future is destroyed.
    fn lower_await(
        &mut self,
        instance: flux_ty::Instance,
        callee: ExprId,
        future: ExprId,
        dest: &Place,
        range: TextRange,
    ) {
        let future_local = self.temp_for(future);
        let reference = self.temp(Ty::new(TyKind::Ref(
            Mutability::Mut,
            self.locals[future_local].ty,
        )));
        self.assign(
            &reference.into(),
            Rvalue::Ref {
                raw: false,
                mutability: Mutability::Mut,
                place: future_local.into(),
                two_phase: false,
            },
            range,
        );
        // The pending path has no output yet. Keep this result out of scope
        // cleanup; the ready path immediately moves it into the destination.
        let output = self.locals.alloc(LocalDecl {
            ty: self.place_ty(dest),
            kind: LocalKind::Temp,
        });
        self.record_call_regions(callee);
        self.call(
            instance.function,
            instance.args,
            vec![Operand::Move(reference.into())],
            &output.into(),
            range,
        );
        let cancel = self.new_block();
        let ready = self.new_block();
        self.terminate(
            TerminatorKind::SwitchInt {
                discr: Operand::Const(Constant::Bool(false)),
                targets: vec![(1, cancel)],
                otherwise: ready,
                variants: None,
            },
            range,
        );
        self.current = Some(cancel);
        self.leave_scopes(0, false, range);
        self.terminate(TerminatorKind::Unreachable, range);
        self.current = Some(ready);
        self.drop_place(future_local.into(), range);
        let block = self.block();
        self.blocks[block.index()].0.push(Statement {
            kind: StatementKind::StorageDead(future_local),
            range,
        });
        self.assign(dest, Rvalue::Use(self.read(output.into())), range);
    }

    /// Calls `func` with generic arguments `generic_args`, storing the
    /// result in `dest`.
    /// Trusted library mode branches share one type graph but retain only the
    /// selected implementation in MIR, including when optimization is disabled.
    fn panic_strategy_condition(&self, expression: ExprId) -> Option<bool> {
        let Expr::Call { callee, .. } = self.body.exprs[expression] else {
            return None;
        };
        let instance = self.types.calls.get(callee)?;
        (self.items.functions[instance.function].intrinsic
            == Some(flux_hir::Intrinsic::PanicUnwindEnabled))
        .then_some(self.panic_strategy == crate::PanicStrategy::Unwind)
    }

    fn call(
        &mut self,
        func: FunctionId,
        generic_args: GenericArgs,
        args: Vec<Operand>,
        dest: &Place,
        range: TextRange,
    ) {
        if self.items.functions[func].intrinsic == Some(flux_hir::Intrinsic::PanicUnwindEnabled) {
            self.assign(
                dest,
                Rvalue::Use(Operand::Const(Constant::Bool(
                    self.panic_strategy == crate::PanicStrategy::Unwind,
                ))),
                range,
            );
            return;
        }
        let returns = self.typed.sigs[func].ret.subst(generic_args) != Ty::NEVER;
        let target = returns.then(|| self.new_block());
        self.terminate(
            TerminatorKind::Call {
                func,
                generic_args,
                args,
                dest: dest.clone(),
                target,
            },
            range,
        );
        self.current = target;
    }

    /// `S { a: 1, b, ..base }`: the given fields in source order, then
    /// the rest read from `base`, which is moved out of only for fields
    /// that are not `Copy`.
    fn lower_record(
        &mut self,
        strukt: StructId,
        variant: u32,
        fields: &[(Symbol, ExprId)],
        spread: Option<ExprId>,
        dest: &Place,
        range: TextRange,
    ) {
        if self.items.structs[strukt].is_union {
            if let Some(&(name, value)) = fields.first() {
                let operand = self.lower_operand(value);
                let field = self.struct_field(strukt, variant, name);
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Union(strukt, field), vec![operand]),
                    range,
                );
            }
            return;
        }
        let count = self.items.structs[strukt].variant(variant).fields.len();
        let mut operands: Vec<Option<Operand>> = vec![None; count];
        for &(name, value) in fields {
            let operand = self.lower_operand(value);
            operands[self.struct_field(strukt, variant, name) as usize] = Some(operand);
        }
        if let Some(base_expr) = spread {
            // A closure may capture only the fields read.
            let base = self.pat_place(base_expr);
            if self.const_context
                && let PatPlace::Place(base) = &base
                && base.projection.is_empty()
                && self.needs_drop(self.locals[base.local].ty)
                && const_value_is_dropless(
                    self.hir,
                    self.typed,
                    self.body,
                    self.types,
                    base_expr,
                    &mut Default::default(),
                )
            {
                self.dropless_spreads.insert(base.local);
            }
            for (i, operand) in operands.iter_mut().enumerate() {
                if operand.is_none() {
                    let field = self.resolve(base.field(i as u32), self.range(base_expr));
                    *operand = Some(self.read(field));
                }
            }
        }
        let operands = operands
            .into_iter()
            .map(|o| o.unwrap_or(Operand::Const(Constant::Unit)))
            .collect();
        let kind = self.aggregate(strukt, variant);
        self.assign(dest, Rvalue::Aggregate(kind, operands), range);
    }

    fn lower_stmt(&mut self, stmt: &Stmt) {
        match *stmt {
            Stmt::Let {
                pat,
                init,
                else_branch,
                ..
            } => {
                let scope = self
                    .scopes
                    .iter()
                    .rposition(|s| s.kind != ScopeKind::Temps)
                    .expect("bodies have a scope");
                let at = self.scopes[scope].locals.len();
                self.declare_bindings(pat);
                self.annotate_let_bindings(pat);
                let Some(init) = init else {
                    return;
                };
                let mut extended = Vec::new();
                self.extending_refs(init, &mut extended);
                let saved = (
                    std::mem::replace(&mut self.extended_refs, extended),
                    self.extend_at.replace((scope, at)),
                );
                if let Some(else_branch) = else_branch {
                    self.lower_let_else(pat, init, else_branch, scope, at);
                } else {
                    self.lower_let(pat, init);
                }
                (self.extended_refs, self.extend_at) = saved;
            }
            Stmt::Expr { expr, .. } => {
                // A value no one uses is dropped at the end of the
                // statement.
                if self.needs_drop(self.expr_ty(expr)) {
                    self.temp_for(expr);
                } else {
                    self.lower_operand(expr);
                }
            }
        }
    }

    fn annotate_pat_source(&mut self, pat: PatId, source: &PatPlace) {
        if self.types.let_regions.get(pat).is_none() {
            return;
        }
        match source {
            PatPlace::Place(place) => self.annotate_let_source(pat, place.clone()),
            PatPlace::Upvar(..) => self.errors.push(flux_hir::Diagnostic::new(
                self.pat_range(pat),
                "lifetime annotations on uncaptured places in closures are not supported yet",
            )),
        }
    }

    fn annotate_let_source(&mut self, pat: PatId, source: Place) {
        if self.types.let_regions.get(pat).is_some() {
            let range = self.pat_range(pat);
            let local = self.annotation_locals[pat];
            self.region_relations.push((
                source,
                local.into(),
                flux_ty::regions::Variance::Covariant,
                range,
            ));
        }
    }

    fn annotate_let_bindings(&mut self, pat: PatId) {
        let Some((ty, regions)) = self.types.let_regions.get(pat) else {
            return;
        };
        let local = self.locals.alloc(LocalDecl {
            ty: *ty,
            kind: LocalKind::Temp,
        });
        self.annotation_locals.insert(pat, local);
        self.region_annotations
            .push((local, regions.clone(), self.pat_range(pat)));
        self.annotated_pattern(pat, local.into());
    }

    /// Project the annotation through the pattern without generating reads or
    /// tests: an uninitialized destructuring declaration has no value yet.
    fn annotated_pattern(&mut self, pat: PatId, mut place: Place) {
        for _ in 0..self.types.pat_derefs.get(pat).copied().unwrap_or(0) {
            place = place.deref();
        }
        let pattern = self
            .types
            .resolved_patterns
            .get(pat)
            .unwrap_or(&self.body.pats[pat]);
        match pattern {
            Pat::Bind { binding, sub } => {
                let mut dest = Place::from(self.binding_locals[*binding]);
                if self.types.pat_refs.get(pat).is_some() {
                    dest = dest.deref();
                }
                self.region_relations.push((
                    place.clone(),
                    dest,
                    flux_ty::regions::Variance::Invariant,
                    self.pat_range(pat),
                ));
                if let Some(sub) = sub {
                    self.annotated_pattern(*sub, place);
                }
            }
            Pat::Tuple { pats, rest } => {
                let count = flux_solve::fields(&self.typed.sigs, self.place_ty(&place))
                    .map_or(0, |f| f.len());
                for (i, p) in positions(&self.body.lists[*pats], *rest, count) {
                    self.annotated_pattern(p, place.field(i));
                }
            }
            Pat::TupleStruct {
                strukt,
                variant,
                pats,
                rest,
            } => {
                let count = self.items.structs[*strukt].variant(*variant).fields.len();
                let place = self.variant_place(place, *strukt, *variant);
                for (i, p) in positions(&self.body.lists[*pats], *rest, count) {
                    self.annotated_pattern(p, place.field(i));
                }
            }
            Pat::Record {
                strukt,
                variant,
                fields,
                ..
            } => {
                let place = self.variant_place(place, *strukt, *variant);
                for &(name, p) in self.body.lists[*fields].iter() {
                    self.annotated_pattern(
                        p,
                        place.field(self.struct_field(*strukt, *variant, name)),
                    );
                }
            }
            Pat::Ref { pat, .. } => self.annotated_pattern(*pat, place.deref()),
            Pat::Or(pats) => {
                for &p in self.body.lists[*pats].iter() {
                    self.annotated_pattern(p, place.clone());
                }
            }
            Pat::Slice {
                prefix,
                slice,
                suffix,
            } => {
                // All elements and subslices share the sequence's region slots.
                for &p in self.body.lists[*prefix]
                    .iter()
                    .chain(self.body.lists[*suffix].iter())
                {
                    self.annotated_pattern(
                        p,
                        place.project(ProjectionElem::ConstantIndex {
                            offset: 0,
                            min_length: 1,
                            from_end: false,
                        }),
                    );
                }
                if let Some(p) = slice {
                    self.annotated_pattern(*p, place);
                }
            }
            Pat::Missing | Pat::Wild | Pat::Unit(..) | Pat::Expr(_) | Pat::Range { .. } => {}
            Pat::ProjectedVariant { .. } => unreachable!("pattern checked before MIR lowering"),
        }
    }

    /// `place` as variant `variant` of `strukt`, or itself for a struct.
    fn variant_place(&self, place: Place, strukt: StructId, variant: u32) -> Place {
        if self.items.structs[strukt].variants.is_some() {
            place.project(ProjectionElem::Downcast(variant))
        } else {
            place
        }
    }

    /// The borrows in `expr` whose temporaries live as long as a `let`'s
    /// bindings when `expr` is its initializer: those it evaluates to, or
    /// to a tuple, struct or borrow of, as rustc extends them.
    fn extending_refs(&self, expr: ExprId, out: &mut Vec<ExprId>) {
        match &self.body.exprs[expr] {
            Expr::Pin(inner) | Expr::Ref { expr: inner, .. } => {
                out.push(expr);
                self.extended_operand(*inner, out);
            }
            Expr::Tuple(fields) | Expr::Array(fields) => {
                for &field in self.body.lists[*fields].iter() {
                    self.extending_refs(field, out);
                }
            }
            Expr::Record { fields, .. } => {
                for &(_, field) in self.body.lists[*fields].iter() {
                    self.extending_refs(field, out);
                }
            }
            Expr::Block {
                tail: Some(tail), ..
            } => self.extending_refs(*tail, out),
            Expr::If {
                then_branch,
                else_branch,
                ..
            } => {
                self.extending_refs(*then_branch, out);
                if let Some(else_branch) = else_branch {
                    self.extending_refs(*else_branch, out);
                }
            }
            Expr::Match { arms, .. } => {
                for arm in self.body.lists[*arms].iter() {
                    self.extending_refs(arm.body, out);
                }
            }
            Expr::Cast { expr: inner, .. } => self.extending_refs(*inner, out),
            // Only a constructor named directly extends: not `Self(..)`, nor a
            // variant of an alias or of `<E<u8>>`.
            Expr::Call { callee, args }
                if matches!(
                    self.body.exprs[*callee],
                    Expr::Path(Res::Struct(_) | Res::Variant(..))
                ) && self.body.generic_args.get(*callee).is_none_or(|written| {
                    !written.self_type
                        && written.alias.is_none()
                        && written.qualified_constructor.is_none()
                }) =>
            {
                for &arg in self.body.lists[*args].iter() {
                    self.extending_refs(arg, out);
                }
            }
            _ => {}
        }
    }

    /// The borrows in the operand of an extended borrow, which are
    /// extended too: those the operand evaluates to, and what it reaches
    /// through dereferences, fields and elements: `&*&make()` and
    /// `&(&make()).0`, but not `&(&make(),).0`.
    fn extended_operand(&self, expr: ExprId, out: &mut Vec<ExprId>) {
        let mut place = expr;
        while let Expr::Unary {
            op: UnaryOp::Deref,
            operand: inner,
        }
        | Expr::Field { expr: inner, .. }
        | Expr::Index { base: inner, .. } = self.body.exprs[place]
        {
            place = inner;
        }
        if let Expr::Ref { expr: inner, .. } = self.body.exprs[place] {
            out.push(place);
            self.extended_operand(inner, out);
        } else if place == expr {
            self.extending_refs(expr, out);
        }
    }

    fn extending_pattern(&self, pat: PatId) -> bool {
        let pattern = self
            .types
            .resolved_patterns
            .get(pat)
            .unwrap_or(&self.body.pats[pat]);
        match pattern {
            Pat::Bind { binding, .. } => self.body.bindings[*binding].by_ref.is_some(),
            Pat::Tuple { .. }
            | Pat::TupleStruct { .. }
            | Pat::Record { .. }
            | Pat::Slice { .. } => pattern
                .children(&self.body.lists)
                .any(|child| self.extending_pattern(child)),
            _ => false,
        }
    }

    /// `let pat = init;`.
    fn lower_let(&mut self, pat: PatId, init: ExprId) {
        match self.body.pats[pat] {
            Pat::Bind { binding, sub: None } if self.types.pat_refs.get(pat).is_none() => {
                let local = self.binding_locals[binding];
                self.lower_into(init, &local.into());
                self.annotate_let_source(pat, local.into());
            }
            // A wildcard still checks a pointer's binder coercion. Merely
            // mentioning the source place would discard that static proof.
            Pat::Wild if self.types.reified.get(init).is_some() => {
                self.lower_operand(init);
            }
            // A coerced place transfers ownership even when its result is
            // discarded. Retain the written annotation's region requirements.
            Pat::Wild
                if self.types.unsizes.get(init).is_some()
                    && is_place(self.body, self.types, init) =>
            {
                let value = self.temp_for(init);
                self.annotate_let_source(pat, value.into());
            }
            // `let _ = place;` does not read the place, nor does a
            // closure capture it for that.
            Pat::Wild if is_place(self.body, self.types, init) => {
                let PatPlace::Place(place) = self.pat_place(init) else {
                    if self.types.let_regions.get(pat).is_some() {
                        self.errors.push(flux_hir::Diagnostic::new(self.pat_range(pat),
                            "lifetime annotations on uncaptured places in closures are not supported yet"));
                    }
                    return;
                };
                self.annotate_let_source(pat, place.clone());
                let range = self.range(init);
                let block = self.block();
                self.blocks[block.index()].0.push(Statement {
                    kind: StatementKind::PlaceMention(place),
                    range,
                });
            }
            _ => {
                let place = self.let_pattern_place(pat, init);

                self.match_irrefutable(pat, place, self.range(init));
            }
        }
    }

    fn let_pattern_place(&mut self, pat: PatId, init: ExprId) -> PatPlace {
        // A written ref binding extends the initializer's place just like an
        // explicit borrow in the initializer extends its operand.
        let extend = self.extending_pattern(pat);
        let saved = std::mem::replace(&mut self.extending, extend);
        let place = self.pat_place(init);
        self.extending = saved;
        self.annotate_pat_source(pat, &place);
        place
    }

    /// `let pat = init else { .. };`: the bindings if `init` matches,
    /// else the block, which diverges.
    fn lower_let_else(
        &mut self,
        pat: PatId,
        init: ExprId,
        else_branch: ExprId,
        scope: usize,
        at: usize,
    ) {
        let range = self.range(init);
        let place = self.let_pattern_place(pat, init);
        let (_, after) = self
            .extend_at
            .expect("let initializer has an extension scope");
        let otherwise = self.new_block();
        let matched = self.new_block();
        for exit in self.test(pat, place, otherwise, range) {
            self.current = Some(exit.block);
            self.bind_all(&exit.binds, range);
            self.goto(matched, range);
        }
        // On failure, the short-lived initializer temporaries drop first,
        // then those whose lifetime would have been extended on success.
        self.current = Some(otherwise);
        let temps = self.scopes.len() - 1;
        self.leave_scopes(temps, false, range);
        let extended: Vec<_> = self.scopes[scope].locals[at..after].to_vec();
        for (local, origin) in extended.into_iter().rev() {
            self.end_local(local, origin, true, false, range);
        }
        self.lower_operand(else_branch);
        if self.current.is_some() {
            self.terminate(TerminatorKind::Unreachable, range);
        }
        self.current = Some(matched);
    }

    /// Binds the bindings of `pat`, which matches the value in `place`
    /// whatever it is.
    fn match_irrefutable(&mut self, pat: PatId, place: PatPlace, range: TextRange) {
        if !self.tests(pat) {
            // Nothing to test, so nowhere to fail to.
            let here = self.block();
            for exit in self.test(pat, place, here, range) {
                self.bind_all(&exit.binds, range);
            }
            return;
        }
        let never = self.new_block();
        let matched = self.new_block();
        for exit in self.test(pat, place, never, range) {
            self.current = Some(exit.block);
            self.bind_all(&exit.binds, range);
            self.goto(matched, range);
        }
        self.current = Some(never);
        self.terminate(TerminatorKind::Unreachable, range);
        self.current = Some(matched);
    }

    /// Whether matching `pat` tests anything: which variant an enum
    /// holds, or what a value is.
    fn tests(&self, pat: PatId) -> bool {
        let pattern = self
            .types
            .resolved_patterns
            .get(pat)
            .unwrap_or(&self.body.pats[pat]);
        match pattern {
            Pat::Expr(_) | Pat::Range { .. } | Pat::Or(_) => true,
            Pat::TupleStruct { strukt, .. } | Pat::Record { strukt, .. } | Pat::Unit(strukt, _)
                if self.items.structs[*strukt].variant_count() > 1 =>
            {
                true
            }
            data => data
                .children(&self.body.lists)
                .any(|child| self.tests(child)),
        }
    }

    /// A local for each binding in `pat`, in the innermost block's scope.
    fn declare_bindings(&mut self, pat: PatId) {
        let mut bindings = Vec::new();
        self.binding_pats(pat, &mut bindings);
        for (binding, range) in bindings {
            let scope = self
                .scopes
                .iter_mut()
                .rev()
                .find(|s| s.kind != ScopeKind::Temps)
                .expect("bodies have a scope");
            // Alternatives share the guard's let-chain bindings with the
            // arm body, but each evaluates and cleans up its own guard.
            let local = if let Some(&local) = self.binding_locals.get(binding) {
                local
            } else {
                let data = &self.body.bindings[binding];
                let ty = self
                    .types
                    .binding_types
                    .get(binding)
                    .copied()
                    .unwrap_or(Ty::ERROR);
                let local = self.locals.alloc(LocalDecl {
                    ty,
                    kind: LocalKind::User {
                        name: data.name,
                        mutable: data.mutable,
                    },
                });
                self.binding_locals.insert(binding, local);
                self.binding_ranges.insert(binding, range);
                scope.bindings.push(binding);
                local
            };
            scope.locals.push((local, range));
        }
    }

    /// Preserve the relative order of guard temporaries and shared bindings
    /// when scheduling the arm's cleanup.
    fn merge_guard_scopes(
        &mut self,
        first_binding: usize,
        alternatives: Vec<Vec<(Local, TextRange)>>,
    ) {
        let scope = self.scopes.last_mut().expect("arm scope");
        let bindings: Vec<_> = scope.bindings[first_binding..]
            .iter()
            .map(|&binding| (self.binding_locals[binding], self.binding_ranges[binding]))
            .collect();
        let mut between = vec![Vec::new(); bindings.len() + 1];
        for locals in alternatives {
            let mut next = 0;
            for (local, range) in locals {
                if bindings
                    .get(next)
                    .is_some_and(|&(binding, _)| binding == local)
                {
                    next += 1;
                } else {
                    between[next].push((local, range));
                }
            }
            debug_assert_eq!(next, bindings.len());
        }
        for (mut temps, binding) in between
            .into_iter()
            .zip(bindings.into_iter().map(Some).chain([None]))
        {
            scope.locals.append(&mut temps);
            scope.locals.extend(binding);
        }
    }

    /// The bindings in `pat`, each once with its first pattern's range.
    fn binding_pats(&self, pat: PatId, out: &mut Vec<(BindingId, TextRange)>) {
        if let Pat::Bind { binding, .. } = self.body.pats[pat]
            && !out.iter().any(|&(b, _)| b == binding)
        {
            out.push((binding, self.pat_range(pat)));
        }
        for child in self.body.pats[pat].children(&self.body.lists) {
            self.binding_pats(child, out);
        }
    }

    /// Tests whether the value in `place` matches `pat`, going to `fail`
    /// if it does not, and gives where control goes if it does: one exit
    /// per way of matching, more than one for an or-pattern, each with
    /// the places its bindings bind. Tests read only the parts of the
    /// place they look at, at `range`, the scrutinee.
    fn test(
        &mut self,
        pat: PatId,
        place: PatPlace,
        fail: BasicBlock,
        range: TextRange,
    ) -> Vec<Exit> {
        let mut place = place;
        for _ in 0..self.types.pat_derefs.get(pat).copied().unwrap_or(0) {
            place = place.deref();
        }
        let here = |b: &mut Self| {
            vec![Exit {
                block: b.block(),
                binds: Vec::new(),
                resume: fail,
            }]
        };
        let body = self.body;
        let pattern = self
            .types
            .resolved_patterns
            .get(pat)
            .unwrap_or(&body.pats[pat]);
        match pattern {
            Pat::ProjectedVariant { .. } => unreachable!("pattern checked before MIR lowering"),
            Pat::Missing | Pat::Wild => here(self),
            Pat::Bind { binding, sub } => {
                let mut exits = match sub {
                    Some(sub) => self.test(*sub, place.clone(), fail, range),
                    None => here(self),
                };
                // As rustc, after the subpattern's: `x @ Some(y)` moves
                // `y` out before `x` would take the whole.
                let place = self.resolve(place, range);
                for exit in &mut exits {
                    exit.binds.push((
                        *binding,
                        place.clone(),
                        self.types.pat_refs.get(pat).copied(),
                    ));
                }
                exits
            }
            Pat::Tuple { pats, rest } => {
                let count = flux_solve::fields(&self.typed.sigs, self.pat_place_ty(&place))
                    .map_or(0, |f| f.len());
                let parts = positions(&self.body.lists[*pats], *rest, count)
                    .map(|(i, p)| (p, place.field(i)))
                    .collect();
                self.test_all(parts, fail, range)
            }
            Pat::TupleStruct {
                strukt,
                variant,
                pats,
                rest,
            } => {
                let place = self.test_variant(*strukt, *variant, place, fail, range);
                let count = self.items.structs[*strukt].variant(*variant).fields.len();
                let parts = positions(&self.body.lists[*pats], *rest, count)
                    .map(|(i, p)| (p, place.field(i)))
                    .collect();
                self.test_all(parts, fail, range)
            }
            Pat::Record {
                strukt,
                variant,
                fields,
                ..
            } => {
                let place = self.test_variant(*strukt, *variant, place, fail, range);
                let parts = self.body.lists[*fields]
                    .iter()
                    .map(|&(name, p)| (p, place.field(self.struct_field(*strukt, *variant, name))))
                    .collect();
                self.test_all(parts, fail, range)
            }
            Pat::Unit(strukt, variant) => {
                self.test_variant(*strukt, *variant, place, fail, range);
                here(self)
            }
            Pat::Expr(expr) => {
                let place = self.resolve(place, range);
                self.note_test(&place);
                if let Expr::Literal(Literal::ByteStr(bytes)) = &body.exprs[*expr] {
                    self.byte_string_test(place, bytes, fail, range);
                } else if let Expr::Literal(Literal::Bool(value)) = body.exprs[*expr] {
                    let ok = self.new_block();
                    let (on_false, otherwise) = if value { (fail, ok) } else { (ok, fail) };
                    self.terminate(
                        TerminatorKind::SwitchInt {
                            discr: Operand::Copy(place),
                            targets: vec![(0, on_false)],
                            otherwise,
                            variants: None,
                        },
                        range,
                    );
                    self.current = Some(ok);
                } else if let Some(&eq) = self.types.overloads.get(*expr) {
                    // A string is compared by `<str as PartialEq>::eq`, as
                    // rustc's MIR does.
                    let value = self.lower_operand(*expr);
                    self.str_eq_test(eq, place, value, fail, range);
                } else {
                    let value = self.lower_operand(*expr);
                    let ty = self.expr_ty(*expr);
                    if matches!(
                        ty.kind(),
                        TyKind::Adt(..) | TyKind::Tuple(_) | TyKind::Array(..)
                    ) || flux_ty::slice_pattern_element(ty).is_some()
                    {
                        let constant = self.temp(ty);
                        self.assign(&constant.into(), Rvalue::Use(value), range);
                        self.structural_constant_test(place, constant.into(), ty, fail, range);
                    } else {
                        self.compare(BinOp::Eq, place, value, fail, range);
                    }
                }
                here(self)
            }
            Pat::Range {
                start,
                end,
                inclusive,
            } => {
                let place = self.resolve(place, range);
                self.note_test(&place);
                if let Some(start) = start {
                    let value = self.lower_operand(*start);
                    self.compare(BinOp::Ge, place.clone(), value, fail, range);
                }
                if let Some(end) = end {
                    let value = self.lower_operand(*end);
                    let op = if *inclusive { BinOp::Le } else { BinOp::Lt };
                    self.compare(op, place, value, fail, range);
                }
                here(self)
            }
            Pat::Or(alternatives) => {
                // Disjoint, exhaustive boolean literals have one way of
                // matching any particular value, with no bindings. Share
                // their continuation instead of multiplying the exits of
                // every subsequent field (2^n for n boolean columns).
                // A failed guard can skip both alternatives: the other
                // literal cannot match. Keep the read, including captures
                // and initialization/borrow checks, even though both switch
                // targets are the same. Overlapping alternatives must retain
                // separate exits, since a guard can run again for each.
                let boolean = |pat| match body.pats[pat] {
                    Pat::Expr(expr) => match body.exprs[expr] {
                        Expr::Literal(Literal::Bool(value)) => Some(value),
                        _ => None,
                    },
                    _ => None,
                };
                if let [a, b] = &self.body.lists[*alternatives][..]
                    && let (Some(av), Some(bv)) = (boolean(*a), boolean(*b))
                    && av != bv
                    && self.types.pat_derefs.get(*a) == self.types.pat_derefs.get(*b)
                {
                    // Match ergonomics records implicit dereferences on the
                    // literal children, not on the or-pattern itself.
                    for _ in 0..self.types.pat_derefs.get(*a).copied().unwrap_or(0) {
                        place = place.deref();
                    }
                    let place = self.resolve(place, range);
                    self.note_test(&place);
                    let ok = self.new_block();
                    self.terminate(
                        TerminatorKind::SwitchInt {
                            discr: Operand::Copy(place),
                            targets: vec![(0, ok)],
                            otherwise: ok,
                            variants: None,
                        },
                        range,
                    );
                    self.current = Some(ok);
                    return here(self);
                }
                let mut exits = Vec::new();
                for (i, &alt) in self.body.lists[*alternatives].iter().enumerate() {
                    let last = i + 1 == alternatives.len();
                    let next = if last { fail } else { self.new_block() };
                    exits.extend(self.test(alt, place.clone(), next, range));
                    self.current = (!last).then_some(next);
                }
                exits
            }
            Pat::Ref { pat: inner, .. } => self.test(*inner, place.deref(), fail, range),
            Pat::Slice {
                prefix,
                slice,
                suffix,
            } => self.test_slice(
                &self.body.lists[*prefix],
                *slice,
                &self.body.lists[*suffix],
                place,
                fail,
                range,
            ),
        }
    }

    /// A byte literal tests slice length before reading its bytes. Arrays
    /// already have the checked literal length, so need only element tests.
    fn byte_string_test(&mut self, place: Place, bytes: &[u8], fail: BasicBlock, range: TextRange) {
        let slice = matches!(self.place_ty(&place).kind(), TyKind::Ref(_, pointee) if matches!(pointee.kind(), TyKind::Slice(_)));
        let place = place.deref();
        if slice {
            let len = self.temp(Ty::int(IntTy::Usize));
            self.assign(
                &len.into(),
                Rvalue::Len {
                    place: place.clone(),
                    borrows: false,
                },
                range,
            );
            self.compare(
                BinOp::Eq,
                len.into(),
                Operand::Const(Constant::int(bytes.len() as i128, IntTy::Usize)),
                fail,
                range,
            );
        }
        for (offset, &byte) in bytes.iter().enumerate() {
            let element = place.project(ProjectionElem::ConstantIndex {
                offset: offset as u32,
                min_length: bytes.len() as u32,
                from_end: false,
            });
            self.compare(
                BinOp::Eq,
                element,
                Operand::Const(Constant::int(i128::from(byte), IntTy::U8)),
                fail,
                range,
            );
        }
    }

    /// `[a, b, .., z]` on an array or slice in `place`: a slice's length
    /// is tested first (`== 3`, or `>= 3` with `..`), then the elements,
    /// each a place of its own at a constant index from the start or,
    /// after `..`, from the end, as rustc's. `rest @ ..` binds the part
    /// between them.
    fn test_slice(
        &mut self,
        prefix: &[PatId],
        slice: Option<PatId>,
        suffix: &[PatId],
        place: PatPlace,
        fail: BasicBlock,
        range: TextRange,
    ) -> Vec<Exit> {
        let usize = IntTy::Usize;
        let (p, s) = (prefix.len() as u32, suffix.len() as u32);
        // An array's length is known: its elements are counted from the
        // start.
        let array_len = match self.pat_place_ty(&place).kind() {
            TyKind::Array(_, n) => Some(n.as_usize().unwrap_or(0) as u32),
            _ => None,
        };
        // Neither the length (`[..]` matches any) nor wildcards read the
        // place, which a closure need not capture then.
        let wild = |pat: &PatId| matches!(self.body.pats[*pat], Pat::Wild | Pat::Missing);
        let any_len = prefix.is_empty() && suffix.is_empty() && slice.is_some();
        if (array_len.is_some() || any_len) && prefix.iter().chain(&slice).chain(suffix).all(wild) {
            return vec![Exit {
                block: self.block(),
                binds: Vec::new(),
                resume: fail,
            }];
        }
        let place = self.resolve(place, range);
        if array_len.is_none() && !any_len {
            self.note_test(&place);
            let len = self.temp(Ty::int(usize));
            self.assign(
                &len.into(),
                Rvalue::Len {
                    place: place.clone(),
                    borrows: false,
                },
                range,
            );
            let op = if slice.is_some() {
                BinOp::Ge
            } else {
                BinOp::Eq
            };
            let count = Operand::Const(Constant::int(i128::from(p + s), usize));
            self.compare(op, len.into(), count, fail, range);
        }
        let min_length = array_len.unwrap_or(p + s);
        let at = |offset: u32, from_end: bool| {
            let (offset, from_end) = match array_len {
                Some(n) if from_end => (n - offset, false),
                _ => (offset, from_end),
            };
            PatPlace::Place(place.project(ProjectionElem::ConstantIndex {
                offset,
                min_length,
                from_end,
            }))
        };
        let mut parts = Vec::new();
        for (i, &pat) in prefix.iter().enumerate() {
            parts.push((pat, at(i as u32, false)));
        }
        for (j, &pat) in suffix.iter().enumerate() {
            parts.push((pat, at(s - j as u32, true)));
        }
        if let Some(rest) = slice {
            let part = match array_len {
                Some(n) => ProjectionElem::Subslice {
                    from: p,
                    to: n.saturating_sub(s),
                    from_end: false,
                },
                None => ProjectionElem::Subslice {
                    from: p,
                    to: s,
                    from_end: true,
                },
            };
            parts.push((rest, PatPlace::Place(place.project(part))));
        }
        self.test_all(parts, fail, range)
    }

    /// Tests the patterns of the parts of a value in turn. A part that
    /// fails resumes the alternatives of an or-pattern before it, so
    /// every way of matching is tried, in order.
    fn test_all(
        &mut self,
        parts: Vec<(PatId, PatPlace)>,
        fail: BasicBlock,
        range: TextRange,
    ) -> Vec<Exit> {
        let mut exits = vec![Exit {
            block: self.block(),
            binds: Vec::new(),
            resume: fail,
        }];
        for (pat, place) in parts {
            let mut next = Vec::new();
            for exit in exits {
                self.current = Some(exit.block);
                for sub in self.test(pat, place.clone(), exit.resume, range) {
                    let mut binds = exit.binds.clone();
                    binds.extend(sub.binds);
                    next.push(Exit {
                        block: sub.block,
                        binds,
                        resume: sub.resume,
                    });
                }
            }
            exits = next;
        }
        exits
    }

    /// Notes that a pattern of a `match` with guards tests `place`.
    fn note_test(&mut self, place: &Place) {
        if let Some(tested) = &mut self.tested {
            tested.push(place.clone());
        }
    }

    /// Tests that the enum in `place` holds variant `variant`; gives the
    /// place of that variant, or `place` itself for a struct.
    fn test_variant(
        &mut self,
        strukt: StructId,
        variant: u32,
        place: PatPlace,
        fail: BasicBlock,
        range: TextRange,
    ) -> PatPlace {
        let data = &self.items.structs[strukt];
        if !data.is_enum() {
            return place;
        }
        // A single-variant enum needs no discriminant read. If none of
        // its fields are read either, a closure need not capture it.
        let place = if data.variant_count() > 1 {
            let place = self.resolve(place, range);
            self.note_test(&place);
            let int = flux_ty::discriminant_ty(self.items, strukt);
            let discriminant = self.temp(Ty::int(int));
            self.assign(
                &discriminant.into(),
                Rvalue::Discriminant(place.clone()),
                range,
            );
            let ok = self.new_block();
            self.terminate(
                TerminatorKind::SwitchInt {
                    discr: Operand::Copy(discriminant.into()),
                    targets: vec![(u128::from(variant), ok)],
                    otherwise: fail,
                    variants: Some(strukt),
                },
                range,
            );
            self.current = Some(ok);
            PatPlace::Place(place)
        } else {
            place
        };
        // The fields of an only variant are captured without naming it.
        match place {
            PatPlace::Place(place) => PatPlace::Place(place.downcast(variant)),
            place @ PatPlace::Upvar(..) => place,
        }
    }

    /// The discriminant of variant `variant` of enum `strukt`: a literal's
    /// value, or the constant of an expression plus the variants since.
    fn variant_discriminant(
        &mut self,
        strukt: StructId,
        variant: u32,
        range: TextRange,
    ) -> Operand {
        let int = flux_ty::discriminant_ty(self.items, strukt);
        let variants = self.items.structs[strukt]
            .variants
            .as_ref()
            .expect("an enum");
        match variants[variant as usize].discriminant {
            flux_hir::Discriminant::Value(value) => Operand::Const(Constant::int(value, int)),
            flux_hir::Discriminant::Const { konst, offset } => {
                let value = Operand::Const(Constant::Item {
                    id: konst,
                    args: Ty::list(&[]),
                    ty: Ty::int(int),
                });
                if offset == 0 {
                    return value;
                }
                let sum = self.temp(Ty::int(int));
                let offset = Operand::Const(Constant::int(i128::from(offset), int));
                self.assign(
                    &sum.into(),
                    Rvalue::BinaryOp(BinOp::Add, value, offset),
                    range,
                );
                Operand::Copy(sum.into())
            }
        }
    }

    /// Goes on if `place op value`, else to `fail`.
    /// Compare constant patterns field by field. Aggregate equality is not a
    /// scalar MIR operation, and user PartialEq code must never define a test.
    fn structural_constant_test(
        &mut self,
        place: Place,
        constant: Place,
        ty: Ty,
        fail: BasicBlock,
        range: TextRange,
    ) {
        if let Some(element) = flux_ty::slice_pattern_element(ty) {
            self.slice_constant_test(place, constant, element, fail, range);
        } else if let TyKind::Adt(adt, _) = ty.kind()
            && self.items.structs[adt.strukt].is_enum()
        {
            let int = Ty::int(flux_ty::discriminant_ty(self.items, adt.strukt));
            let actual = self.temp(int);
            let expected = self.temp(int);
            self.assign(&actual.into(), Rvalue::Discriminant(place.clone()), range);
            self.assign(
                &expected.into(),
                Rvalue::Discriminant(constant.clone()),
                range,
            );
            self.compare(
                BinOp::Eq,
                actual.into(),
                Operand::Copy(expected.into()),
                fail,
                range,
            );
            let variants = flux_solve::variants(&self.typed.sigs, ty).expect("an enum");
            let join = self.new_block();
            let mut targets = Vec::new();
            for _ in &variants {
                targets.push(self.new_block());
            }
            self.terminate(
                TerminatorKind::SwitchInt {
                    discr: Operand::Copy(actual.into()),
                    targets: targets
                        .iter()
                        .enumerate()
                        .map(|(i, &block)| (i as u128, block))
                        .collect(),
                    otherwise: fail,
                    variants: Some(adt.strukt),
                },
                range,
            );
            for (index, (fields, block)) in variants.into_iter().zip(targets).enumerate() {
                self.current = Some(block);
                for (field, &field_ty) in fields.iter().enumerate() {
                    self.structural_constant_test(
                        place.clone().downcast(index as u32).field(field as u32),
                        constant.clone().downcast(index as u32).field(field as u32),
                        field_ty,
                        fail,
                        range,
                    );
                }
                self.goto(join, range);
            }
            self.current = Some(join);
        } else if let TyKind::Array(elem, len) = ty.kind() {
            let len = len.as_usize().expect("checked structural array") as u32;
            for offset in 0..len {
                let index = ProjectionElem::ConstantIndex {
                    offset,
                    min_length: len,
                    from_end: false,
                };
                self.structural_constant_test(
                    place.project(index),
                    constant.project(index),
                    elem,
                    fail,
                    range,
                );
            }
        } else if let Some(fields) = flux_solve::fields(&self.typed.sigs, ty) {
            for (index, &field) in fields.iter().enumerate() {
                self.structural_constant_test(
                    place.field(index as u32),
                    constant.field(index as u32),
                    field,
                    fail,
                    range,
                );
            }
        } else {
            self.compare(BinOp::Eq, place, Operand::Copy(constant), fail, range);
        }
    }

    /// Tests equal-length slices element by element, including at compile time.
    fn slice_constant_test(
        &mut self,
        place: Place,
        constant: Place,
        element: Ty,
        fail: BasicBlock,
        range: TextRange,
    ) {
        let place = place.deref();
        let constant = constant.deref();
        let usize = Ty::int(IntTy::Usize);
        let length = self.temp(usize);
        let expected_length = self.temp(usize);
        for (slice, len) in [(place.clone(), length), (constant.clone(), expected_length)] {
            self.assign(
                &len.into(),
                Rvalue::Len {
                    place: slice,
                    borrows: false,
                },
                range,
            );
        }
        self.compare(
            BinOp::Eq,
            length.into(),
            Operand::Copy(expected_length.into()),
            fail,
            range,
        );
        let index = self.temp(usize);
        self.assign(
            &index.into(),
            Rvalue::Use(Operand::Const(Constant::int(0, IntTy::Usize))),
            range,
        );
        let next = self.new_block();
        let done = self.new_block();
        self.goto(next, range);
        self.current = Some(next);
        self.compare(
            BinOp::Lt,
            index.into(),
            Operand::Copy(length.into()),
            done,
            range,
        );
        let elem = ProjectionElem::Index(index);
        self.structural_constant_test(
            place.project(elem),
            constant.project(elem),
            element,
            fail,
            range,
        );
        self.assign(
            &index.into(),
            Rvalue::BinaryOp(
                BinOp::Add,
                Operand::Copy(index.into()),
                Operand::Const(Constant::int(1, IntTy::Usize)),
            ),
            range,
        );
        self.goto(next, range);
        self.current = Some(done);
    }

    fn compare(
        &mut self,
        op: BinOp,
        place: Place,
        value: Operand,
        fail: BasicBlock,
        range: TextRange,
    ) {
        let holds = self.temp(Ty::BOOL);
        self.assign(
            &holds.into(),
            Rvalue::BinaryOp(op, Operand::Copy(place), value),
            range,
        );
        let ok = self.new_block();
        self.terminate(
            TerminatorKind::SwitchInt {
                discr: Operand::Copy(holds.into()),
                targets: vec![(0, fail)],
                otherwise: ok,
                variants: None,
            },
            range,
        );
        self.current = Some(ok);
    }

    /// Goes on if the `&str` in `place` equals `value`, to `fail` if not.
    fn str_eq_test(
        &mut self,
        eq: flux_ty::Instance,
        place: Place,
        value: Operand,
        fail: BasicBlock,
        range: TextRange,
    ) {
        let holds = self.temp(Ty::BOOL);
        let args = vec![Operand::Copy(place), value];
        self.call(eq.function, eq.args, args, &holds.into(), range);
        let ok = self.new_block();
        self.terminate(
            TerminatorKind::SwitchInt {
                discr: Operand::Copy(holds.into()),
                targets: vec![(0, fail)],
                otherwise: ok,
                variants: None,
            },
            range,
        );
        self.current = Some(ok);
    }

    /// Binds `binding` to the value in `place`, or a reference to it, at
    /// the binding. A move out of what may not be moved out of is at
    /// `scrutinee`, where rustc reports it.
    fn bind(
        &mut self,
        binding: BindingId,
        place: Place,
        by_ref: Option<Mutability>,
        scrutinee: TextRange,
    ) {
        let local = self.binding_locals[binding];
        let mut range = self
            .binding_ranges
            .get(binding)
            .copied()
            .unwrap_or_default();
        let rvalue = match by_ref {
            Some(mutability) => Rvalue::Ref {
                raw: false,
                mutability,
                place,
                two_phase: false,
            },
            None => {
                let operand = self.read(place.clone());
                if let Operand::Move(_) = operand
                    && (place.has_deref() || self.in_drop_owner(&place))
                {
                    range = scrutinee;
                }
                Rvalue::Use(operand)
            }
        };
        self.assign(&local.into(), rvalue, range);
    }

    fn bind_all(&mut self, binds: &[(BindingId, Place, Option<Mutability>)], scrutinee: TextRange) {
        for (binding, place, by_ref) in binds {
            self.bind(*binding, place.clone(), *by_ref, scrutinee);
        }
    }

    /// Whether `place` is inside a value whose type has a `Drop` impl.
    fn in_drop_owner(&self, place: &Place) -> bool {
        (0..place.projection.len()).any(|len| {
            let base = Place {
                local: place.local,
                projection: place.projection.prefix(len),
            };
            matches!(
                self.place_ty(&base).kind(),
                TyKind::Adt(adt, _)
                    if flux_solve::traits::drop_impl(self.items, &self.typed.sigs, adt.strukt).is_some()
            )
        })
    }

    /// Whether binding `binding` takes a value that is not `Copy`, which
    /// a guard must not move: it reads the place instead.
    fn binds_value(&self, binding: BindingId) -> bool {
        let ty = self.locals[self.binding_locals[binding]].ty;
        !flux_solve::traits::is_copy(self.items, &self.typed.sigs, &self.env, ty)
    }

    /// `match scrutinee { arms }`: each arm's pattern is tested in turn,
    /// then its guard; the first that matches binds and runs its body.
    fn lower_match(
        &mut self,
        scrutinee: ExprId,
        arms: &[MatchArm],
        dest: &Place,
        range: TextRange,
    ) {
        let at = self.range(scrutinee);
        let place = self.pat_place(scrutinee);
        let join = self.new_block();
        let guarded = arms.iter().any(|arm| arm.guard.is_some());
        let mut tested = Vec::new();
        let mut guards = Vec::new();
        let left = self.lower_switch_match_prefix(arms, &place, dest, join, at, range);
        if left.len() < arms.len()
            && let PatPlace::Place(place) = &place
        {
            let derefs = self.types.pat_derefs.get(arms[0].pat).copied();
            tested.push((0..derefs.unwrap_or(0)).fold(place.clone(), |place, _| place.deref()));
        }
        let arms = left;
        for arm in arms {
            let next = self.new_block();
            self.scoped(ScopeKind::Block, range, |b| {
                b.declare_bindings(arm.pat);
                let first_guard_binding = b.scopes.last().expect("arm scope").bindings.len();
                let mut guard_scopes = Vec::new();
                b.tested = guarded.then(Vec::new);
                let exits = b.test(arm.pat, place.clone(), next, at);
                tested.extend(b.tested.take().unwrap_or_default());
                let body = b.new_block();
                for exit in exits {
                    b.current = Some(exit.block);
                    if let Some(guard) = arm.guard {
                        let (later, now): (Vec<_>, Vec<_>) =
                            exit.binds
                                .iter()
                                .cloned()
                                .partition(|(binding, _, by_ref)| {
                                    by_ref.is_none() && b.binds_value(*binding)
                                });
                        // The guard can read mutable pattern bindings but
                        // cannot move or mutate through them. Keep those
                        // temporary loans separate from the arm's bindings:
                        // a loan returned by the arm starts only after the
                        // guard succeeds.
                        let mut guard_locals = Vec::new();
                        for &(binding, _, by_ref) in &now {
                            if by_ref == Some(Mutability::Mut) {
                                let arm_local = b.binding_locals[binding];
                                let guard_local = b.locals.alloc(b.locals[arm_local].clone());
                                b.binding_locals.insert(binding, guard_local);
                                guard_locals.push((binding, arm_local, guard_local));
                            }
                        }
                        b.bind_all(&now, at);
                        for (binding, place, _) in &later {
                            b.guard_places.insert(*binding, place.clone());
                        }
                        let guard_range = b.range(guard);
                        let pass = b.new_block();
                        let failed = b.new_block();
                        let outer = b.guard_bindings.len();
                        b.guard_bindings
                            .extend(exit.binds.iter().map(|&(binding, _, _)| binding));
                        let entry = b.block();
                        let from = b.blocks[entry.index()].0.len();
                        let first = b.blocks.len();
                        let guard_start = b.scopes.last().expect("arm scope").locals.len();
                        if b.has_let(guard) {
                            b.lower_condition(guard, pass, failed);
                        } else {
                            let cond =
                                b.scoped(ScopeKind::Temps, guard_range, |b| b.lower_operand(guard));
                            b.terminate(
                                TerminatorKind::SwitchInt {
                                    discr: cond,
                                    targets: vec![(0, failed)],
                                    otherwise: pass,
                                    variants: None,
                                },
                                guard_range,
                            );
                        }
                        guards.push(GuardCode {
                            entry,
                            from,
                            blocks: first..b.blocks.len(),
                            pass,
                            values: exit
                                .binds
                                .iter()
                                .filter(|(_, _, by_ref)| by_ref.is_none())
                                .map(|(binding, place, _)| {
                                    let deferred = later.iter().any(|(b, ..)| b == binding);
                                    let name = deferred.then(|| b.body.bindings[*binding].name);
                                    (place.clone(), name)
                                })
                                .collect(),
                            fixed: now
                                .iter()
                                .map(|(binding, _, _)| b.binding_locals[*binding])
                                .collect(),
                        });
                        b.guard_bindings.truncate(outer);
                        for (binding, _, _) in &later {
                            b.guard_places.remove(*binding);
                        }
                        // What the guard saw is bound again if another
                        // way of matching is tried.
                        b.current = Some(failed);
                        let guard_end = b.scopes.last().expect("arm scope").locals.len();
                        for i in (guard_start..guard_end).rev() {
                            let (local, origin) = b.scopes.last().expect("arm scope").locals[i];
                            b.end_local(local, origin, true, true, guard_range);
                        }
                        if guard_start != guard_end {
                            let scope = b.scopes.last_mut().expect("arm scope");
                            guard_scopes.push(scope.locals.split_off(guard_start));
                        }
                        for &(binding, _, _) in &now {
                            let local = b.binding_locals[binding];
                            let block = b.block();
                            b.blocks[block.index()].0.push(Statement {
                                kind: StatementKind::StorageDead(local),
                                range: guard_range,
                            });
                        }
                        b.goto(exit.resume, guard_range);
                        b.current = Some(pass);
                        // The place matched stays borrowed until the guard
                        // passes, whether the arm uses it or not.
                        if let PatPlace::Place(place) = &place
                            && (!tested.is_empty() || exit.binds.iter().any(|b| b.2.is_none()))
                        {
                            b.blocks[pass.index()].0.push(Statement {
                                kind: StatementKind::PlaceMention(place.clone()),
                                range: guard_range,
                            });
                        }
                        for (binding, arm_local, guard_local) in guard_locals {
                            b.binding_locals.insert(binding, arm_local);
                            let block = b.block();
                            b.blocks[block.index()].0.push(Statement {
                                kind: StatementKind::StorageDead(guard_local),
                                range: guard_range,
                            });
                        }
                        b.bind_all(&later, at);
                        for &(binding, ref place, by_ref) in &now {
                            if by_ref == Some(Mutability::Mut) {
                                b.bind(binding, place.clone(), by_ref, at);
                            }
                        }
                    } else {
                        b.bind_all(&exit.binds, at);
                    }
                    b.goto(body, range);
                }
                if !guard_scopes.is_empty() {
                    b.merge_guard_scopes(first_guard_binding, guard_scopes);
                }
                b.current = Some(body);
                // Arm temporaries drop before its pattern bindings. In older
                // editions this also bounds the tail of a block arm.
                b.scoped(ScopeKind::Temps, range, |b| {
                    b.value_depth = 1;
                    b.lower_into(arm.body, dest);
                });
            });
            self.goto(join, range);
            self.current = Some(next);
        }
        // Exhaustive: no value gets here.
        self.terminate(TerminatorKind::Unreachable, range);
        self.check_guards(&guards, &tested);
        self.current = Some(join);
    }

    /// Group a leading run of distinct integer literals, without
    /// effectful guards. [`crate::switches`] groups the tests of enums.
    fn lower_switch_match_prefix<'a>(
        &mut self,
        arms: &'a [MatchArm],
        place: &PatPlace,
        dest: &Place,
        join: BasicBlock,
        at: TextRange,
        range: TextRange,
    ) -> &'a [MatchArm] {
        const MIN_ARMS: usize = 16;
        if arms.len() < MIN_ARMS {
            return arms;
        }
        let derefs = self.types.pat_derefs.get(arms[0].pat).copied().unwrap_or(0);
        let scrutinee = (0..derefs).fold(place.clone(), |place, _| place.deref());
        let TyKind::Int(int) = self.pat_place_ty(&scrutinee).kind() else {
            return arms;
        };
        if int.bits() > 64 {
            return arms;
        }
        let mut cases = Vec::new();
        let mut seen = rustc_hash::FxHashSet::default();
        for arm in arms {
            if arm.guard.is_some_and(|guard| {
                !matches!(self.body.exprs[guard], Expr::Literal(Literal::Bool(true)))
            }) || self.types.pat_derefs.get(arm.pat).copied().unwrap_or(0) != derefs
            {
                break;
            }
            let pattern = self
                .types
                .resolved_patterns
                .get(arm.pat)
                .unwrap_or(&self.body.pats[arm.pat]);
            let value = match *pattern {
                Pat::Expr(expr)
                    if let Expr::Literal(Literal::Int { value, .. }) = self.body.exprs[expr]
                        && value <= int.max() =>
                {
                    value
                }
                _ => break,
            };
            if !seen.insert(value) {
                break;
            }
            cases.push(value);
        }
        if cases.len() < MIN_ARMS {
            return arms;
        }
        let place = self.resolve(scrutinee, at);
        let otherwise = self.new_block();
        let targets: Vec<_> = cases
            .into_iter()
            .map(|value| (value, self.new_block()))
            .collect();
        self.terminate(
            TerminatorKind::SwitchInt {
                discr: Operand::Copy(place),
                targets: targets.clone(),
                otherwise,
                variants: None,
            },
            at,
        );
        for (arm, &(_, block)) in arms.iter().zip(&targets) {
            self.current = Some(block);
            self.scoped(ScopeKind::Block, range, |b| {
                b.scoped(ScopeKind::Temps, range, |b| {
                    b.value_depth = 1;
                    b.lower_into(arm.body, dest);
                });
            });
            self.goto(join, range);
        }
        self.current = Some(otherwise);
        &arms[targets.len()..]
    }

    /// Whether a condition is or has a `let`, in a chain of `&&`.
    fn has_let(&self, expr: ExprId) -> bool {
        match self.body.exprs[expr] {
            Expr::Let { .. } => true,
            Expr::Binary {
                op: BinaryOp::Logic(LogicOp::And),
                lhs,
                rhs,
            } => self.has_let(lhs) || self.has_let(rhs),
            _ => false,
        }
    }

    /// An `if` whose condition has `let`s. Their scrutinees'
    /// temporaries, and their bindings, live through the `then` branch,
    /// and are dropped before the `else` branch runs, as in edition
    /// 2024.
    fn lower_if_let(
        &mut self,
        condition: ExprId,
        then_branch: ExprId,
        else_branch: Option<ExprId>,
        dest: &Place,
        range: TextRange,
        legacy: bool,
    ) {
        let depth = self.scopes.len();
        for kind in [ScopeKind::Temps, ScopeKind::Block] {
            self.scopes.push(Scope {
                kind,
                locals: Vec::new(),
                operands: Vec::new(),
                bindings: Vec::new(),
            });
        }
        let then_block = self.new_block();
        let leave = self.new_block();
        let join = self.new_block();
        let saved = if legacy {
            self.temporary_scope_override
                .replace((self.scopes.len(), depth))
        } else {
            self.temporary_scope_override
        };
        self.lower_condition(condition, then_block, leave);
        self.temporary_scope_override = saved;
        self.current = Some(then_block);
        // The branch's tail temporaries drop before the condition's
        // bindings, even when pre-2024 block tails extend past their own
        // block's locals.
        self.scoped(ScopeKind::Temps, range, |b| b.lower_into(then_branch, dest));
        self.leave_scopes(depth, true, range);
        self.goto(join, range);
        self.current = Some(leave);
        if !legacy {
            self.leave_scopes(depth, true, range);
            self.pop_scopes(depth);
        }
        match else_branch {
            Some(else_branch) => self.lower_into(else_branch, dest),
            None => self.assign_unit(dest, range),
        }
        if legacy {
            self.leave_scopes(depth, true, range);
            self.pop_scopes(depth);
        }
        self.goto(join, range);
        self.current = Some(join);
    }

    /// Goes to `then` if `cond` holds, binding its `let`s' bindings,
    /// else to `otherwise`.
    fn lower_condition(&mut self, cond: ExprId, then: BasicBlock, otherwise: BasicBlock) {
        let range = self.range(cond);
        match self.body.exprs[cond] {
            Expr::Let { pat, expr } => {
                let at = self.range(expr);
                let place = self.pat_place(expr);
                self.declare_bindings(pat);
                for exit in self.test(pat, place, otherwise, at) {
                    self.current = Some(exit.block);
                    self.bind_all(&exit.binds, at);
                    self.goto(then, range);
                }
            }
            Expr::Binary {
                op: BinaryOp::Logic(LogicOp::And),
                lhs,
                rhs,
            } if self.has_let(cond) => {
                let middle = self.new_block();
                self.lower_condition(lhs, middle, otherwise);
                self.current = Some(middle);
                self.lower_condition(rhs, then, otherwise);
            }
            _ => {
                let value = self.scoped(ScopeKind::Temps, range, |b| b.lower_operand(cond));
                self.terminate(
                    TerminatorKind::SwitchInt {
                        discr: value,
                        targets: vec![(0, otherwise)],
                        otherwise: then,
                        variants: None,
                    },
                    range,
                );
            }
        }
    }

    /// `a && b` is `if a { b } else { false }`; `a || b` is
    /// `if a { true } else { b }`.
    fn lower_logic(
        &mut self,
        op: LogicOp,
        lhs: ExprId,
        rhs: ExprId,
        dest: &Place,
        range: TextRange,
    ) {
        let l = self.scoped(ScopeKind::Temps, range, |b| b.lower_operand(lhs));
        let rhs_block = self.new_block();
        let short_block = self.new_block();
        let join = self.new_block();
        let (on_false, on_true, short_value) = match op {
            LogicOp::And => (short_block, rhs_block, false),
            LogicOp::Or => (rhs_block, short_block, true),
        };
        self.terminate(
            TerminatorKind::SwitchInt {
                discr: l,
                targets: vec![(0, on_false)],
                otherwise: on_true,
                variants: None,
            },
            range,
        );
        self.current = Some(rhs_block);
        self.scoped(ScopeKind::Temps, range, |b| b.lower_into(rhs, dest));
        self.goto(join, range);
        self.current = Some(short_block);
        self.assign(
            dest,
            Rvalue::Use(Operand::Const(Constant::Bool(short_value))),
            range,
        );
        self.goto(join, range);
        self.current = Some(join);
    }

    /// `place = rhs` and `place op= rhs`. The right side is evaluated
    /// first, and the assignment itself carries the whole expression's
    /// range, where rustc reports assignment errors.
    fn lower_assign(&mut self, op: Option<ArithOp>, lhs: ExprId, rhs: ExprId, range: TextRange) {
        if op.is_none() && matches!(self.body.exprs[lhs], Expr::Tuple(_)) {
            // Evaluate the complete right side before evaluating any left
            // place. Each component moves from this temporary exactly once.
            let value = self.temp_for(rhs);
            self.lower_tuple_assign(lhs, value.into(), range);
            return;
        }
        if !is_place(self.body, self.types, lhs) {
            self.bug("an assignment to a value", range);
            return;
        }
        match op {
            None => {
                let value = self.lower_operand(rhs);
                let place = self.lower_place(lhs);
                if self.needs_drop(self.place_ty(&place)) {
                    // A whole binding's drop is its own, wherever it is.
                    let declared = self.scopes.iter().find_map(|scope| {
                        let found = scope.locals.iter().find(|&&(l, _)| l == place.local);
                        found
                            .filter(|_| place.projection.is_empty())
                            .map(|&(_, r)| r)
                    });
                    let drop_range = declared.unwrap_or_else(|| self.range(lhs));
                    self.drop_and_replace(&place, value, drop_range, range);
                } else {
                    self.assign(&place, Rvalue::Use(value), range);
                }
            }
            Some(arith) => {
                let r = self.lower_operand(rhs);
                let place = self.lower_place(lhs);
                let ty = self.place_ty(&place);
                let current = self.temp(ty);
                self.assign(
                    &current.into(),
                    Rvalue::Use(Operand::Copy(place.clone())),
                    range,
                );
                let rvalue = self.arith(arith, Operand::Copy(current.into()), r, ty, range);
                self.assign(&place, rvalue, range);
            }
        }
    }

    fn lower_tuple_assign(&mut self, lhs: ExprId, source: Place, range: TextRange) {
        if let Expr::Tuple(fields) = self.body.exprs[lhs] {
            let body = self.body;
            for (index, field) in body.lists[fields].iter().copied().enumerate() {
                self.lower_tuple_assign(field, source.clone().field(index as u32), range);
            }
        } else {
            let place = self.lower_place(lhs);
            let value = self.read(source);
            if self.needs_drop(self.place_ty(&place)) {
                self.drop_and_replace(&place, value, self.range(lhs), range);
            } else {
                self.assign(&place, Rvalue::Use(value), range);
            }
        }
    }

    /// Reports what the code of a `match`'s guards writes of the places its
    /// patterns test or bind. As in rustc, a guard sees a place bound by value
    /// through a shared reference, and may not replace a place tested, which
    /// later tests and bindings rely on. What it does before leaving for
    /// elsewhere (`return`) is not restricted.
    fn check_guards(&mut self, guards: &[GuardCode], tested: &[Place]) {
        // With a place behind a pointer, the pointer is not replaced either.
        let prefixes = |place: &Place| -> Vec<Place> {
            let derefs = place.projection.iter().enumerate();
            derefs
                .filter(|(_, e)| matches!(e, ProjectionElem::Deref | ProjectionElem::BoxDeref))
                .map(|(i, _)| Place {
                    local: place.local,
                    projection: place.projection.prefix(i),
                })
                .collect()
        };
        let mut kept: Vec<Place> = tested.to_vec();
        let values = guards.iter().flat_map(|g| g.values.iter().map(|(p, _)| p));
        for place in tested.iter().chain(values) {
            kept.extend(prefixes(place));
        }
        let mut found = Vec::new();
        for guard in guards {
            for (write, place, range) in self.guard_writes_of(guard) {
                let start = match write {
                    GuardWrite::Assign => "assign to",
                    GuardWrite::Borrow => "borrow",
                };
                let immutable = match write {
                    GuardWrite::Assign => ", as it is immutable for the pattern guard",
                    GuardWrite::Borrow => " as mutable, as it is immutable for the pattern guard",
                };
                // Through the binding itself, whatever it is kept in.
                let binding = guard
                    .values
                    .iter()
                    .find_map(|(value, name)| {
                        let within = value.local == place.local
                            && place.projection.starts_with(&value.projection);
                        within.then_some(((*name)?, value.projection.len()))
                    })
                    .or_else(|| match self.locals[place.local].kind {
                        LocalKind::User { name, .. } if guard.fixed.contains(&place.local) => {
                            Some((name, 0))
                        }
                        _ => None,
                    });
                if let Some((name, len)) = binding {
                    if !self.through_pointer(&place, len) {
                        let star = match place.projection.get(len) {
                            Some(ProjectionElem::Deref | ProjectionElem::BoxDeref) => "*",
                            _ => "",
                        };
                        let message = format!("cannot {start} `{star}{name}`{immutable}");
                        if !self.errors.iter().any(|e| e.range == range) {
                            self.errors.push(flux_hir::Diagnostic::new(range, message));
                        }
                    }
                    continue;
                }
                let words = if (guard.values.iter())
                    .any(|(value, _)| self.guard_conflict(write, &place, value, true))
                {
                    match write {
                        GuardWrite::Assign => ("assign to", "because it is borrowed"),
                        GuardWrite::Borrow => (
                            "borrow",
                            "as mutable because it is also borrowed as immutable",
                        ),
                    }
                } else if (kept.iter()).any(|kept| self.guard_conflict(write, &place, kept, false))
                {
                    match write {
                        GuardWrite::Assign => ("assign", "in match guard"),
                        GuardWrite::Borrow => ("mutably borrow", "in match guard"),
                    }
                } else {
                    continue;
                };
                found.push((range, words.0, place, words.1));
            }
        }
        // An or-pattern's alternatives each have a copy of the guard.
        for write in found {
            if !self.guard_writes.contains(&write) {
                self.guard_writes.push(write);
            }
        }
    }

    /// The writes in a guard's code after which it may still hold.
    fn guard_writes_of(&self, guard: &GuardCode) -> Vec<(GuardWrite, Place, TextRange)> {
        let blocks: Vec<usize> = std::iter::once(guard.entry.index())
            .chain(guard.blocks.clone().filter(|&b| b != guard.entry.index()))
            .collect();
        let mut reaches = rustc_hash::FxHashSet::default();
        reaches.insert(guard.pass.index());
        loop {
            let before = reaches.len();
            for &block in blocks.iter().rev() {
                if let Some(terminator) = &self.blocks[block].1
                    && (terminator.kind.successors()).any(|next| reaches.contains(&next.index()))
                {
                    reaches.insert(block);
                }
            }
            if reaches.len() == before {
                break;
            }
        }
        let mut writes = Vec::new();
        for block in blocks {
            if !reaches.contains(&block) {
                continue;
            }
            let (statements, terminator) = &self.blocks[block];
            let from = if block == guard.entry.index() {
                guard.from
            } else {
                0
            };
            for statement in &statements[from..] {
                let StatementKind::Assign(dest, value) = &statement.kind else {
                    continue;
                };
                if let Rvalue::Ref {
                    mutability: Mutability::Mut,
                    place,
                    ..
                } = value
                {
                    writes.push((GuardWrite::Borrow, place.clone(), statement.range));
                }
                writes.push((GuardWrite::Assign, dest.clone(), statement.range));
            }
            if let Some(Terminator {
                kind: TerminatorKind::Call { dest, .. } | TerminatorKind::CallIndirect { dest, .. },
                range,
                ..
            }) = terminator
            {
                writes.push((GuardWrite::Assign, dest.clone(), *range));
            }
        }
        writes
    }

    /// Whether `place`, after its first `len` projections, goes through a
    /// pointer that does not own or exclusively borrow what it points to.
    fn through_pointer(&self, place: &Place, len: usize) -> bool {
        (len..place.projection.len()).any(|i| {
            let base = Place {
                local: place.local,
                projection: place.projection.prefix(i),
            };
            place.projection[i] == ProjectionElem::Deref
                && !matches!(self.place_ty(&base).kind(), TyKind::Ref(Mutability::Mut, _))
        })
    }

    /// Whether writing `written` changes `kept`: for a place bound by value
    /// (`deep`) any part of it, else only the place as a whole.
    fn guard_conflict(&self, write: GuardWrite, written: &Place, kept: &Place, deep: bool) -> bool {
        use ProjectionElem::{ConstantIndex, Field};
        if written.local != kept.local {
            return false;
        }
        let disjoint = written
            .projection
            .iter()
            .zip(&kept.projection)
            .any(|parts| match parts {
                (Field(a), Field(b)) => a != b,
                (
                    ConstantIndex {
                        offset: a,
                        from_end: false,
                        ..
                    },
                    ConstantIndex {
                        offset: b,
                        from_end: false,
                        ..
                    },
                ) => a != b,
                _ => false,
            });
        if disjoint {
            return false;
        }
        let (written_len, kept_len) = (written.projection.len(), kept.projection.len());
        if written_len > kept_len {
            return deep && !self.through_pointer(written, kept_len);
        }
        match write {
            // Replacing a reference changes nothing it points to.
            GuardWrite::Assign => !kept.projection[written_len..].contains(&ProjectionElem::Deref),
            GuardWrite::Borrow => !self.through_pointer(kept, written_len),
        }
    }

    fn arith(&mut self, op: ArithOp, l: Operand, r: Operand, ty: Ty, range: TextRange) -> Rvalue {
        let op = arithmetic_binop(op);
        if let (BinOp::Div | BinOp::Rem, Some(int)) = (op, ty.as_int()) {
            self.check_division(op, &l, &r, int, range);
        }
        Rvalue::BinaryOp(op, l, r)
    }

    /// Asserts that `r` is not zero and, for signed types, that `l / r` is
    /// not `MIN / -1`.
    fn check_division(
        &mut self,
        op: BinOp,
        l: &Operand,
        r: &Operand,
        int: IntTy,
        range: TextRange,
    ) {
        let (zero_msg, overflow_msg) = if op == BinOp::Div {
            (
                AssertMessage::DivisionByZero(l.clone()),
                AssertMessage::DivisionOverflow(l.clone(), r.clone()),
            )
        } else {
            (
                AssertMessage::RemainderByZero(l.clone()),
                AssertMessage::RemainderOverflow(l.clone(), r.clone()),
            )
        };
        // A constant divisor needs only the checks it could fail.
        let divisor = match r {
            Operand::Const(Constant::Int { bits, .. }) => Some(*bits),
            _ => None,
        };
        let minus_one = Constant::int(-1, int);
        if divisor.is_none() || divisor == Some(0) {
            let is_zero = self.temp(Ty::BOOL);
            let zero = Operand::Const(Constant::int(0, int));
            self.assign(
                &is_zero.into(),
                Rvalue::BinaryOp(BinOp::Eq, r.clone(), zero),
                range,
            );
            self.assert(Operand::Copy(is_zero.into()), false, zero_msg, range);
        }
        let may_be_minus_one = match (divisor, minus_one) {
            (Some(bits), Constant::Int { bits: m, .. }) => bits == m,
            _ => true,
        };
        if int.is_signed() && may_be_minus_one {
            let min = if int.bits() == 128 {
                i128::MIN
            } else {
                -(1i128 << (int.bits() - 1))
            };
            let is_minus_one = self.temp(Ty::BOOL);
            self.assign(
                &is_minus_one.into(),
                Rvalue::BinaryOp(BinOp::Eq, r.clone(), Operand::Const(minus_one)),
                range,
            );
            let is_min = self.temp(Ty::BOOL);
            let min = Operand::Const(Constant::int(min, int));
            self.assign(
                &is_min.into(),
                Rvalue::BinaryOp(BinOp::Eq, l.clone(), min),
                range,
            );
            let overflows = self.temp(Ty::BOOL);
            self.assign(
                &overflows.into(),
                Rvalue::BinaryOp(
                    BinOp::BitAnd,
                    Operand::Copy(is_minus_one.into()),
                    Operand::Copy(is_min.into()),
                ),
                range,
            );
            self.assert(Operand::Copy(overflows.into()), false, overflow_msg, range);
        }
    }

    fn assert(&mut self, cond: Operand, expected: bool, msg: AssertMessage, range: TextRange) {
        let next = self.new_block();
        self.terminate(
            TerminatorKind::Assert {
                cond,
                expected,
                msg,
                target: next,
            },
            range,
        );
        self.current = Some(next);
    }
}

/// The bytes of a string or byte string literal, as the value of the
/// `str` or array they are: an aggregate of `u8`s.
fn comparison_binop(op: CmpOp) -> BinOp {
    match op {
        CmpOp::Eq => BinOp::Eq,
        CmpOp::Ne => BinOp::Ne,
        CmpOp::Lt => BinOp::Lt,
        CmpOp::Le => BinOp::Le,
        CmpOp::Gt => BinOp::Gt,
        CmpOp::Ge => BinOp::Ge,
    }
}

fn arithmetic_binop(op: ArithOp) -> BinOp {
    match op {
        ArithOp::Add => BinOp::Add,
        ArithOp::Sub => BinOp::Sub,
        ArithOp::Mul => BinOp::Mul,
        ArithOp::Div => BinOp::Div,
        ArithOp::Rem => BinOp::Rem,
        ArithOp::Shl => BinOp::Shl,
        ArithOp::Shr => BinOp::Shr,
        ArithOp::BitXor => BinOp::BitXor,
        ArithOp::BitOr => BinOp::BitOr,
        ArithOp::BitAnd => BinOp::BitAnd,
    }
}

fn text_value(literal: &Literal) -> Option<crate::eval::Value> {
    let bytes: &[u8] = match literal {
        Literal::Str(text) => text.as_bytes(),
        Literal::ByteStr(bytes) => bytes,
        _ => return None,
    };
    let byte = |b: &u8| crate::eval::Value::Int {
        bits: u128::from(*b),
        ty: IntTy::U8,
    };
    Some(crate::eval::Value::Aggregate(
        bytes.iter().map(byte).collect(),
    ))
}

fn closure_types(typed: &TypedFile, owner: ClosureOwner) -> &InferenceResult {
    match owner {
        ClosureOwner::Function(f) => &typed.bodies[f],
        ClosureOwner::Const(c) => &typed.consts[c],
    }
}

fn closure_body(hir: &Hir, owner: ClosureOwner) -> (&flux_hir::Body, &flux_hir::BodySourceMap) {
    let (body, map) = match owner {
        ClosureOwner::Function(f) => hir.body(f),
        ClosureOwner::Const(c) => hir.const_body(c),
    }
    .expect("closures are in item bodies");
    (body, map)
}

fn closure_loc(hir: &Hir, owner: ClosureOwner) -> flux_hir::ItemLoc {
    match owner {
        ClosureOwner::Function(f) => hir.items.functions[f].loc,
        ClosureOwner::Const(c) => hir.items.consts[c].loc,
    }
}

fn closure_projections(
    hir: &Hir,
    typed: &TypedFile,
    owner: ClosureOwner,
) -> Vec<flux_ty::Projection> {
    match owner {
        ClosureOwner::Function(f) => flux_solve::traits::projections_of(&hir.items, &typed.sigs, f),
        ClosureOwner::Const(c) => flux_solve::traits::owner_projections(
            &hir.items,
            &typed.sigs,
            hir.items.consts[c].owner,
        ),
    }
}

fn closure_unsized_parameters(hir: &Hir, owner: ClosureOwner) -> Vec<bool> {
    match owner {
        ClosureOwner::Function(f) => {
            let data = &hir.items.functions[f];
            flux_solve::unsized_params(&hir.items, data.owner, &data.generics)
        }
        ClosureOwner::Const(c) => flux_solve::unsized_params(
            &hir.items,
            hir.items.consts[c].owner,
            &flux_hir::Generics::default(),
        ),
    }
}
