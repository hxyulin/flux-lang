//! Inputs read while expanding a source crate, retained for artifact identity.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Actual file contents and environment values consumed by macro expansion.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackedInputs {
    /// Physical include paths and SHA-256 digests of the exact bytes read.
    pub files: BTreeMap<PathBuf, [u8; 32]>,
    /// Variable names and their values, including absent `option_env!` inputs.
    pub environment: BTreeMap<String, Option<String>>,
    /// Successful host output, including body expansions without stored parses.
    pub macro_outputs: Vec<Vec<crate::ProcMacroToken>>,
}

#[derive(Debug, Default)]
pub(crate) struct InputTrace {
    // Tree forks share imported macro outputs until they record a new input.
    inputs: Mutex<Arc<TrackedInputs>>,
    source_positions: Mutex<BTreeMap<crate::FileId, u32>>,
    observations: AtomicU64,
    macro_invocations: AtomicU32,
    macro_needs_expansion: AtomicBool,
    inherited_environment: Arc<BTreeMap<String, String>>,
}

impl InputTrace {
    pub(crate) fn inheriting(environment: Arc<BTreeMap<String, String>>) -> Self {
        Self {
            inherited_environment: environment,
            ..Self::default()
        }
    }

    pub(crate) fn from_inputs(inputs: TrackedInputs) -> Self {
        // An archive preserves the outputs, but cannot certify the host's report.
        let needs_expansion = !inputs.macro_outputs.is_empty();
        let macro_invocations = inputs.macro_outputs.len() as u32;
        Self {
            inputs: Mutex::new(Arc::new(inputs)),
            source_positions: Mutex::default(),
            observations: AtomicU64::default(),
            macro_invocations: AtomicU32::new(macro_invocations),
            macro_needs_expansion: AtomicBool::new(needs_expansion),
            inherited_environment: Arc::default(),
        }
    }
}
impl Clone for InputTrace {
    fn clone(&self) -> Self {
        let inputs = self.inputs.lock().expect("input trace lock poisoned");
        Self {
            inputs: Mutex::new(inputs.clone()),
            source_positions: Mutex::new(
                self.source_positions
                    .lock()
                    .expect("source position trace poisoned")
                    .clone(),
            ),
            observations: AtomicU64::new(self.observations.load(Ordering::Relaxed)),
            macro_invocations: AtomicU32::new(self.macro_invocations.load(Ordering::Relaxed)),
            macro_needs_expansion: AtomicBool::new(
                self.macro_needs_expansion.load(Ordering::Relaxed),
            ),
            inherited_environment: self.inherited_environment.clone(),
        }
    }
}

impl crate::CrateData {
    pub(crate) fn observe_source_position(&self, file: crate::FileId, offset: u32) {
        let mut positions = self
            .input_trace
            .source_positions
            .lock()
            .expect("source position trace poisoned");
        let last = positions.entry(file).or_insert(offset);
        *last = (*last).max(offset);
    }

    /// The last byte position in this file used by a location-sensitive macro.
    /// Only source lowering in this process supplies these observations.
    pub fn last_observed_source_position(&self, file: crate::FileId) -> Option<u32> {
        self.input_trace
            .source_positions
            .lock()
            .expect("source position trace poisoned")
            .get(&file)
            .copied()
    }

    pub(crate) fn environment_variable(&self, name: &str) -> Result<String, std::env::VarError> {
        let Some(environment) = &self.environment else {
            return std::env::var(name);
        };
        environment
            .get(name)
            .or_else(|| self.input_trace.inherited_environment.get(name))
            .cloned()
            .ok_or(std::env::VarError::NotPresent)
    }

    /// Counts external read and host expansion attempts, including repeats.
    /// Compare within one compilation before and after a lowering phase.
    pub fn observation_count(&self) -> u64 {
        self.input_trace.observations.load(Ordering::Relaxed)
    }

