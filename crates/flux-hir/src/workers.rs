//! Worker capacity reserved by the crate graph scheduler.

use std::cell::Cell;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

thread_local! {
    static LIMIT: Cell<NonZeroUsize> = const { Cell::new(NonZeroUsize::MIN) };
}

/// Standalone jobs use one worker. The ready root can reserve the graph
/// budget, and the last dependency of a pipelined library can use idle slots.
pub fn limit() -> NonZeroUsize {
    LIMIT.with(Cell::get)
}

/// Runs a compile job with reserved capacity, including the calling thread.
/// The reservation is scoped to this thread and restored when the job exits.
pub fn with_limit<T>(jobs: usize, work: impl FnOnce() -> T) -> T {
    struct Restore(NonZeroUsize);
    impl Drop for Restore {
        fn drop(&mut self) {
            LIMIT.with(|limit| limit.set(self.0));
        }
    }
    let jobs = NonZeroUsize::new(jobs).unwrap_or(NonZeroUsize::MIN);
    let _restore = Restore(LIMIT.with(|limit| limit.replace(jobs)));
    work()
}

/// Gives back the helper slots for the rest of the current compile job.
pub fn release_helpers() {
    LIMIT.set(NonZeroUsize::MIN);
}

/// Slots of a crate graph build that no job has reserved. A backend can
/// borrow them for units it would otherwise compile in turn. The graph
/// scheduler never waits for them: it reserves slots as jobs become ready,
/// and borrowers take no new slot while the graph uses them all.
struct Pool {
    graphs: usize,
    capacity: usize,
    reserved: usize,
    borrowed: usize,
}

static POOL: Mutex<Pool> = Mutex::new(Pool {
    graphs: 0,
    capacity: 0,
    reserved: 0,
    borrowed: 0,
});
static RETURNED: Condvar = Condvar::new();

fn pool() -> MutexGuard<'static, Pool> {
    POOL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Opens the pool of a crate graph with `capacity` slots until the guard drops.
/// Graphs that build at the same time share one pool, as large as the largest
/// of them asked for.
pub fn open_pool(capacity: usize) -> impl Drop {
    struct Close;
    impl Drop for Close {
        fn drop(&mut self) {
            let mut pool = pool();
            pool.graphs -= 1;
            if pool.graphs == 0 {
                pool.capacity = 0;
                pool.reserved = 0;
            }
        }
    }
    let mut pool = pool();
    pool.graphs += 1;
    pool.capacity = pool.capacity.max(capacity);
    Close
}

/// Records slots the graph scheduler gave to a job.
pub fn reserve(slots: usize) {
    pool().reserved += slots;
}

/// Records slots a job gave back to the graph scheduler.
pub fn unreserve(slots: usize) {
    let mut pool = pool();
    pool.reserved = pool.reserved.saturating_sub(slots);
    drop(pool);
    RETURNED.notify_all();
}

/// A slot borrowed from the pool until it drops.
pub struct Borrowed(());

impl Drop for Borrowed {
    fn drop(&mut self) {
        pool().borrowed -= 1;
        RETURNED.notify_all();
    }
}

/// The slots of the crate graph being built, or 0 outside one.
pub fn pool_capacity() -> usize {
    pool().capacity
}

/// Borrows an idle slot, waiting at most `timeout` for one.
pub fn borrow(timeout: Duration) -> Option<Borrowed> {
    let pool = pool();
    let (mut pool, _) = RETURNED
        .wait_timeout_while(pool, timeout, |pool| {
            pool.capacity > 0 && pool.reserved + pool.borrowed >= pool.capacity
        })
        .unwrap_or_else(PoisonError::into_inner);
    (pool.reserved + pool.borrowed < pool.capacity).then(|| {
        pool.borrowed += 1;
        Borrowed(())
    })
}

/// Runs `wait` while the other jobs of the crate graph can borrow the `slots`
/// that this one reserved.
pub fn lend<T>(slots: usize, wait: impl FnOnce() -> T) -> T {
    struct Reclaim(usize);
    impl Drop for Reclaim {
        fn drop(&mut self) {
            if self.0 > 0 {
                reserve(self.0);
            }
        }
    }
    let lent = {
        let mut pool = pool();
        let lent = slots.min(pool.reserved);
        pool.reserved -= lent;
        lent
    };
    RETURNED.notify_all();
    let _reclaim = Reclaim(lent);
    wait()
}

/// Threads that lowering and one backend unit can use well.
pub const MOST_THREADS: usize = 8;

/// Runs a phase that divides its work by [`limit`] with the slots of this job
/// and with idle ones. It waits at most `wait` for each slot.
pub fn with_idle_slots<T>(wait: Duration, work: impl FnOnce() -> T) -> T {
    let own = limit().get();
    let slots: Vec<_> = (own..MOST_THREADS).map_while(|_| borrow(wait)).collect();
    with_limit(own + slots.len(), work)
}

