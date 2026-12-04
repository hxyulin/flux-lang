//! Scans queued instances on several threads, ahead of the collection.
//!
//! The collection takes results in queue order, so it finds the same instances
//! in the same order whatever the number of threads.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use super::*;

type ConstValues = FxHashMap<flux_ty::ConstInstance, crate::eval::Value>;

/// Calls `merge` with each of `instances` and what it uses, in order. `merge`
/// may append to them. Returns the constants evaluated on the way.
pub(super) fn scan_in_order(
    scan: &mut Scan<'_>,
    instances: &mut Vec<Instance>,
    native_leaf: Option<&dyn Fn(Instance) -> bool>,
    workers: usize,
    mut merge: impl FnMut(&mut Vec<Instance>, Instance, Uses) -> Result<(), Diagnostic>,
) -> Result<ConstValues, Diagnostic> {
    if workers <= 1 || native_leaf.is_some() {
        let mut next = 0;
        while let Some(&caller) = instances.get(next) {
            next += 1;
            // A native leaf's own object has what it uses.
            if !native_leaf.is_some_and(|leaf| leaf(caller)) {
                let uses = scan.uses(caller);
                merge(instances, caller, uses)?;
            }
        }
        return Ok(std::mem::take(&mut scan.const_values));
    }

    let queue = Queue::default();
    let (hir, sigs, mir) = (scan.hir, scan.sigs, scan.mir);
    let help = || {
        let _close = Close(&queue);
        let _queries = flux_solve::remember_solver_queries(&hir.items, sigs);
        let _fields = flux_solve::remember_field_types(sigs);
        let _headers = flux_solve::remember_impl_headers(&hir.items, sigs);
        let names = |id| hir.items.const_name(id);
        let mut scan = Scan::new(hir, sigs, mir, &names);
        while let Some(work) = queue.claim(workers) {
            queue.finish(scan_all(&mut scan, work));
        }
        scan.const_values
    };
    std::thread::scope(|scope| {
        let close = Close(&queue);
        let helpers: Vec<_> = (1..workers)
            .map_while(|_| {
                std::thread::Builder::new()
                    .stack_size(8 * 1024 * 1024)
                    .spawn_scoped(scope, help)
                    .ok()
            })
            .collect();
        let mut published = 0;
        let mut merged = 0;
        while merged < instances.len() {
            queue.publish(&instances[published..]);
            published = instances.len();
            for uses in queue.take(scan, workers) {
                let caller = instances[merged];
                merge(instances, caller, uses)?;
                merged += 1;
            }
        }
        drop(close);
        let mut values = std::mem::take(&mut scan.const_values);
        for helper in helpers {
            values.extend(helper.join().expect("mono worker panicked"));
        }
        Ok(values)
    })
}

/// Instances to scan, by their index in the collection.
type Work = Vec<(usize, Instance)>;

fn scan_all(scan: &mut Scan<'_>, work: Work) -> Vec<(usize, Uses)> {
    work.into_iter()
        .map(|(index, instance)| (index, scan.uses(instance)))
        .collect()
}

#[derive(Default)]
struct Queue {
    state: Mutex<State>,
    /// Signaled when there is work or the queue closes.
    work: Condvar,
    /// Signaled when there are results or the queue closes.
    results: Condvar,
}

#[derive(Default)]
struct State {
    waiting: VecDeque<(usize, Instance)>,
    /// The results of the instances not merged yet.
    results: VecDeque<Option<Uses>>,
    merged: usize,
    closed: bool,
}

impl State {
    fn claim(&mut self, workers: usize) -> Work {
        let count = self.waiting.len().div_ceil(2 * workers).min(16);
        self.waiting.drain(..count).collect()
    }

    fn finish(&mut self, scanned: Vec<(usize, Uses)>) {
        for (index, uses) in scanned {
            self.results[index - self.merged] = Some(uses);
        }
    }
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, instances: &[Instance]) {
        let mut state = self.lock();
        for &instance in instances {
            let index = state.merged + state.results.len();
            state.results.push_back(None);
            state.waiting.push_back((index, instance));
        }
        drop(state);
        self.work.notify_all();
    }

    /// The next instances to scan, or `None` once the queue closes.
    fn claim(&self, workers: usize) -> Option<Work> {
        let mut state = self.lock();
        loop {
            if state.closed {
                return None;
            }
            if !state.waiting.is_empty() {
                return Some(state.claim(workers));
            }
            state = (self.work.wait(state)).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn finish(&self, scanned: Vec<(usize, Uses)>) {
        self.lock().finish(scanned);
        self.results.notify_one();
    }

    /// The results that are next in order, at least one. Scans instances until
    /// there is one.
    fn take(&self, scan: &mut Scan<'_>, workers: usize) -> Vec<Uses> {
        let mut state = self.lock();
        loop {
            let ready = state.results.iter().take_while(|r| r.is_some()).count();
            if ready > 0 {
                state.merged += ready;
                return state.results.drain(..ready).flatten().collect();
            }
            assert!(!state.closed, "mono worker panicked");
            if state.waiting.is_empty() {
                state = (self.results.wait(state)).unwrap_or_else(PoisonError::into_inner);
            } else {
                let work = state.claim(workers);
                drop(state);
                let scanned = scan_all(scan, work);
                state = self.lock();
                state.finish(scanned);
            }
        }
    }
}

/// Closes the queue when dropped, so that no thread waits for one that panicked.
struct Close<'a>(&'a Queue);

impl Drop for Close<'_> {
    fn drop(&mut self) {
        self.0.lock().closed = true;
        self.0.work.notify_all();
        self.0.results.notify_all();
    }
}
