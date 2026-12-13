//! Revalidates a confirmed system SDK selection for daemon requests.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::flib::executable::Stamp;

const XCRUN: &str = "/usr/bin/xcrun";
const XCODE_SELECT: &str = "/usr/bin/xcode-select";
const SELECTION: &str = "/var/db/xcode_select_link";
const RESET: &str = "/var/db/xcode_select_link_reset";
const TOOLS: &str = "/Library/Developer/CommandLineTools";

static LAST: Mutex<Option<Selection>> = Mutex::new(None);

pub(super) fn clear() {
    crate::session::reset(&LAST);
}

pub(super) fn discover() -> Option<PathBuf> {
    if !system_discovery() {
        return super::discover_sdk();
    }
    if let Some(previous) = LAST
        .lock()
        .expect("SDK selection cache poisoned")
        .as_ref()
        .filter(|previous| previous.is_current())
    {
        return Some(previous.sdk.clone());
    }
    let selection =
        Selection::read(Path::new(SELECTION), Path::new(TOOLS)).and_then(|mut found| {
            if PathState::read(Path::new(RESET))? != PathState::Missing {
                return None;
            }
            for path in [XCRUN, XCODE_SELECT, RESET] {
                found.observe(Path::new(path))?;
            }
            Some(found)
        });
    let sdk = super::discover_sdk();
    if let Some(selection) = selection
        && sdk.as_ref() == Some(&selection.sdk)
        && selects_command_line_tools()
        && system_discovery()
        && selection.is_current()
    {
        *LAST.lock().expect("SDK selection cache poisoned") = Some(selection);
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

struct Selection {
    sdk: PathBuf,
    paths: Vec<(PathBuf, PathState)>,
}

impl Selection {
    fn read(selector: &Path, developer: &Path) -> Option<Self> {
        let directory = developer.join("SDKs");
        let mut selection = Self {
            sdk: directory.join("MacOSX.sdk"),
            paths: Vec::new(),
        };
        for path in [selector, developer, &directory] {
            selection.observe(path)?;
        }
        if fs::read_link(selector).ok()? != developer
            || !fs::symlink_metadata(&selection.sdk).ok()?.is_symlink()
        {
            return None;
        }
        // The explicit selection and a standard SDK catalog must both match
        // what xcrun reported. Keep the real SDKs and the catalog aliases
        // among the observations so changing either refreshes the query.
        let root = directory.canonicalize().ok()?;
        let mut targets = BTreeSet::new();
        for entry in fs::read_dir(&directory).ok()? {
            let path = entry.ok()?.path();
            if path.extension().is_none_or(|extension| extension != "sdk") {
                continue;
            }
            let target = path.canonicalize().ok()?;
            if target.parent() != Some(root.as_path()) || !target.is_dir() {
                return None;
            }
            selection.observe(&path)?;
            targets.insert(target);
        }
        for target in targets {
            for settings in ["SDKSettings.json", "SDKSettings.plist"] {
                selection.observe(&target.join(settings))?;
            }
        }
        Some(selection)
    }

    fn observe(&mut self, path: &Path) -> Option<()> {
        self.paths.push((path.to_owned(), PathState::read(path)?));
        Some(())
    }

    fn is_current(&self) -> bool {
        self.paths
            .iter()
            .all(|(path, old)| PathState::read(path).as_ref() == Some(old))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn selection_proof_covers_settings_and_the_active_developer() {
        let scratch = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-sdk-selection"));
        let selector = scratch.path().join("selected");
        let developer = scratch.path().join("developer");
        let catalog = developer.join("SDKs");
        let sdk = catalog.join("MacOSX27.sdk");
        fs::create_dir_all(&sdk).unwrap();
        let settings = sdk.join("SDKSettings.json");
        fs::write(&settings, b"original").unwrap();
        symlink("MacOSX27.sdk", catalog.join("MacOSX.sdk")).unwrap();
        symlink(&developer, &selector).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));

        let proof = Selection::read(&selector, &developer).unwrap();
        assert!(proof.is_current());
        fs::write(&settings, b"modified").unwrap();
        assert!(!proof.is_current());

        // A different selection can still leave all the old SDK files intact.
        let other = scratch.path().join("other");
        fs::create_dir(&other).unwrap();
        let replacement = scratch.path().join("replacement");
        symlink(&other, &replacement).unwrap();
        fs::rename(&replacement, &selector).unwrap();
        assert!(Selection::read(&selector, &developer).is_none());
    }
}

#[derive(PartialEq, Eq)]
enum PathState {
    Missing,
    Present(Stamp, Option<Stamp>),
}

impl PathState {
    fn read(path: &Path) -> Option<Self> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Some(Self::Missing),
            Err(_) => return None,
        };
        let stamp = Stamp::of(&metadata);
        let target = if metadata.is_symlink() {
            let target = Stamp::of(&fs::metadata(path).ok()?);
            if !target.settled() {
                return None;
            }
            Some(target)
        } else {
            None
        };
        stamp.settled().then_some(Self::Present(stamp, target))
    }
}
