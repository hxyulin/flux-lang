//! Confirms a system SDK selection without asking `xcrun` again.
//!
//! `xcrun` chooses an SDK from the selected developer directory and the SDKs
//! in it. Flux reads the same files and links and compares their digest with
//! the one from before an earlier answer. Any difference, an environment
//! override or an unusual layout goes back to `xcrun`.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const XCRUN: &str = "/usr/bin/xcrun";
const XCODE_SELECT: &str = "/usr/bin/xcode-select";
const SELECTION: &str = "/var/db/xcode_select_link";
const SHARED_SELECTION: &str = "/var/select/developer_dir";
const RESET: &str = "/var/db/xcode_select_link_reset";
const TOOLS: &str = "/Library/Developer/CommandLineTools";

type Digest = [u8; blake3::OUT_LEN];

/// The last selection that `xcrun` confirmed to this process.
static LAST: Mutex<Option<Digest>> = Mutex::new(None);

pub(super) fn clear() {
    crate::session::reset(&LAST);
}

/// The SDK that `xcrun` reports. `record` keeps a confirmed selection for
/// other processes.
pub(super) fn discover(record: Option<&Path>) -> Option<PathBuf> {
    let last = || LAST.lock().expect("SDK selection cache poisoned");
    if !system_discovery() {
        return super::discover_sdk();
    }
    let selection = Selection::system();
    if let Some(selection) = &selection {
        let confirmed = *last() == Some(selection.digest)
            || record.is_some_and(|record| {
                fs::read(record).is_ok_and(|digest| digest == selection.digest)
            });
        if confirmed {
            *last() = Some(selection.digest);
            return Some(selection.sdk.clone());
        }
    }
    let sdk = super::discover_sdk();
    if let Some(selection) = selection
        && sdk.as_ref() == Some(&selection.sdk)
        && selects_command_line_tools()
        && system_discovery()
        && Selection::system().is_some_and(|current| current.digest == selection.digest)
    {
        *last() = Some(selection.digest);
        if let Some(record) = record {
            // Without a record the next process asks `xcrun` again.
            let _ = record.parent().map(fs::create_dir_all);
            let _ = crate::flib::write_cache(record, &selection.digest);
        }
    }
    sdk
}

fn selects_command_line_tools() -> bool {
    std::process::Command::new(XCODE_SELECT)
        .arg("--print-path")
        .output()
        .is_ok_and(|output| {
            output.status.success() && output.stdout.trim_ascii_end() == TOOLS.as_bytes()
        })
}

fn system_discovery() -> bool {
    const OVERRIDES: &[&str] = &[
        "SDKROOT",
        "DEVELOPER_DIR",
        "TOOLCHAINS",
        "xcrun_nocache",
        "xcrun_log",
        "xcrun_verbose",
        "DYLD_INSERT_LIBRARIES",
        "DYLD_LIBRARY_PATH",
        "DYLD_FRAMEWORK_PATH",
    ];
    if OVERRIDES
        .iter()
        .any(|name| std::env::var_os(name).is_some())
    {
        return false;
    }
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).find_map(|directory| {
            let binary = directory.join("xcrun");
            match fs::symlink_metadata(&binary) {
                Ok(_) => Some(binary == Path::new(XCRUN)),
                Err(error) if error.kind() == ErrorKind::NotFound => None,
                Err(_) => Some(false),
            }
        }) == Some(true)
    })
}

/// What `xcrun` derives its answer from, and the answer for this layout.
struct Selection {
    sdk: PathBuf,
    digest: Digest,
}

impl Selection {
    fn system() -> Option<Self> {
        if !matches!(fs::symlink_metadata(RESET), Err(error) if error.kind() == ErrorKind::NotFound)
        {
            return None;
        }
        Self::read(
            Path::new(SELECTION),
            Path::new(TOOLS),
            &[XCRUN, XCODE_SELECT, SHARED_SELECTION].map(Path::new),
        )
    }