/// Whether [`share`] can start a thread for a job with `reserved` slots.
pub fn can_share(reserved: usize) -> bool {
    reserved > 1 || pool_capacity() > 1
}

/// Runs `work` on this thread and on helpers until they have taken `jobs`
/// numbered jobs. `work` gets a function that returns the next number, and
/// whether it runs on a helper. Returns what this thread and the helpers made.
///
/// The `reserved` slots of the caller, which include its own, count as helpers
/// at once. For more, this thread borrows idle slots before each job it takes:
/// the other crates of a graph give theirs back at any time. Starting a thread
/// costs more than doing `per_thread` jobs, so each must have that many left.
pub fn share<T: Send>(
    jobs: usize,
    reserved: usize,
    per_thread: usize,
    work: impl Fn(&mut dyn FnMut() -> Option<usize>, bool) -> T + Sync,
) -> (T, Vec<std::thread::Result<T>>) {
    let taken = AtomicUsize::new(0);
    let take = || Some(taken.fetch_add(1, Ordering::Relaxed)).filter(|&job| job < jobs);
    let (work, take) = (&work, &take);
    std::thread::scope(|scope| {
        let mut helpers = Vec::new();
        let mut next = || {
            let left = jobs.saturating_sub(taken.load(Ordering::Relaxed));
            while helpers.len() + 1 < left / per_thread {
                let slot = if helpers.len() + 1 < reserved {
                    None
                } else if let Some(slot) = borrow(Duration::ZERO) {
                    Some(slot)
                } else {
                    break;
                };
                let helper = std::thread::Builder::new()
                    .stack_size(8 * 1024 * 1024)
                    .spawn_scoped(scope, move || {
                        let _slot = slot;
                        work(&mut || take(), true)
                    });
                // This thread can do every job itself.
                let Ok(helper) = helper else { break };
                helpers.push(helper);
            }
            take()
        };
        let own = work(&mut next, false);
        let others = helpers.into_iter().map(|helper| helper.join()).collect();
        (own, others)
    })
}

/// Runs `first` on this thread and `second` beside it, if the job has another
/// slot or borrows an idle one, and after it otherwise. Each gets half of the
/// job's slots.
pub fn join<A, B: Send>(first: impl FnOnce() -> A, second: impl FnOnce() -> B + Send) -> (A, B) {
    let own = limit().get();
    let slot = if own > 1 {
        None
    } else if let Some(slot) = borrow(Duration::ZERO) {
        Some(slot)
    } else {
        return (first(), second());
    };
    let others = own / 2;
    // A thread that does not start leaves `second` to this one.
    let second = Mutex::new(Some(second));
    let run = |limit| {
        let second = second.lock().unwrap_or_else(PoisonError::into_inner).take();
        second.map(|second| with_limit(limit, second))
    };
    std::thread::scope(|scope| {
        let helper = std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn_scoped(scope, || {
                let _slot = slot;
                run(others)
            });
        let Ok(helper) = helper else {
            let first = first();
            return (first, run(own).expect("no helper took the second job"));
        };
        let first = with_limit(own - others, first);
        let second = helper
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        (first, second.expect("the helper ran the second job"))
    })
}

