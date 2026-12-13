//! Source bodies inferred on worker threads, ahead of the order in which
//! [`crate::check`] reaches them.
//!
//! Inferring a body reads the item tree, the signatures and the body. While
//! bodies are inferred, the only signature state that changes is the table of
//! hidden types, which each body with opaque types fills in. A body inferred
//! ahead records every hidden type it looked up; its result stands only while
//! each of those lookups still finds the same type.

use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};

use flux_hir::{FunctionId, Hir};
use flux_ty_ir::{HiddenRead, record_hidden_reads};
use rustc_hash::FxHashMap;

use crate::{InferenceResult, Signatures, alias_cache, infer_body};

/// Starting a worker costs more than inferring a few small bodies.
const MIN_BODIES_PER_WORKER: usize = 16;

#[derive(Default)]
pub(crate) struct Ahead {
    results: RefCell<FxHashMap<FunctionId, (InferenceResult, Vec<HiddenRead>)>>,
}

impl Ahead {
    /// Infers `functions` with up to `workers` threads, this one included.
    pub(crate) fn infer(
        hir: &Hir,
        sigs: &Signatures,
        mut functions: Vec<FunctionId>,
        workers: usize,
    ) -> Self {
        let workers = workers.min(functions.len() / MIN_BODIES_PER_WORKER);
        if workers < 2 {
            return Self::default();
        }
        // Start large bodies first, so that no worker ends with one alone.
        functions.sort_by_cached_key(|&id| {
            std::cmp::Reverse(hir.body(id).map_or(0, |(body, _)| body.exprs.len()))
        });
        let next = AtomicUsize::new(0);
        let drain = || {
            let _aliases = alias_cache::reuse_aliases(&hir.items, &sigs.trait_defaults);
            let mut inferred = Vec::new();
            while let Some(&id) = functions.get(next.fetch_add(1, Ordering::Relaxed)) {
                let Some((body, source_map)) = hir.body(id) else {
                    continue;
                };
                let (result, reads) =
                    record_hidden_reads(|| infer_body(&hir.items, sigs, id, body, source_map));
                inferred.push((id, (result, reads)));
            }
            inferred
        };
        let results = std::thread::scope(|scope| {
            let helpers: Vec<_> = (1..workers)
                .filter_map(|_| {
                    std::thread::Builder::new()
                        .stack_size(8 * 1024 * 1024)
                        .spawn_scoped(scope, drain)
                        .ok()
                })
                .collect();
            let mut results: FxHashMap<_, _> = drain().into_iter().collect();
            for helper in helpers {
                // A body whose inference panicked is inferred again in its
                // turn, where the panic reaches the caller as it always did.
                if let Ok(inferred) = helper.join() {
                    results.extend(inferred);
                }
            }
            results
        });
        Self {
            results: RefCell::new(results),
        }
    }

    /// The result for `id`, if every hidden type its inference looked up is
    /// the same in `sigs` now.
    pub(crate) fn take(&self, id: FunctionId, sigs: &Signatures) -> Option<InferenceResult> {
        let (result, reads) = self.results.borrow_mut().remove(&id)?;
        reads
            .iter()
            .all(|&(key, found)| sigs.hidden.get(&key).copied() == found)
            .then_some(result)
    }

    /// Drops what is left: the signatures are about to change in other ways.
    pub(crate) fn clear(&self) {
        self.results.borrow_mut().clear();
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use super::*;
    use crate::{Ty, literal_lens};

    /// Enough bodies for four workers, with errors, closures and opaque
    /// types that other bodies look into.
    fn source() -> String {
        let mut source = String::from(
            "fn needs_send<T: Send>(_: T) {}
             fn make() -> impl Sized { 1u8 }
             fn user() { needs_send(make()) }
             fn numbers() -> impl Iterator<Item = u32> { [1u32, 2].into_iter() }
             fn total() -> u32 { numbers().map(|n| n + 1).sum() }\n",
        );
        for index in 0..4 * MIN_BODIES_PER_WORKER {
            writeln!(
                source,
                "fn pad_{index}(value: u32) -> u32 {{
                    let add = |n: u32| n + value + {index};
                    let wrong: bool = {wrong};
                    add(total()) + wrong as u32
                }}",
                wrong = if index % 7 == 0 { "value" } else { "true" },
            )
            .unwrap();
        }
        source
    }

    #[test]
    fn workers_do_not_change_what_checking_finds() {
        let (_, _, hir) = flux_hir::lower_text("ahead.rs", &source());
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let check = |workers| {
            let typed = crate::check(&hir, false, &literal_lens, None, &[], None, workers);
            let mut hidden: Vec<_> = typed.sigs.hidden.iter().collect();
            hidden.sort_unstable_by_key(|&(&(function, index), _)| (function.into_raw(), index));
            let hidden = format!("{hidden:?}");
            let bodies: Vec<_> = typed
                .bodies
                .iter()
                .filter(|(id, _)| hir.body(*id).is_some())
                .map(|(id, result)| format!("{id:?} {result:?}"))
                .collect();
            (typed.diagnostics, typed.warnings, hidden, bodies)
        };
        let serial = check(1);
        assert!(!serial.0.is_empty());
        assert!(check(4) == serial);
    }

    #[test]
    fn a_changed_hidden_type_drops_the_results_that_looked_it_up() {
        let (_, _, hir) = flux_hir::lower_text("ahead.rs", &source());
        let (mut sigs, errors) = crate::signatures(&hir.items);
        assert!(errors.is_empty(), "{errors:?}");
        let functions: Vec<_> = hir.bodies.iter().map(|(id, _)| id).collect();
        let named = |name: &str| {
            *functions
                .iter()
                .find(|&&id| hir.items.functions[id].name.as_str() == name)
                .unwrap()
        };
        let ahead = Ahead::infer(&hir, &sigs, functions.clone(), 4);
        assert_eq!(ahead.results.borrow().len(), functions.len());
        // No body has set `make`'s hidden type yet, which is what `user`
        // found. Its result must not outlive that answer.
        sigs.hidden.insert((named("make"), 0), Ty::BOOL);
        assert!(ahead.take(named("user"), &sigs).is_none());
        assert!(ahead.take(named("pad_0"), &sigs).is_some());
        assert!(ahead.take(named("pad_0"), &sigs).is_none());
    }
}