    /// Reads the selection of `developer` by `selector`. `tools` are other
    /// files or links behind the answer, which may be missing.
    fn read(selector: &Path, developer: &Path, tools: &[&Path]) -> Option<Self> {
        let directory = developer.join("SDKs");
        let sdk = directory.join("MacOSX.sdk");
        if fs::read_link(selector).ok()? != developer
            || !fs::symlink_metadata(&sdk).ok()?.is_symlink()
        {
            return None;
        }
        let mut paths = vec![selector.to_owned()];
        paths.extend(tools.iter().map(|&path| path.to_owned()));
        // The catalog aliases and the settings of every real SDK take part,
        // so a changed alias or an updated SDK asks `xcrun` again.
        let root = directory.canonicalize().ok()?;
        let mut entries = fs::read_dir(&directory)
            .ok()?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        entries.sort_unstable();
        for path in entries {
            if path.extension().is_none_or(|extension| extension != "sdk") {
                continue;
            }
            let target = path.canonicalize().ok()?;
            if target.parent() != Some(root.as_path()) || !target.is_dir() {
                return None;
            }
            if target.file_name() == path.file_name() {
                let settings = ["SDKSettings.json", "SDKSettings.plist"];
                paths.extend(settings.map(|name| path.join(name)));
            }
            paths.push(path);
        }
        let mut hash = blake3::Hasher::new();
        for path in paths {
            hash_path(&mut hash, &path)?;
        }
        Some(Self {
            sdk,
            digest: hash.finalize().into(),
        })
    }
}

/// Adds the path and what it is: missing, a link and its target, a
/// directory, or a file and its contents.
fn hash_path(hash: &mut blake3::Hasher, path: &Path) -> Option<()> {
    let mut field = |tag: u8, bytes: &[u8]| {
        hash.update(&[tag]);
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    field(0, path.as_os_str().as_encoded_bytes());
    match fs::symlink_metadata(path) {
        Ok(entry) if entry.is_symlink() => {
            let target = fs::read_link(path).ok()?;
            field(1, target.as_os_str().as_encoded_bytes());
        }
        Ok(entry) if entry.is_dir() => field(2, &[]),
        Ok(_) => field(3, &fs::read(path).ok()?),
        Err(error) if error.kind() == ErrorKind::NotFound => field(4, &[]),
        Err(_) => return None,
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn a_selection_covers_settings_aliases_tools_and_the_active_developer() {
        let scratch = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-sdk-selection"));
        let selector = scratch.path().join("selected");
        let developer = scratch.path().join("developer");
        let tool = scratch.path().join("xcrun");
        let catalog = developer.join("SDKs");
        for version in ["MacOSX26.sdk", "MacOSX27.sdk"] {
            fs::create_dir_all(catalog.join(version)).unwrap();
            fs::write(catalog.join(version).join("SDKSettings.json"), version).unwrap();
        }
        let alias = catalog.join("MacOSX.sdk");
        let select = |target: &str| {
            let _ = fs::remove_file(&alias);
            symlink(target, &alias).unwrap();
        };
        select("MacOSX27.sdk");
        symlink(&developer, &selector).unwrap();
        fs::write(&tool, "first").unwrap();

        let read = || Selection::read(&selector, &developer, &[&tool]).map(|s| s.digest);
        let original = read().unwrap();
        assert_eq!(read(), Some(original));

        let settings = catalog.join("MacOSX27.sdk/SDKSettings.json");
        fs::write(&settings, "modified").unwrap();
        assert_ne!(read(), Some(original));
        fs::write(&settings, "MacOSX27.sdk").unwrap();
        // Equal contents confirm the selection whatever the time of the write.
        assert_eq!(read(), Some(original));

        fs::write(&tool, "second").unwrap();
        assert_ne!(read(), Some(original));
        fs::remove_file(&tool).unwrap();
        assert_ne!(read(), Some(original));
        fs::write(&tool, "first").unwrap();

        select("MacOSX26.sdk");
        assert_ne!(read(), Some(original));
        select("MacOSX27.sdk");
        fs::create_dir(catalog.join("MacOSX28.sdk")).unwrap();
        assert_ne!(read(), Some(original));
        fs::remove_dir(catalog.join("MacOSX28.sdk")).unwrap();
        assert_eq!(read(), Some(original));

        // A different selection can still leave all the old SDK files intact.
        let other = scratch.path().join("other");
        fs::create_dir(&other).unwrap();
        let replacement = scratch.path().join("replacement");
        symlink(&other, &replacement).unwrap();
        fs::rename(&replacement, &selector).unwrap();
        assert_eq!(read(), None);
    }
}