    pub(crate) fn observe_input(&self) {
        self.input_trace
            .observations
            .fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn observe_macro_invocation(&self) -> u32 {
        self.observe_input();
        self.input_trace
            .macro_invocations
            .fetch_add(1, Ordering::Relaxed)
    }

    /// Whether lowering executed a host macro, including empty expansions.
    pub fn expanded_host_macros(&self) -> bool {
        !self
            .input_trace
            .inputs
            .lock()
            .expect("input trace lock poisoned")
            .macro_outputs
            .is_empty()
    }

    /// Returns a snapshot of the inputs actually consumed by this crate.
    pub fn tracked_inputs(&self) -> TrackedInputs {
        self.with_tracked_inputs(TrackedInputs::clone)
    }

    /// Reads a consistent trace without copying macro tokens.
    pub fn with_tracked_inputs<R>(&self, read: impl FnOnce(&TrackedInputs) -> R) -> R {
        let trace = self
            .input_trace
            .inputs
            .lock()
            .expect("input trace lock poisoned");
        read(&trace)
    }

    /// Whether any successful host macro needs expansion to check its current output.
    pub fn macro_inputs_require_expansion(&self) -> bool {
        self.input_trace
            .macro_needs_expansion
            .load(Ordering::Relaxed)
    }

    pub(crate) fn record_macro_output(
        &self,
        tokens: &[crate::ProcMacroToken],
        no_tracked_inputs: bool,
    ) {
        let mut trace = self
            .input_trace
            .inputs
            .lock()
            .expect("input trace lock poisoned");
        if !no_tracked_inputs {
            self.input_trace
                .macro_needs_expansion
                .store(true, Ordering::Relaxed);
        }
        Arc::make_mut(&mut trace)
            .macro_outputs
            .push(tokens.to_vec());
    }

    pub(crate) fn record_file_input(&self, path: PathBuf, bytes: &[u8]) -> Result<(), String> {
        let digest = crate::flib::digest(bytes);
        let mut trace = self
            .input_trace
            .inputs
            .lock()
            .expect("input trace lock poisoned");
        if let Some(previous) = trace.files.get(&path) {
            return if *previous == digest {
                Ok(())
            } else {
                Err(format!(
                    "input changed during compilation: {}",
                    path.display()
                ))
            };
        }
        Arc::make_mut(&mut trace).files.insert(path, digest);
        Ok(())
    }

    pub(crate) fn record_environment_input(
        &self,
        name: &str,
        value: Option<&str>,
    ) -> Result<(), String> {
        let mut trace = self
            .input_trace
            .inputs
            .lock()
            .expect("input trace lock poisoned");
        if let Some(previous) = trace.environment.get(name) {
            return if previous.as_deref() == value {
                Ok(())
            } else {
                Err(format!(
                    "environment variable changed during compilation: {name}"
                ))
            };
        }
        Arc::make_mut(&mut trace)
            .environment
            .insert(name.to_owned(), value.map(str::to_owned));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_clone_is_a_snapshot_and_conflicting_reads_fail() {
        let mut db = crate::SourceDb::new();
        let root = db.add("trace.rs", "pub fn value() {}");
        let hir = crate::lower(&mut db, root, flux_intern::Symbol::intern("trace"));
        let id = hir.items.crates.len() - 1;
        let crate_data = &hir.items.crates[id];
        crate_data
            .record_file_input(PathBuf::from("input"), b"first")
            .unwrap();
        crate_data
            .record_environment_input("NAME", Some("first"))
            .unwrap();
        crate_data.record_macro_output(&[], true);
        let snapshot = crate_data.clone();
        crate_data.record_macro_output(&[], false);
        crate_data
            .record_file_input(PathBuf::from("other"), b"second")
            .unwrap();
        assert!(
            !snapshot
                .tracked_inputs()
                .files
                .contains_key(&PathBuf::from("other"))
        );
        assert!(
            crate_data
                .record_file_input(PathBuf::from("input"), b"changed")
                .is_err()
        );
        assert!(crate_data.record_environment_input("NAME", None).is_err());
        assert_eq!(snapshot.tracked_inputs().macro_outputs.len(), 1);
        assert_eq!(crate_data.tracked_inputs().macro_outputs.len(), 2);
        assert!(!snapshot.macro_inputs_require_expansion());
        assert!(crate_data.macro_inputs_require_expansion());
    }
}
