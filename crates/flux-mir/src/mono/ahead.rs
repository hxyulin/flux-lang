//! Scans queued instances on several threads, ahead of the collection.
//!
//! The collection takes results in queue order, so it finds the same instances
//! in the same order whatever the number of threads.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use super::*;

type ConstValues = FxHashMap<flux_ty::ConstInstance, crate::eval::Value>;

/// Adds what each instance of `found` uses, in order, until all that the
/// roots reach are there. Returns the constants evaluated on the way.
pub(super) fn scan_in_order(
    scan: &mut Scan<'_>,
    found: &mut Found<'_>,
    native_leaf: Option<&dyn Fn(Instance) -> bool>,
    workers: usize,
) -> Result<ConstValues, Diagnostic> {
    if workers <= 1 {
        let mut next = 0;
        while let Some(&caller) = found.instances.get(next) {
            // A native leaf's own object has what it uses.
            if !native_leaf.is_some_and(|leaf| leaf(caller)) {
                match found.last_uses(next) {
                    Some(uses) => merge_known(scan, found, next, uses)?,
                    None => found.merge(next, scan.uses(caller))?,
                }
            }
            next += 1;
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
        while merged < found.instances.len() {
            queue.publish(found, published, native_leaf);
            published = found.instances.len();
            for result in queue.take(scan, workers) {
                match result {
                    ResultSlot::Scanned(uses) => found.merge(merged, uses)?,
                    ResultSlot::Known(uses) => merge_known(scan, found, merged, uses)?,
                    ResultSlot::NativeLeaf | ResultSlot::Pending => {}
                }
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

/// Adds what the last build found in the instance at `index`. The diagnostic
/// of a chain that has grown too long needs the operation it is found at.
fn merge_known(
    scan: &mut Scan<'_>,
    found: &mut Found<'_>,
    index: usize,
    uses: &[u32],
) -> Result<(), Diagnostic> {
    if found.merge_known(index, uses) {
        return Ok(());
    }
    found.merge(index, scan.uses(found.instances[index]))
}

/// Instances to scan, by their index in the collection.
type Work = Vec<(usize, Instance)>;

fn scan_all(scan: &mut Scan<'_>, work: Work) -> Vec<(usize, Uses)> {
    work.into_iter()
        .map(|(index, instance)| (index, scan.uses(instance)))
        .collect()
}

#[derive(Default)]
struct Queue<'a> {
    state: Mutex<State<'a>>,
    /// Signaled when there is work or the queue closes.
    work: Condvar,
    /// Signaled when there are results or the queue closes.
    results: Condvar,
}

#[derive(Default)]
struct State<'a> {
    waiting: VecDeque<(usize, Instance)>,
    /// The results of the instances not merged yet.
    results: VecDeque<ResultSlot<'a>>,
    merged: usize,
    closed: bool,
}

enum ResultSlot<'a> {
    Pending,
    NativeLeaf,
    /// What the last build found.
    Known(&'a [u32]),
    Scanned(Uses),
}

impl State<'_> {
    fn claim(&mut self, workers: usize) -> Work {
        let count = self.waiting.len().div_ceil(2 * workers).min(16);
        self.waiting.drain(..count).collect()
    }

    fn finish(&mut self, scanned: Vec<(usize, Uses)>) {
        for (index, uses) in scanned {
            self.results[index - self.merged] = ResultSlot::Scanned(uses);
        }
    }
}

impl<'a> Queue<'a> {
    fn lock(&self) -> MutexGuard<'_, State<'a>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues the instances of `found` from `first` on.
    fn publish(
        &self,
        found: &Found<'a>,
        first: usize,
        native_leaf: Option<&dyn Fn(Instance) -> bool>,
    ) {
        // Symbol admission belongs to the collector thread. Resolve it in
        // queue order, outside the lock, before workers can read the bodies.
        let slots: Vec<_> = (first..found.instances.len())
            .map(|index| {
                if native_leaf.is_some_and(|is_leaf| is_leaf(found.instances[index])) {
                    ResultSlot::NativeLeaf
                } else {
                    (found.last_uses(index)).map_or(ResultSlot::Pending, ResultSlot::Known)
                }
            })
            .collect();
        let mut state = self.lock();
        let mut waiting = false;
        for (index, slot) in (first..).zip(slots) {
            if matches!(slot, ResultSlot::Pending) {
                state.waiting.push_back((index, found.instances[index]));
                waiting = true;
            }
            state.results.push_back(slot);
        }
        drop(state);
        if waiting {
            self.work.notify_all();
        }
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
    fn take(&self, scan: &mut Scan<'_>, workers: usize) -> Vec<ResultSlot<'a>> {
        let mut state = self.lock();
        loop {
            let ready = state
                .results
                .iter()
                .take_while(|result| !matches!(result, ResultSlot::Pending))
                .count();
            if ready > 0 {
                state.merged += ready;
                return state.results.drain(..ready).collect();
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
struct Close<'a, 'q>(&'a Queue<'q>);

impl Drop for Close<'_, '_> {
    fn drop(&mut self) {
        self.0.lock().closed = true;
        self.0.work.notify_all();
        self.0.results.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linked_scans_keep_leaf_admission_and_collection_order() {
        let (_, _, hir) = flux_hir::lower_text_bare(
            "linked-scan.rs",
            "fn main() { native(); local(); }
             fn native() { native_callee(); }
             fn native_callee() {}
             fn local() { local_callee(); }
             fn local_callee() {}",
        );
        let typed = crate::check_file(&hir);
        let mir = crate::build_file(&hir, &typed);
        assert!(typed.diagnostics.is_empty());
        assert!(mir.diagnostics.is_empty());
        let name = |instance: Instance| hir.items.functions[instance.function].name;
        let collect = |workers| {
            let seen = std::cell::RefCell::new(Vec::new());
            let native_leaf = |instance| {
                let name = name(instance);
                seen.borrow_mut().push(name);
                name.as_str() == "native"
            };
            let result = collect_linked_executable_with_workers(
                &hir,
                &typed.sigs,
                &mir,
                &[],
                &[],
                Some(&native_leaf),
                workers,
            )
            .unwrap();
            (result.instances, seen.into_inner())
        };
        let serial = collect(1);
        assert_eq!(collect(4), serial);
        assert!(serial.0.iter().any(|&i| name(i).as_str() == "local_callee"));
        assert!(
            serial
                .0
                .iter()
                .all(|&i| name(i).as_str() != "native_callee")
        );
    }

    #[test]
    fn linked_scans_report_the_first_error_in_collection_order() {
        let (_, _, hir) = flux_hir::lower_text_bare(
            "linked-layout-errors.rs",
            "fn first(_: [u8; 2305843009213693952]) {}
             fn second(_: [u8; 2305843009213693952]) {}",
        );
        let typed = crate::check_file(&hir);
        let mir = crate::build_file(&hir, &typed);
        assert!(typed.diagnostics.is_empty());
        assert!(mir.diagnostics.is_empty());
        let roots: Vec<_> = hir
            .items
            .functions
            .iter()
            .map(|(function, _)| Instance {
                function,
                args: &[],
            })
            .collect();
        let collect = |workers| {
            collect_linked_executable_with_workers(
                &hir,
                &typed.sigs,
                &mir,
                &roots,
                &[],
                Some(&|_| false),
                workers,
            )
            .expect_err("collection should reject the layout")
        };
        let serial = collect(1);
        assert_eq!(collect(4), serial);
        assert!(serial.message.contains("[u8;"), "{}", serial.message);
        let names = |id| hir.items.const_name(id);
        let mut scan = Scan::new(&hir, &typed.sigs, &mir, &names);
        let later = scan.uses(roots[1]).error.expect("oversized later local");
        assert_ne!(later.range, serial.range);
        assert_eq!(scan.uses(roots[0]).error, Some(serial));
    }
}
