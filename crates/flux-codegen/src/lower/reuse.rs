//! Keel functions that a long-lived process keeps between builds of a whole
//! program.
//!
//! Without optimization, lowering an instance of a whole program reads its
//! own MIR body and what the crates' interface hashes cover: items,
//! signatures, function summaries, generic and inline bodies, closures and
//! constants. It also reads which instances are reified, because that picks
//! a callee's calling convention. The caller hashes the interfaces and the
//! configuration into an environment, and lowering adds the reified set.
//! An instance is then keyed by its symbol and the identity of its body, and
//! one with the same key gets the functions and data it made last time.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use keel_ir::{DataObject, Function};
use rustc_hash::FxHashMap;

use flux_hir::FunctionId;

/// What lets [`crate::lower_program`] reuse the instances of an earlier build
/// in this process.
pub struct ProgramReuse<'a> {
    /// Names the program among the others this process builds.
    pub program: [u8; 32],
    /// Everything an instance reads besides its own body.
    pub environment: [u8; 32],
    /// The identity of a function's body: [`COVERED`] when the environment
    /// covers it, or `None` when it is unknown and must be lowered again.
    pub body: &'a (dyn Fn(FunctionId) -> Option<[u8; 32]> + Sync),
}

/// The body identity of a function whose body the environment covers.
pub const COVERED: [u8; 32] = [0; 32];

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Monotonic sequence assigned to each build so an older build's background
/// store thread can never overwrite a newer build's cache entry.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// The latest generation of each program, most recently built last.
static PROGRAMS: Mutex<Vec<([u8; 32], Arc<Generation>)>> = Mutex::new(Vec::new());

/// How many programs keep their instances. A build script is a program too.
const PROGRAMS_KEPT: usize = 4;

/// Keeps lowered instances for later builds in this process.
pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

pub(super) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// What one build of a program lowered.
struct Generation {
    sequence: u64,
    environment: [u8; 32],
    instances: FxHashMap<String, Arc<Entry>>,
}

/// What lowering one instance made.
pub(super) struct Entry {
    body: [u8; 32],
    pub(super) functions: Vec<Function>,
    pub(super) generated: Vec<Function>,
    pub(super) data: Vec<DataObject>,
    pub(super) uses_abort: bool,
}

pub(super) type Kept = (String, Arc<Entry>);

/// One build's view of the instances kept from the last.
pub(super) struct Session<'a> {
    sequence: u64,
    program: [u8; 32],
    environment: [u8; 32],
    body: &'a (dyn Fn(FunctionId) -> Option<[u8; 32]> + Sync),
    previous: Option<Arc<Generation>>,
    reused: AtomicUsize,
}

impl<'a> Session<'a> {
    /// `reified` is the sorted symbols of the reified instances.
    pub(super) fn start(reuse: &ProgramReuse<'a>, reified: &[String]) -> Self {
        let sequence = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let mut key = Vec::with_capacity(64 + reified.len() * 64);
        key.extend_from_slice(b"flux-lowering-reuse-v1");
        key.extend_from_slice(&reuse.environment);
        for symbol in reified {
            key.extend_from_slice(&(symbol.len() as u64).to_le_bytes());
            key.extend_from_slice(symbol.as_bytes());
        }
        let environment = crate::digest::digest(&key);
        let programs = PROGRAMS.lock().unwrap_or_else(|e| e.into_inner());
        let previous = programs
            .iter()
            .find(|(program, generation)| {
                *program == reuse.program && generation.environment == environment
            })
            .map(|(_, generation)| Arc::clone(generation));
        Session {
            sequence,
            program: reuse.program,
            environment,
            body: reuse.body,
            previous,
            reused: AtomicUsize::new(0),
        }
    }

    /// The identity of `function`'s body, if it is known.
    pub(super) fn body(&self, function: FunctionId) -> Option<[u8; 32]> {
        (self.body)(function)
    }

    /// The entry of the instance named `symbol`, if its body is unchanged.
    pub(super) fn reusable(&self, symbol: &str, body: [u8; 32]) -> Option<&Arc<Entry>> {
        let entry = self.previous.as_ref()?.instances.get(symbol)?;
        if entry.body != body {
            return None;
        }
        self.reused.fetch_add(1, Ordering::Relaxed);
        Some(entry)
    }

    /// How many instances came from the last build.
    pub(super) fn reused(&self) -> usize {
        self.reused.load(Ordering::Relaxed)
    }

    /// Keeps this build's instances in place of the last build's. The build
    /// does not wait: until the new generation is stored, a later build of
    /// the program finds the old one or none, and lowers more.
    pub(super) fn finish(self, kept: Vec<Kept>) {
        let (sequence, program, environment) = (self.sequence, self.program, self.environment);
        drop(self);
        let store = move || {
            let generation = Arc::new(Generation {
                sequence,
                environment,
                instances: kept.into_iter().collect(),
            });
            store_generation(program, generation);
        };
        // Without a thread, the next build lowers everything again.
        let _ = std::thread::Builder::new()
            .name("flux lowering reuse".into())
            .spawn(store);
    }
}

fn store_generation(program: [u8; 32], generation: Arc<Generation>) {
    // Drop the old generations outside the lock.
    let _dropped = {
        let mut programs = PROGRAMS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = programs.iter().position(|(key, _)| *key == program) {
            if programs[index].1.sequence >= generation.sequence {
                return;
            }
            let previous = programs.remove(index);
            programs.push((program, generation));
            let evicted = programs.len().saturating_sub(PROGRAMS_KEPT);
            let evicted: Vec<_> = programs.drain(..evicted).collect();
            (Some(previous), evicted)
        } else {
            programs.push((program, generation));
            let evicted = programs.len().saturating_sub(PROGRAMS_KEPT);
            let evicted: Vec<_> = programs.drain(..evicted).collect();
            (None, evicted)
        }
    };
}

impl Entry {
    pub(super) fn new(
        body: [u8; 32],
        functions: Vec<Function>,
        generated: Vec<Function>,
        data: Vec<DataObject>,
        uses_abort: bool,
    ) -> Self {
        Entry {
            body,
            functions,
            generated,
            data,
            uses_abort,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_generation_does_not_overwrite_newer_generation() {
        let program = [0xAB; 32];
        let env_old = [0x11; 32];
        let env_new = [0x22; 32];
        let older = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let newer = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);

        // Simulate the newer build storing first, then the older build's thread arriving late.
        store_generation(
            program,
            Arc::new(Generation {
                sequence: newer,
                environment: env_new,
                instances: FxHashMap::default(),
            }),
        );
        store_generation(
            program,
            Arc::new(Generation {
                sequence: older,
                environment: env_old,
                instances: FxHashMap::default(),
            }),
        );

        let programs = PROGRAMS.lock().unwrap_or_else(|e| e.into_inner());
        let stored = programs
            .iter()
            .find(|(key, _)| *key == program)
            .map(|(_, g)| (g.sequence, g.environment));
        assert_eq!(stored, Some((newer, env_new)));
    }
}
