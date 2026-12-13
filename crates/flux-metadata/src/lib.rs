//! Target configuration, diagnostic rendering, environment handling,
//! Fluxlib archive framing, freshness snapshots, and built-in suites.

pub mod builtins;
pub mod diagnostics;
pub mod env;
pub mod flib;
pub mod identifiers;
pub mod target;

#[cfg(test)]
#[path = "../../../tests/support/scratch.rs"]
mod scratch;
