//! Compilation session, semantic Fluxlib pipeline, native build orchestration,
//! and reusable compilation caches.

pub mod artifact_cache;
pub mod backend_units;
pub mod build;
pub mod compile_ahead;
mod crate_rows;
pub mod flib_build;
mod hex_bytes;
pub mod host_cache;
mod host_purity;
pub mod native_link;
pub mod options;
pub mod probe;
pub mod proc_macro_native;
pub mod read_ahead;
pub mod semantic;
pub mod session;
mod visible_items;

pub use options::{BuildOptions, CrateType};
pub use session::{
    DaemonServingGuard, DeferHook, DeferHookGuard, Session, SessionConfig, SessionStats,
};

use flux_codegen::workers as backend_workers;
use flux_metadata::{builtins, identifiers};
use flux_proc_macro_host as proc_macro;

mod flib {
    pub use crate::semantic;
    pub use flux_metadata::flib::*;
}

#[cfg(test)]
#[path = "../../../tests/support/scratch.rs"]
mod scratch;
