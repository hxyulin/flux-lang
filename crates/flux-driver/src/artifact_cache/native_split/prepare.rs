use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use flux_codegen::{NativeLink, ObjectInput};
use flux_metadata::flib::executable::Stamp;
use serde::{Deserialize, Serialize};

use super::macho::{Interface, Main};

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Dependencies {
    sdk: PathBuf,
    files: Vec<(PathBuf, Stamp)>,
    missing: Vec<PathBuf>,
    search_misses: Vec<PathBuf>,
}

fn stamp(path: &Path) -> Option<Stamp> {
    fs::metadata(path)
        .ok()
        .filter(|entry| entry.is_file())
        .map(|entry| Stamp::of(&entry))
}

fn missing(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound)
}

impl Dependencies {
    pub(super) fn current(&self) -> bool {
        crate::host_cache::discover_sdk_for_probe().as_ref() == Some(&self.sdk)
            && self
                .files
                .iter()
                .all(|(path, prior)| stamp(path) == Some(*prior))
            && self.missing.iter().all(|path| missing(path))
            && self.search_misses.iter().all(|path| !path.is_file())
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn in_output(output: &Path) -> Option<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let parent = output.parent()?.canonicalize().ok()?;
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_nanos();
        let dir = parent.join(format!(
            ".flux-split-{}-{time}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).ok()?;
        Some(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct LinkPaths {
    files: BTreeSet<PathBuf>,
    missing: BTreeSet<PathBuf>,
}

/// A Darwin linker dependency stream has one opcode per NUL-terminated path.
fn link_paths(bytes: &[u8], temporary: &Path) -> Option<LinkPaths> {
    let mut rest = bytes;
    let mut files = BTreeSet::new();
    let mut missing = BTreeSet::new();
    while let Some((&opcode, next)) = rest.split_first() {
        let end = next.iter().position(|&byte| byte == 0)?;
        rest = &next[end + 1..];
        let destination = match opcode {
            0 | 0x40 => continue,
            0x10 => &mut files,
            0x11 => &mut missing,
            _ => return None,
        };
        let path = PathBuf::from(OsString::from_vec(next[..end].to_vec()));
        if !path.is_absolute() {
            return None;
        }
        if !path.starts_with(temporary) {
            destination.insert(path);
        }
    }
    Some(LinkPaths { files, missing })
}

pub(super) fn library(
    inputs: &[ObjectInput<'_>],
    native: &NativeLink,
    output: &Path,
    hot: usize,
    interface: Interface,
    public_exports: Option<&BTreeSet<String>>,
    timings: bool,
) -> Option<super::Prepared> {
    let root_unit = public_exports.is_some();
    let sdk = crate::host_cache::discover_sdk_for_probe()?;
    let libraries = flux_codegen::macos_link_inputs(native, &sdk).ok()?;
    let select = Command::new("/usr/bin/xcrun")
        .args(["--find", "ld"])
        .output()
        .ok()?;
    if !select.status.success() {
        return None;
    }
    let linker_path = PathBuf::from(OsString::from_vec(select.stdout.trim_ascii_end().to_vec()));
    let linker_stamp = stamp(&linker_path)?;
    let scratch = Scratch::in_output(output)?;
    let group = scratch.0.file_name()?.to_str()?;
    let name = format!("{group}.dylib");
    let final_path = scratch.0.parent()?.join(&name);
    let install_name = format!("@loader_path/{name}");
    let staged = scratch.0.join("stable.dylib");
    let dep_info = scratch.0.join("stable.dep");
    let mut main = Main::default();
    let mut paths = Vec::with_capacity(inputs.len());
    for (index, input) in inputs.iter().enumerate() {
        if index == hot || Some(index) == interface.dependency_index() {
            continue;
        }
        let bytes = main.stable(input.bytes, &interface)?;
        let path = scratch.0.join(format!("{index}.o"));
        fs::write(&path, &bytes).ok()?;
        paths.push(path);
    }
    if !main.one() {
        return None;
    }
    let exports = if root_unit {
        main.hot_exports
    } else {
        interface.exports().cloned().collect()
    };
    if exports.is_empty() {
        return None;
    }
    let export_list = scratch.0.join("stable.exports");
    if let Some(public_exports) = public_exports {
        main.library_exports.extend(public_exports.iter().cloned());
        let mut text = String::new();
        for symbol in &main.library_exports {
            text.push_str(symbol);
            text.push('\n');
        }
        fs::write(&export_list, text).ok()?;
    }

    let settings = sdk.join("SDKSettings.json");
    let settings_stamp = stamp(&settings)?;
    let version: serde_json::Value = serde_json::from_slice(&fs::read(&settings).ok()?).ok()?;
    let version = version.get("Version")?.as_str()?;
    let link = || -> Option<LinkPaths> {
        let mut command = Command::new(&linker_path);
        command
            .args([
                "-dylib",
                "-arch",
                "arm64",
                "-platform_version",
                "macos",
                "11.0",
                version,
            ])
            .arg("-syslibroot")
            .arg(&sdk)
            .args(["-install_name", &install_name, "-adhoc_codesign"])
            .args(exports.iter().flat_map(|name| ["-U", name.as_str()]));
        if root_unit {
            command
                .args(["-dead_strip", "-exported_symbols_list"])
                .arg(&export_list);
        }
        let result = command
            .arg("-dependency_info")
            .arg(&dep_info)
            .arg("-o")
            .arg(&staged)
            .args(&paths)
            .args(libraries.files.iter().filter(|path| **path != settings))
            .output()
            .ok()?;
        if !result.status.success() {
            if timings {
                eprintln!(
                    "native split linker: {}",
                    String::from_utf8_lossy(&result.stderr)
                );
            }
            return None;
        }
        link_paths(&fs::read(&dep_info).ok()?, &scratch.0)
    };

    // Check the last settled closure before linking. It can stand in for
    // discovery only if ld observes exactly those inputs and search misses.
    // Keep just the most recent proof, never the objects or linked image.
    static LAST_INPUTS: std::sync::Mutex<Option<(LinkPaths, Dependencies)>> =
        std::sync::Mutex::new(None);
    let previous = LAST_INPUTS
        .try_lock()
        .ok()?
        .take()
        .filter(|(_, proof)| proof.current());
    let paths = link()?;
    let mut inputs = paths.files.clone();
    inputs.insert(linker_path.clone());
    inputs.extend(libraries.files.iter().cloned());
    let proof = Dependencies {
        sdk: sdk.clone(),
        files: inputs
            .into_iter()
            .map(|path| {
                let path = std::path::absolute(path).ok()?;
                let observed = stamp(&path)?;
                observed.settled().then_some((path, observed))
            })
            .collect::<Option<_>>()?,
        missing: paths.missing.iter().cloned().collect(),
        search_misses: libraries
            .missing_candidates
            .iter()
            .map(std::path::absolute)
            .collect::<Result<_, _>>()
            .ok()?,
    };
    if stamp(&settings)? != settings_stamp
        || stamp(&linker_path)? != linker_stamp
        || !proof.current()
    {
        return None;
    }
    if previous.is_some_and(|(prior, inputs)| prior == paths && inputs == proof) {
        if timings {
            eprintln!("reused verified native link inputs");
        }
    } else if link()? != paths || !proof.current() {
        return None;
    }
    *LAST_INPUTS.try_lock().ok()? = Some((paths, proof.clone()));
    let exports = if let Some(public_exports) = public_exports {
        let imports = super::macho::bridge_symbols(&fs::read(&staged).ok()?, public_exports)?;
        if imports.is_empty() || !imports.is_subset(&exports) {
            return None;
        }
        imports
    } else {
        exports
    };
    let root_exports = root_unit.then(|| exports.iter().cloned().collect());
    let linker =
        flux_codegen::jit::NativeSplitLinker::new(&staged, &sdk, native, root_exports).ok()?;
    if !proof.current() {
        return None;
    }
    let digest = super::super::hash_file(&staged).ok()?;
    fs::rename(&staged, &final_path).ok()?;
    let published = super::Published {
        request: native.into(),
        stamp: stamp(&final_path)?,
        path: final_path,
        digest,
        dependencies: proof,
        root_unit,
    };
    Some(super::Prepared {
        hot,
        providers: None,
        interface,
        exports,
        published,
        linker,
    })
}

pub(super) fn write_root<'a>(
    prepared: &super::Prepared,
    hot: &[u8],
    dependencies: impl Iterator<Item = &'a [u8]>,
    output: &Path,
    parent_current: impl FnOnce() -> bool,
    timings: bool,
) -> bool {
    let Some(scratch) = Scratch::in_output(output) else {
        return false;
    };
    let Some(name) = output.file_name() else {
        return false;
    };
    let staged = scratch.0.join(name);
    if let Err(error) = prepared
        .linker
        .write_with_dependencies(hot, dependencies, &staged)
    {
        if timings {
            eprintln!("native root link: {error}");
        }
        return false;
    }
    if prepared.providers.is_some()
        && fs::read(&staged)
            .ok()
            .and_then(|bytes| super::macho::closed_image(&bytes, &prepared.exports))
            .is_none()
    {
        return false;
    }
    parent_current() && prepared.published.inputs_current() && fs::rename(staged, output).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependency_stream_preserves_existing_and_missing_inputs() {
        let data = b"\0ld\0\x10/sdk/libSystem.tbd\0\x10/tmp/stage/0.o\0\x11/sdk/libSystem.dylib\0\x40/tmp/stage/native.dylib\0";
        let paths = link_paths(data, Path::new("/tmp/stage")).unwrap();
        assert_eq!(paths.files, [PathBuf::from("/sdk/libSystem.tbd")].into());
        assert_eq!(
            paths.missing,
            [PathBuf::from("/sdk/libSystem.dylib")].into()
        );
        assert!(link_paths(&data[..data.len() - 1], Path::new("/tmp/stage")).is_none());
        assert!(link_paths(b"\x15/unknown\0", Path::new("/tmp/stage")).is_none());
    }
}
