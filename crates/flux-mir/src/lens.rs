//! The values of the constants array lengths name (`[u8; N]`), which
//! type checking needs before it infers the bodies that use them, and
//! which evaluating needs MIR: so [`check_file`] gives type checking a
//! function that infers the constants and the `const fn`s they call,
//! builds their MIR and evaluates them, as rustc's queries do.

use std::sync::Arc;

use crate::FunctionBodies;
use crate::imported::{ImportedMir, SharedMir};
use flux_arena::ArenaMap;
use flux_hir::{ConstId, Diagnostic, FunctionId, Hir};
use flux_ty::flib::{BodyOrigin, LoadedTypes, body_origin};
use flux_ty::{ClosureOwner, LibraryTypes, Signatures, TypedFile};
use rustc_hash::FxHashSet;

/// Type-checks `hir`, evaluating the constants array lengths name.
pub fn check_file(hir: &Hir) -> TypedFile {
    let mut typed = flux_ty::check_file_with(hir, &eval_lens);
    crate::auto_traits::fulfill(hir, &mut typed, None, &[]);
    typed
}

/// Checks source with decoded dependency interfaces, MIR and constant values.
/// The driver computes imported required functions once for all compiler stages.
pub fn check_file_from(
    hir: &Hir,
    loaded: &LoadedTypes,
    imported: &ImportedMir,
    required_functions: &[FunctionId],
) -> TypedFile {
    check_file_from_inner(hir, loaded, imported, required_functions, None)
}

/// Checks source with a driver cache for initial function inference.
pub fn check_file_from_with_inference(
    hir: &Hir,
    loaded: &LoadedTypes,
    imported: &ImportedMir,
    required_functions: &[FunctionId],
    cache: &mut dyn flux_ty::FunctionInference,
) -> TypedFile {
    check_file_from_inner(hir, loaded, imported, required_functions, Some(cache))
}

fn check_file_from_inner(
    hir: &Hir,
    loaded: &LoadedTypes,
    imported: &ImportedMir,
    required_functions: &[FunctionId],
    cache: Option<&mut dyn flux_ty::FunctionInference>,
) -> TypedFile {
    let eval = |hir: &Hir, sigs: &Signatures, wanted: &[ConstId]| {
        eval_lens_from(
            hir,
            sigs,
            wanted,
            Some(loaded),
            Some(imported),
            required_functions,
        )
    };
    let mut typed = match cache {
        Some(cache) => {
            flux_ty::check_from_with_inference(hir, loaded, required_functions, &eval, cache)
        }
        None => flux_ty::check_from(hir, loaded, required_functions, &eval),
    };
    crate::auto_traits::fulfill(hir, &mut typed, Some(imported), required_functions);
    typed
}

/// The values of `wanted`, each `None` if its evaluation failed (the
/// diagnostics say why) or its value cannot be known, given `sigs`.
/// A constant whose own array lengths name others not known yet waits
/// for them, which are evaluated too; one that waits for itself is a
/// cycle.
fn eval_lens(
    hir: &Hir,
    sigs: &Signatures,
    wanted: &[ConstId],
) -> (Vec<(ConstId, Option<u128>)>, Vec<Diagnostic>) {
    eval_lens_from(hir, sigs, wanted, None, None, &[])
}

