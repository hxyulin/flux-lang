//! Running a program in this process under keel's JIT instead of linking an
//! executable and starting it.

use crate::{NativeLink, ObjectInput};

/// Loads `objects`, Mach-O object bytes that together define `main`, into a
/// new JIT image and calls `main` with `args`, the program name first. A
/// program that calls `exit` ends this process.
///
/// # Errors
/// Returns an error for native libraries other than the system's, which the
/// JIT cannot load yet, or when loading fails.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub fn run(
    objects: &[ObjectInput<'_>],
    native: &NativeLink,
    args: &[String],
) -> Result<i32, String> {
    if let Some(library) = native.libraries.iter().find(|library| {
        !matches!(
            library.name.as_str(),
            "c" | "m" | "System" | "pthread" | "c++"
        )
    }) {
        return Err(format!(
            "native library `{}` cannot be used with --jit yet",
            library.name
        ));
    }
    let jit = keel_jit::Jit::new(keel_jit::Options::default())?;
    let units = objects
        .iter()
        .map(|object| keel_jit::Unit::MachO {
            name: object.name.to_owned(),
            bytes: object.bytes.into(),
        })
        .collect();
    jit.load(units)?;
    jit.run_main(args)
}

/// The JIT runs on arm64 macOS only.
///
/// # Errors
/// Always.
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
pub fn run(_: &[ObjectInput<'_>], _: &NativeLink, _: &[String]) -> Result<i32, String> {
    Err("--jit is only supported on arm64 macOS".into())
}