/// The pool belongs to the process, and tests run on several threads.
#[cfg(test)]
pub(crate) static GRAPH: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservations_restore_and_do_not_leak_into_other_threads() {
        assert_eq!(limit().get(), 1);
        with_limit(8, || {
            assert_eq!(limit().get(), 8);
            with_limit(2, || assert_eq!(limit().get(), 2));
            assert_eq!(limit().get(), 8);
            std::thread::scope(|scope| {
                scope.spawn(|| assert_eq!(limit().get(), 1));
            });
            with_limit(4, || {
                release_helpers();
                assert_eq!(limit().get(), 1);
            });
            assert_eq!(limit().get(), 8);
        });
        assert_eq!(limit().get(), 1);
    }

    #[test]
    fn borrowers_use_only_slots_the_graph_leaves_idle() {
        let _graph = GRAPH.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Duration::ZERO;
        assert!(borrow(now).is_none(), "no graph is building");
        let _pool = open_pool(3);
        reserve(2);
        let slot = borrow(now).expect("one slot is idle");
        assert!(borrow(now).is_none());
        // The scheduler may oversubscribe while a borrowed slot is busy.
        reserve(1);
        drop(slot);
        assert!(borrow(now).is_none());
        unreserve(3);
        let slots: Vec<_> = (0..3).map_while(|_| borrow(now)).collect();
        assert_eq!(slots.len(), 3);
    }

    #[test]
    fn graphs_that_build_together_share_the_pool() {
        let _graph = GRAPH.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Duration::ZERO;
        let outer = open_pool(3);
        reserve(1);
        let inner = open_pool(1);
        reserve(1);
        assert_eq!(pool_capacity(), 3);
        let slot = borrow(now).expect("one slot of three is idle");
        assert!(borrow(now).is_none());
        unreserve(1);
        drop(inner);
        assert_eq!(pool_capacity(), 3, "the outer graph still builds");
        assert!(borrow(now).is_some());
        drop((slot, outer));
        assert_eq!(pool_capacity(), 0);
        assert!(borrow(now).is_none());
    }

    /// Runs `jobs` jobs and returns the number of helpers.
    fn shared(jobs: usize, reserved: usize, before: impl Fn(usize) + Sync) -> usize {
        let (own, others) = share(jobs, reserved, 4, |next, _| {
            let mut done = Vec::new();
            while let Some(job) = next() {
                before(job);
                done.push(job);
            }
            done
        });
        let helpers = others.len();
        let mut done = own;
        done.extend(others.into_iter().flat_map(|done| done.unwrap()));
        done.sort_unstable();
        assert!(done.into_iter().eq(0..jobs), "each job runs once");
        helpers
    }

    #[test]
    fn a_phase_gets_the_idle_slots_while_it_runs() {
        let _graph = GRAPH.lock().unwrap_or_else(PoisonError::into_inner);
        let threads = || with_idle_slots(Duration::ZERO, || limit().get());
        assert_eq!(threads(), 1, "no graph is building");
        let _pool = open_pool(4);
        reserve(2);
        assert_eq!(threads(), 3);
        assert_eq!(with_limit(2, threads), 4);
        assert_eq!(pool().borrowed, 0);
        assert_eq!(with_limit(MOST_THREADS + 1, threads), MOST_THREADS + 1);
    }

    #[test]
    fn a_job_lends_its_slots_while_it_waits() {
        let _graph = GRAPH.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Duration::ZERO;
        assert!(lend(2, || borrow(now).is_none()), "no graph is building");
        let _pool = open_pool(3);
        reserve(3);
        assert!(borrow(now).is_none());
        let idle = lend(2, || {
            let slots = [borrow(now), borrow(now), borrow(now)];
            slots.iter().flatten().count()
        });
        assert_eq!(idle, 2);
        assert!(borrow(now).is_none(), "the job has its slots again");
        assert_eq!(pool().reserved, 3);
    }

    #[test]
    fn a_shared_stage_takes_the_slots_it_can_use_and_returns_them() {
        let _graph = GRAPH.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(shared(100, 1, |_| {}), 0, "there is nothing to borrow");
        assert_eq!(shared(0, 4, |_| {}), 0);
        let _pool = open_pool(8);
        reserve(1);
        // Two threads have four jobs each, and a third would have fewer.
        assert_eq!(shared(11, 1, |_| {}), 1);
        assert!(shared(400, 1, |_| {}) >= 7);
        assert_eq!(pool().borrowed, 0);
        reserve(7);
        assert_eq!(shared(400, 1, |_| {}), 0, "other jobs have every slot");
        assert_eq!(
            shared(400, 3, |_| {}),
            2,
            "reserved slots need no borrowing"
        );
        // A crate that finishes gives its slots to a stage that has begun.
        let helpers = shared(400, 1, |job| {
            if job == 100 {
                unreserve(5);
            }
        });
        assert!(helpers >= 5, "{helpers}");
        assert_eq!(pool().borrowed, 0);
    }

    #[test]
    fn joined_jobs_share_the_slots_of_their_caller() {
        let _graph = GRAPH.lock().unwrap_or_else(PoisonError::into_inner);
        let here = || (std::thread::current().id(), limit().get());
        let this = std::thread::current().id();
        assert_eq!(join(here, here), ((this, 1), (this, 1)), "no slot is idle");
        let (first, second) = with_limit(5, || join(here, here));
        assert_eq!((first, second.1), ((this, 3), 2));
        assert_ne!(second.0, this);
        let _pool = open_pool(2);
        reserve(1);
        let (first, second) = join(here, here);
        assert_eq!((first, second.1), ((this, 1), 1));
        assert_ne!(second.0, this);
        assert_eq!(pool().borrowed, 0);
    }

    #[test]
    fn a_helper_that_panics_is_reported_and_returns_its_slot() {
        let _graph = GRAPH.lock().unwrap_or_else(PoisonError::into_inner);
        let _pool = open_pool(2);
        reserve(1);
        let failed = std::sync::atomic::AtomicBool::new(false);
        let (_, others) = share(64, 1, 4, |next, helps| {
            while next().is_some() {
                if helps {
                    failed.store(true, Ordering::Relaxed);
                    panic!("a helper fails");
                }
                while !failed.load(Ordering::Relaxed) {
                    std::thread::yield_now();
                }
            }
        });
        assert!(others.iter().any(Result::is_err));
        assert_eq!(pool().borrowed, 0);
    }
}