fn eval_lens_from(
    hir: &Hir,
    sigs: &Signatures,
    wanted: &[ConstId],
    loaded: Option<&LoadedTypes>,
    imported: Option<&ImportedMir>,
    required_functions: &[FunctionId],
) -> (Vec<(ConstId, Option<u128>)>, Vec<Diagnostic>) {
    let items = &hir.items;
    let shared = |owner| SharedMir::of(hir, imported, owner);
    let mut typed = TypedFile {
        warnings: Vec::new(),
        sigs: sigs.clone(),
        bodies: ArenaMap::new(),
        consts: ArenaMap::new(),
        diagnostics: Vec::new(),
    };
    let incomplete_signatures = typed
        .sigs
        .structs
        .iter()
        .any(|(_, fields)| fields.iter().any(|ty| ty.has_error()))
        || typed
            .sigs
            .fns
            .iter()
            .any(|(_, sig)| sig.ret.has_error() || sig.params.iter().any(|ty| ty.has_error()))
        || typed.sigs.consts.iter().any(|(_, ty)| ty.has_error());
    let mut consts = ArenaMap::new();
    let mut bodies = FunctionBodies::default();
    let mut clean_consts = FxHashSet::default();
    let mut clean_bodies = FxHashSet::default();
    let mut eval_cache = crate::eval::EvalCache::default();
    let mut done: Vec<(ConstId, Option<u128>)> = Vec::new();
    let mut diagnostics = Vec::new();
    let mut pending: Vec<ConstId> = wanted.to_vec();
    let mut first_round = true;
    while !pending.is_empty() {
        let seed_functions = if first_round { required_functions } else { &[] };
        first_round = false;
        infer_consts_incremental(
            hir,
            &mut typed,
            loaded,
            seed_functions,
            &clean_consts,
            &clean_bodies,
        );
        let clean = typed.consts.iter().all(|(_, r)| r.diagnostics.is_empty())
            && typed.bodies.iter().all(|(_, r)| r.diagnostics.is_empty());
        for (id, result) in typed.consts.iter() {
            if clean_consts.contains(&id) {
                continue;
            }
            if result.diagnostics.is_empty() && result.missing_lens.is_empty() {
                let body = match shared(ClosureOwner::Const(id)) {
                    Some(provider) => {
                        provider
                            .built(&hir.items, &typed.sigs, ClosureOwner::Const(id))
                            .expect("inferred constant has checked provider MIR")
                            .body
                    }
                    None => crate::build::build_const(hir, &typed, id, imported),
                };
                let settled =
                    body.bugs.is_empty() && !result.expr_types.iter().any(|(_, t)| t.has_error());
                consts.insert(id, body);
                if settled {
                    clean_consts.insert(id);
                }
            }
        }
        for (id, result) in typed.bodies.iter() {
            if clean_bodies.contains(&id) {
                continue;
            }
            if result.diagnostics.is_empty() && result.missing_lens.is_empty() {
                let body = match shared(ClosureOwner::Function(id)) {
                    Some(provider) => {
                        provider
                            .built(&hir.items, &typed.sigs, ClosureOwner::Function(id))
                            .expect("inferred function has checked provider MIR")
                            .body
                    }
                    None => crate::build::build_function_with_imports(
                        hir,
                        &typed,
                        id,
                        crate::PanicStrategy::Abort,
                        imported,
                    ),
                };
                let settled =
                    body.bugs.is_empty() && !result.expr_types.iter().any(|(_, t)| t.has_error());
                bodies.insert(id, body);
                if settled {
                    clean_bodies.insert(id);
                }
            }
        }
        // Code type checking should have ruled out is there for errors
        // elsewhere (a name whose import failed), which evaluation would
        // report as reaching `unreachable`, where rustc reports nothing.
        let clean = clean
            && (consts.iter().map(|(_, b)| b))
                .chain(bodies.iter().map(|(_, b)| b))
                .all(|b| b.bugs.is_empty());
        let mut new_lens: Vec<(ConstId, Option<u128>)> = Vec::new();
        let mut waiting = Vec::new();
        let mut progress = false;
        {
            let names = |id: ConstId| items.const_name(id);
            let evaluator =
                crate::eval::Evaluator::new(items, &typed.sigs, &bodies, &consts, &names);
            let mut evaluator = match imported {
                Some(imported) => evaluator.with_provider(imported),
                None => evaluator,
            };
            evaluator.seed_cache(&mut eval_cache);
            // A constant with error types and no diagnostics of its own names
            // an item whose type waits for another length here
            // (`[u64; C::ALL.len()]` with `ALL: [C; [A, B].len()]`). It is left
            // out while others are evaluated, so the signatures are resolved
            // again with their values; alone, it fails as rustc's would.
            let stale: Vec<ConstId> = (pending.iter().copied())
                .filter(|&c| {
                    typed.consts.get(c).is_some_and(|r| {
                        r.diagnostics.is_empty()
                            && r.missing_lens.is_empty()
                            && r.expr_types.iter().any(|(_, t)| t.has_error())
                    })
                })
                .collect();
            let defer = stale.len() < pending.len();
            for &c in &pending {
                if stale.contains(&c) {
                    if !defer {
                        done.push((c, None));
                    }
                    continue;
                }
                let missing = typed.consts.get(c).map_or(&[][..], |r| &r.missing_lens[..]);
                if !missing.is_empty() {
                    for &m in missing {
                        if !pending.contains(&m) && !waiting.contains(&m) {
                            waiting.push(m);
                        }
                    }
                    waiting.push(c);
                    continue;
                }
                let failed = evaluator.failures.len();
                let unbuilt = evaluator.unbuilt.len();
                let unbuilt_functions = evaluator.unbuilt_functions.len();
                let result = evaluator.eval_const(c);
                if result.is_err() {
                    // A length can itself depend on a body whose array types
                    // could not yet be inferred.
                    let dependencies = evaluator.unbuilt[unbuilt..]
                        .iter()
                        .filter_map(|&id| typed.consts.get(id))
                        .chain(
                            evaluator.unbuilt_functions[unbuilt_functions..]
                                .iter()
                                .filter_map(|&id| typed.bodies.get(id)),
                        )
                        .flat_map(|result| result.missing_lens.iter().copied());
                    let mut deferred = false;
                    for dependency in dependencies {
                        deferred = true;
                        if !pending.contains(&dependency) && !waiting.contains(&dependency) {
                            waiting.push(dependency);
                        }
                    }
                    if deferred {
                        evaluator.failures.truncate(failed);
                        waiting.push(c);
                        continue;
                    }
                }
                progress = true;
                let value = match result {
                    Ok(crate::eval::Value::Int { bits, .. }) => Some(bits),
                    Ok(crate::eval::Value::Bool(b)) => Some(u128::from(b)),
                    _ => None,
                };
                done.push((c, value));
                new_lens.push((c, value));
            }
            // A layout-dependent call can fail while another requested constant
            // still makes its field types errors. Return successful independent
            // values first; the caller resolves signatures before retrying the rest.
            // Keeping a failed value here would permanently poison that next round.
            if incomplete_signatures && done.iter().any(|(_, value)| value.is_some()) {
                done.retain(|(_, value)| value.is_some());
                return (done, diagnostics);
            }
            if clean {
                for d in crate::build::eval_failures(items, &evaluator) {
                    if !diagnostics.contains(&d) {
                        diagnostics.push(d);
                    }
                }
            }
            if !incomplete_signatures {
                evaluator.take_cache(&mut eval_cache);
            }
        }
        for (c, value) in new_lens {
            typed.sigs.array_lens.insert(c, value);
        }
        waiting.dedup();
        if !progress && waiting.iter().all(|w| pending.contains(w)) {
            // Each waits for another that waits: a cycle.
            // rustc names the items, not their array lengths.
            let named = waiting.iter().any(|&c| items.consts[c].anon.is_none());
            for &c in &waiting {
                let data = &items.consts[c];
                if named && data.anon.is_some() {
                    done.push((c, None));
                    continue;
                }
                let mut d = Diagnostic::new(
                    data.def_range,
                    format!(
                        "cycle detected when evaluating type-level constant `{}`",
                        items.const_name(c)
                    ),
                );
                d.file = data.loc.file;
                diagnostics.push(d);
                done.push((c, None));
            }
            break;
        }
        pending = waiting;
    }
    (done, diagnostics)
}

