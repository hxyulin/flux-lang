// Locks and cells that threads fight and sleep for: nothing is lost, and
// everyone wakes up.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, Once, OnceLock, RwLock};
use std::thread;
use std::time::Duration;

fn mutexes() {
    let counter = Mutex::new(0u64);
    thread::scope(|scope| {
        for id in 0..16 {
            let counter = &counter;
            scope.spawn(move || {
                for i in 0..5000 {
                    let mut guard = counter.lock().unwrap();
                    *guard += 1;
                    // Now and then, hold it long enough for others to sleep.
                    if i % 2500 == id {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
            });
        }
    });
    println!("{}", counter.into_inner().unwrap());

    // The last one to unlock may free the mutex at once.
    for _ in 0..300 {
        let shared = Arc::new(Mutex::new(0));
        let other = shared.clone();
        let handle = thread::spawn(move || *other.lock().unwrap() += 1);
        *shared.lock().unwrap() += 1;
        drop(shared);
        handle.join().unwrap();
    }
}

fn rwlocks() {
    let pair = RwLock::new((0u64, 0u64));
    let reads = AtomicUsize::new(0);
    thread::scope(|scope| {
        for id in 0..12 {
            let (pair, reads) = (&pair, &reads);
            scope.spawn(move || {
                for i in 0..3000 {
                    if (i + id) % 8 == 0 {
                        let mut guard = pair.write().unwrap();
                        guard.0 += 1;
                        if i % 1500 == 0 {
                            thread::sleep(Duration::from_millis(1));
                        }
                        guard.1 += 1;
                        if i % 3 == 0 {
                            let guard = std::sync::RwLockWriteGuard::downgrade(guard);
                            assert_eq!(guard.0, guard.1);
                        }
                    } else {
                        let guard = pair.read().unwrap();
                        assert_eq!(guard.0, guard.1);
                        reads.fetch_add(1, Relaxed);
                    }
                }
            });
        }
    });
    println!("{:?} {}", pair.read().unwrap(), reads.load(Relaxed));
    let reader = pair.read().unwrap();
    println!("{} {}", pair.try_read().is_ok(), pair.try_write().is_err());
    drop(reader);
    let writer = pair.write().unwrap();
    println!("{} {}", pair.try_read().is_err(), pair.try_write().is_err());
    drop(writer);
    println!("{}", pair.try_write().is_ok());
}

fn cells() {
    static CELL: OnceLock<String> = OnceLock::new();
    static ONCE: Once = Once::new();
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    let total: usize = thread::scope(|scope| {
        let waiter = scope.spawn(|| CELL.wait().len());
        let once_waiter = scope.spawn(|| {
            ONCE.wait();
            RUNS.load(Relaxed)
        });
        let handles: Vec<_> = (0..16)
            .map(|_| {
                scope.spawn(|| {
                    ONCE.call_once(|| {
                        thread::sleep(Duration::from_millis(5));
                        RUNS.fetch_add(1, Relaxed);
                    });
                    let text = CELL.get_or_init(|| {
                        thread::sleep(Duration::from_millis(5));
                        RUNS.fetch_add(100, Relaxed);
                        "initialized".to_string()
                    });
                    text.len()
                })
            })
            .collect();
        assert_eq!(once_waiter.join().unwrap() % 100, 1);
        handles.into_iter().map(|handle| handle.join().unwrap()).sum::<usize>() + waiter.join().unwrap()
    });
    println!("{total} {}", RUNS.load(Relaxed));
}

fn condvars() {
    let turn = Mutex::new(0);
    let changed = Condvar::new();
    thread::scope(|scope| {
        for id in 0..6 {
            let (turn, changed) = (&turn, &changed);
            scope.spawn(move || {
                for round in 0..200 {
                    let mut guard = changed.wait_while(turn.lock().unwrap(), |t| *t % 6 != id).unwrap();
                    assert_eq!(*guard, round * 6 + id);
                    *guard += 1;
                    changed.notify_all();
                }
            });
        }
    });
    println!("{}", turn.lock().unwrap());
}

fn main() {
    mutexes();
    rwlocks();
    cells();
    condvars();
}
