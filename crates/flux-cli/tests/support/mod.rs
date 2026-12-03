//! Shared mechanics for compiler integration tests; graph policy stays in each suite.
#![allow(
    dead_code,
    reason = "each integration binary uses a different subset of the shared harness"
)]
pub mod inventory;
pub mod keel_ir;
pub mod oracle;
pub mod process;

#[path = "../../../../tests/support/cases.rs"]
pub mod cases;
#[path = "../../../../tests/support/scratch.rs"]
pub mod scratch;

/// Uses ordinary drop checking for standalone host copies of allocation code.
pub fn stable_drop_impls(source: &str) -> String {
    source
        .replace("unsafe impl<#[may_dangle] T>", "impl<T>")
        .replace("unsafe impl<#[may_dangle] T: ?Sized>", "impl<T: ?Sized>")
}

pub fn stable_once_lock_source(
    source: &std::path::Path,
    directory: &std::path::Path,
) -> std::path::PathBuf {
    let path = directory.join("once_lock.rs");
    let source = std::fs::read_to_string(source).unwrap();
    // Host runtime fixtures use stable rustc. Flux checks the actual drop contract separately.
    let source = stable_drop_impls(&source);
    std::fs::write(&path, source).unwrap();
    path
}
