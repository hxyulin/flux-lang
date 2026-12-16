//! Host integration shared by the driver and source-graph validation harnesses.

pub use flux_driver::build::{jit_exec, run_pending_jit};
pub use flux_metadata::{builtins, identifiers};
pub use flux_proc_macro_host as proc_macro;

pub mod flib {
    pub use flux_driver::semantic;
    pub use flux_metadata::flib::*;
}

mod cargo;
mod daemon;
mod doctest;
mod driver;
mod package;

pub use driver::{compiler_main, package_main};

use flux_codegen::workers as backend_workers;
use flux_driver::{
    BuildOptions, CrateType, artifact_cache, build, compile_ahead, flib_build, host_cache,
    native_link, probe, proc_macro_native, read_ahead,
};
use flux_metadata::target;

#[cfg(test)]
#[path = "../../../tests/support/scratch.rs"]
mod scratch;
