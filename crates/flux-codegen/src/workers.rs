//! Worker capacity reserved by the crate graph scheduler.

use std::cell::Cell;
use std::num::NonZeroUsize;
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
    capacity: usize,
    reserved: usize,
    borrowed: usize,
}

static POOL: Mutex<Pool> = Mutex::new(Pool {
    capacity: 0,
    reserved: 0,
    borrowed: 0,
});
static RETURNED: Condvar = Condvar::new();

fn pool() -> MutexGuard<'static, Pool> {
    POOL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Opens the pool of a crate graph with `capacity` slots until the guard drops.
pub fn open_pool(capacity: usize) -> impl Drop {
    struct Close;
    impl Drop for Close {
        fn drop(&mut self) {
            let mut pool = pool();
            pool.capacity = 0;
            pool.reserved = 0;
        }
    }
    let mut pool = pool();
    pool.capacity = capacity;
    pool.reserved = 0;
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
}
