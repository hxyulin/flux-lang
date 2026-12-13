//! Compilation session, semantic Fluxlib pipeline, native build orchestration,
//! and reusable compilation caches.

pub mod artifact_cache;
pub mod backend_units;
pub mod build;
pub mod flib_build;
pub mod host_cache;
pub mod native_link;
pub mod options;
pub mod probe;
pub mod proc_macro_native;
pub mod semantic;
pub mod session;

pub use options::{BuildOptions, CrateType};
pub use session::{
    DaemonServingGuard, DeferHook, DeferHookGuard, Session, SessionConfig, SessionStats,
};