/// Infers constants and reachable `const fn`s that are not yet settled, updating `typed` in place.
fn infer_consts_incremental(
    hir: &Hir,
    typed: &mut TypedFile,
    loaded: Option<&LoadedTypes>,
    seed_functions: &[FunctionId],
    clean_consts: &FxHashSet<ConstId>,
    clean_bodies: &FxHashSet<FunctionId>,
) {
    let items = &hir.items;
    let mut queue: Vec<FunctionId> = seed_functions.to_vec();
    for (id, _) in typed.bodies.iter() {
        if !clean_bodies.contains(&id) {
            queue.push(id);
        }
    }
    let reached = |result: &flux_ty::InferenceResult, queue: &mut Vec<FunctionId>| {
        let called = result.calls.iter().map(|(_, i)| i.function);
        let methods = result.methods.iter().map(|(_, m)| m.function);
        let operators = result.overloads.iter().map(|(_, i)| i.function);
        for f in called.chain(methods).chain(operators) {
            queue.extend(flux_ty::call_targets(items, f));
        }
    };
    // The embedded libraries' bodies are inferred once per process.
    let library = LibraryTypes::of(hir);
    let origin = |owner| body_origin(library, loaded, owner);
    for (id, (body, source_map)) in hir.const_bodies() {
        if clean_consts.contains(&id) {
            continue;
        }
        let result = match origin(ClosureOwner::Const(id)) {
            BodyOrigin::Library => library
                .expect("library ownership has a provider")
                .konst(id)
                .clone(),
            BodyOrigin::Imported => continue,
            BodyOrigin::Source => Arc::new(flux_ty::infer_const(
                items,
                &typed.sigs,
                id,
                body,
                source_map,
            )),
        };
        reached(&result, &mut queue);
        typed.consts.insert(id, result);
    }
    let mut visited = FxHashSet::default();
    while let Some(id) = queue.pop() {
        if clean_bodies.contains(&id) || !visited.insert(id) || !items.functions[id].is_const {
            continue;
        }
        let result = match origin(ClosureOwner::Function(id)) {
            BodyOrigin::Library => {
                match library.expect("library ownership has a provider").body(id) {
                    Some(result) => result.clone(),
                    None => continue,
                }
            }
            BodyOrigin::Imported => continue,
            BodyOrigin::Source => {
                let Some((body, source_map)) = hir.body(id) else {
                    continue;
                };
                Arc::new(flux_ty::infer_body(
                    items,
                    &typed.sigs,
                    id,
                    body,
                    source_map,
                ))
            }
        };
        reached(&result, &mut queue);
        typed.bodies.insert(id, result);
    }
}
