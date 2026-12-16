//! What one request keeps about files that changed a moment ago.
//!
//! The caches of this process hold a digest only for the stamp of a settled
//! file, because a later write could leave a younger file with the same
//! stamp. A request that follows a build directly therefore finds nothing in
//! them, and would read each library and host tool every time it asks.
//!
//! Such a request may keep the answer until it ends, for a file that last
//! changed [`MARGIN`] before the request began. A write during the request
//! then gives the file another stamp, under which nothing is kept. The file
//! system must record fractions of a second for that. Code that can write
//! files, and could also set the clock of a file, ends what was seen before it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use super::executable::Stamp;

/// A kernel may take the time of a write from its last clock tick, which is
/// at most 10 ms old.
const MARGIN: Duration = Duration::from_millis(20);

#[derive(Clone, Copy)]
struct Request {
    epoch: u64,
    /// Files that changed before this are older than the request.
    before: SystemTime,
}

#[derive(Default)]
struct State {
    /// Every epoch so far, so that none is used twice.
    epochs: u64,
    request: Option<Request>,
}

static STATE: Mutex<State> = Mutex::new(State {
    epochs: 0,
    request: None,
});

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One request of this process. Outside of it nothing is kept.
pub struct RequestScope(());

impl RequestScope {
    #[must_use]
    pub fn enter() -> Self {
        lock(&STATE).begin(SystemTime::now() - MARGIN);
        Self(())
    }
}

impl Drop for RequestScope {
    fn drop(&mut self) {
        lock(&STATE).request = None;
    }
}

impl State {
    fn begin(&mut self, before: SystemTime) {
        self.epochs += 1;
        self.request = Some(Request {
            epoch: self.epochs,
            before,
        });
    }
}

/// Ends everything seen so far, before code runs that can change files.
pub fn forget() {
    let mut state = lock(&STATE);
    if let Some(request) = state.request {
        state.begin(request.before);
    }
}

/// Permission to keep what is read from a file with one stamp. Take it before
/// reading, so that [`forget`] also covers a read that is under way.
#[derive(Clone, Copy)]
pub struct Moment {
    epoch: u64,
    stamp: Stamp,
}

impl Moment {
    /// `None` outside of a request, for a file that changed during it, and
    /// for a settled file, which belongs in a cache of the process.
    pub fn of(stamp: Stamp) -> Option<Self> {
        let request = lock(&STATE).request?;
        (!stamp.settled() && stamp.has_fraction() && stamp.changed_before(request.before))
            .then_some(Self {
                epoch: request.epoch,
                stamp,
            })
    }

    pub fn stamp(&self) -> Stamp {
        self.stamp
    }
}

/// One kind of answer, by the stamp of the file.
pub struct Observed<T> {
    seen: Mutex<(u64, BTreeMap<Stamp, T>)>,
}

impl<T: Clone> Observed<T> {
    pub const fn new() -> Self {
        Self {
            seen: Mutex::new((0, BTreeMap::new())),
        }
    }

    pub fn get(&self, moment: Moment) -> Option<T> {
        let seen = lock(&self.seen);
        (seen.0 == moment.epoch)
            .then(|| seen.1.get(&moment.stamp).cloned())
            .flatten()
    }

    /// Keeps `value` if the file that was read still had the stamp of
    /// `moment` afterwards, which the caller has checked.
    pub fn insert(&self, moment: Moment, value: T) {
        let current = lock(&STATE).request.map(|request| request.epoch);
        if current != Some(moment.epoch) {
            return;
        }
        let mut seen = lock(&self.seen);
        if seen.0 != moment.epoch {
            *seen = (moment.epoch, BTreeMap::new());
        }
        seen.1.insert(moment.stamp, value);
    }
}

impl<T: Clone> Default for Observed<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Files that some thread is reading in order to keep the result. Another
/// thread waits for the result and does not read the file a second time.
pub struct Readers {
    reading: Mutex<BTreeSet<PathBuf>>,
    done: Condvar,
}

/// The right to read one file, until it is dropped.
pub struct Reader<'a> {
    readers: &'a Readers,
    path: &'a Path,
}

impl Readers {
    pub const fn new() -> Self {
        Self {
            reading: Mutex::new(BTreeSet::new()),
            done: Condvar::new(),
        }
    }

    /// Waits until no other thread reads `path`. The caller then looks for
    /// the result of that thread before it reads the file itself.
    pub fn enter<'a>(&'a self, path: &'a Path) -> Reader<'a> {
        let mut reading = lock(&self.reading);
        while !reading.insert(path.to_owned()) {
            reading = self
                .done
                .wait(reading)
                .unwrap_or_else(PoisonError::into_inner);
        }
        Reader {
            readers: self,
            path,
        }
    }
}

impl Default for Readers {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        lock(&self.readers.reading).remove(self.path);
        self.readers.done.notify_all();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn one_thread_reads_a_file_for_all() {
        static READERS: Readers = Readers::new();
        let (path, other) = (Path::new("same"), Path::new("other"));
        let result = Mutex::new(None);
        let reads = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let _reader = READERS.enter(path);
                    let mut result = result.lock().unwrap();
                    if result.is_none() {
                        reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        drop(READERS.enter(other));
                        *result = Some(1);
                    }
                });
            }
        });
        assert_eq!(reads.into_inner(), 1);
    }

    #[test]
    fn observations_end_with_the_request_or_when_code_runs() {
        let path = std::env::temp_dir().join(format!("flux-observation-{}", std::process::id()));
        let stamp = || Stamp::of(&std::fs::metadata(&path).unwrap());
        let seen = Observed::new();
        std::fs::write(&path, "first").unwrap();
        assert!(Moment::of(stamp()).is_none(), "no request is running");
        std::thread::sleep(MARGIN * 2);

        let scope = RequestScope::enter();
        let before = Moment::of(stamp()).unwrap();
        assert_eq!(seen.get(before), None);
        seen.insert(before, 1);
        assert_eq!(seen.get(Moment::of(stamp()).unwrap()), Some(1));

        // The request replaces the file itself.
        std::fs::write(&path, "other").unwrap();
        assert!(Moment::of(stamp()).is_none());

        forget();
        // A read that began before the code ran says nothing afterwards.
        seen.insert(before, 2);
        drop(scope);

        let scope = RequestScope::enter();
        assert!(Moment::of(stamp()).is_none(), "changed too recently");
        drop(scope);
        std::thread::sleep(MARGIN * 2);
        let _scope = RequestScope::enter();
        let next = Moment::of(stamp()).unwrap();
        assert_eq!(seen.get(next), None);
        seen.insert(next, 3);
        forget();
        assert_eq!(seen.get(Moment::of(stamp()).unwrap()), None);
        std::fs::remove_file(&path).unwrap();
    }
}
