//! Explicit compilation session state and centralized cache coordination.
//!
//! Long-lived drivers (such as the Flux daemon) use [`Session`] to manage
//! daemon-serving mode, deferred command hooks, and process-wide bounded
//! caches across `flux-metadata`, `flux-proc-macro-host`, and `flux-driver`.

use std::process::Command;
use std::sync::{Mutex, PoisonError};

/// Callback installed by a host daemon to capture commands that must run on
/// the client side instead of inside the daemon process.
pub type DeferHook = fn(&Command, Option<u8>) -> bool;

/// Release previous contents outside the lock. Dropping a compiler graph
/// can free many allocations or close retained archive descriptors.
pub(crate) fn reset<T: Default>(cache: &Mutex<T>) {
    let old = std::mem::take(&mut *cache.lock().unwrap_or_else(PoisonError::into_inner));
    drop(old);
}

static DEFER_HOOK: Mutex<Option<DeferHook>> = Mutex::new(None);

/// Configuration for a driver [`Session`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionConfig {
    pub daemon_serving: bool,
}

/// Snapshot of process-wide in-memory cache occupancy coordinated by [`Session`].
///
/// Native images and specialization object buffers are cleared with the session
/// but are not included in these front-end counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionStats {
    pub daemon_serving: bool,
    pub stamped_artifacts: usize,
    pub file_digests: usize,
    pub proc_macro_hashed_files: usize,
    pub proc_macro_rustc_exports: usize,
    pub checked_body_functions: usize,
    pub checked_dependency_cached: bool,
    pub shown_warnings: usize,
}

/// Explicit coordinator for driver lifecycle state and bounded in-memory caches.
#[derive(Debug, Clone, Copy, Default)]
pub struct Session {
    config: SessionConfig,
}

impl Session {
    pub const fn new(config: SessionConfig) -> Self {
        Self { config }
    }

    pub const fn daemon() -> Self {
        Self::new(SessionConfig {
            daemon_serving: true,
        })
    }

    pub const fn config(&self) -> SessionConfig {
        self.config
    }

    /// Enters this session's `daemon_serving` mode until the returned guard is dropped.
    pub fn enter(&self) -> DaemonServingGuard {
        let previous = set_daemon_serving(self.config.daemon_serving);
        DaemonServingGuard { previous }
    }

    /// Reports current occupancy of the tracked front-end caches.
    pub fn stats() -> SessionStats {
        let proc_macro = flux_proc_macro_host::cache_stats();
        let (checked_body_functions, checked_dependency_cached, shown_warnings) =
            crate::flib_build::cache_stats();
        SessionStats {
            daemon_serving: daemon_serving(),
            stamped_artifacts: crate::semantic::cache_len(),
            file_digests: flux_metadata::flib::freshness::cache_len(),
            proc_macro_hashed_files: proc_macro.hashed_files,
            proc_macro_rustc_exports: proc_macro.rustc_exports,
            checked_body_functions,
            checked_dependency_cached,
            shown_warnings,
        }
    }

    /// Clears all process-wide bounded in-memory caches across `semantic`,
    /// `check_bodies`, `check_dependencies`, `shown_warnings`, `freshness`,
    /// and `flux-proc-macro-host`.
    pub fn clear_caches() {
        crate::semantic::clear_cache();
        crate::flib_build::clear_caches();
        crate::artifact_cache::clear_cache();
        crate::host_cache::clear();
        flux_metadata::flib::freshness::clear_cache();
        flux_proc_macro_host::clear_caches();
    }

    /// Forgets which artifact warning files were printed during the last request.
    pub fn forget_shown_warnings() {
        crate::flib_build::forget_shown_warnings();
    }
}

/// Whether this process is serving builds as a long-lived daemon.
pub fn daemon_serving() -> bool {
    flux_metadata::env::daemon_serving()
}

/// Whether a cache that serves later requests is on. It is by default in a
/// daemon. The environment variable turns it on, or off with the value `0`.
pub(crate) fn daemon_cache(variable: &str) -> bool {
    std::env::var_os(variable).map_or_else(daemon_serving, |value| value != "0")
}

/// Sets whether this process is serving builds as a daemon, returning the
/// previous flag value.
pub fn set_daemon_serving(serving: bool) -> bool {
    flux_metadata::env::set_daemon_serving(serving)
}

/// RAII guard that restores the previous `daemon_serving` state on drop.
pub struct DaemonServingGuard {
    previous: bool,
}

impl Drop for DaemonServingGuard {
    fn drop(&mut self) {
        set_daemon_serving(self.previous);
    }
}

/// Enables `daemon_serving` for the lifetime of the returned guard.
pub fn enter_daemon_serving() -> DaemonServingGuard {
    Session::daemon().enter()
}

/// Installs or clears the deferred-command hook, returning the previous hook.
pub fn set_defer_hook(hook: Option<DeferHook>) -> Option<DeferHook> {
    let mut slot = DEFER_HOOK.lock().unwrap_or_else(PoisonError::into_inner);
    std::mem::replace(&mut *slot, hook)
}

/// RAII guard that restores the previous deferred-command hook on drop.
pub struct DeferHookGuard {
    previous: Option<DeferHook>,
}

impl Drop for DeferHookGuard {
    fn drop(&mut self) {
        *DEFER_HOOK.lock().unwrap_or_else(PoisonError::into_inner) = self.previous;
    }
}

/// Installs `hook` until the returned guard is dropped.
pub fn install_defer_hook(hook: DeferHook) -> DeferHookGuard {
    DeferHookGuard {
        previous: set_defer_hook(Some(hook)),
    }
}

/// Forwards `command` to the active deferred-command hook if one is installed.
/// Returns `true` when the hook accepted the command, or `false` when the
/// caller should run it directly.
pub fn defer_command(command: &Command, failure: Option<u8>) -> bool {
    let hook = *DEFER_HOOK.lock().unwrap_or_else(PoisonError::into_inner);
    hook.is_some_and(|defer| defer(command, failure))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static HOOK_CALLS: AtomicUsize = AtomicUsize::new(0);

    fn record_hook(_command: &Command, _failure: Option<u8>) -> bool {
        HOOK_CALLS.fetch_add(1, Ordering::Relaxed);
        true
    }

    #[test]
    fn daemon_serving_guard_sets_and_restores_flag() {
        let initial = daemon_serving();
        {
            let _guard = enter_daemon_serving();
            assert!(daemon_serving());
            assert!(Session::stats().daemon_serving);
        }
        assert_eq!(daemon_serving(), initial);
    }

    #[test]
    fn defer_hook_guard_routes_and_restores_commands() {
        let command = Command::new("true");
        assert!(!defer_command(&command, None));
        let before = HOOK_CALLS.load(Ordering::Relaxed);
        {
            let _guard = install_defer_hook(record_hook);
            assert!(defer_command(&command, Some(1)));
            assert_eq!(HOOK_CALLS.load(Ordering::Relaxed), before + 1);
        }
        assert!(!defer_command(&command, None));
    }

    #[test]
    fn clear_caches_resets_session_cache_counters() {
        let _guard = crate::semantic::CACHE_TEST_LOCK.lock().unwrap();
        Session::clear_caches();
        let stats = Session::stats();
        assert_eq!(stats.stamped_artifacts, 0);
        assert_eq!(stats.file_digests, 0);
        assert_eq!(stats.proc_macro_hashed_files, 0);
        assert_eq!(stats.proc_macro_rustc_exports, 0);
        assert_eq!(stats.checked_body_functions, 0);
        assert!(!stats.checked_dependency_cached);
        assert_eq!(stats.shown_warnings, 0);
    }
}
