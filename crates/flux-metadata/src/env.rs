//! Process and request environment inheritance for package compilation.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

#[derive(Clone)]
struct RequestEnvironment {
    raw: Arc<BTreeMap<OsString, OsString>>,
    inherited: Arc<BTreeMap<String, String>>,
}

static OVERRIDE: RwLock<Option<RequestEnvironment>> = RwLock::new(None);
static DAEMON_SERVING: AtomicBool = AtomicBool::new(false);

/// Whether the current process is serving builds as a daemon.
pub fn daemon_serving() -> bool {
    DAEMON_SERVING.load(Ordering::Relaxed)
}

/// Sets daemon-serving mode and returns the previous value.
pub fn set_daemon_serving(serving: bool) -> bool {
    DAEMON_SERVING.swap(serving, Ordering::Relaxed)
}

/// Whether Cargo sets `name` itself for a package's compilation or build script.
pub fn sets_variable(name: &str) -> bool {
    ["CARGO_PKG_", "CARGO_FEATURE_", "CARGO_CFG_", "DEP_"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || matches!(
            name,
            "OUT_DIR"
                | "CARGO_CRATE_NAME"
                | "CARGO_BIN_NAME"
                | "CARGO_MANIFEST_DIR"
                | "CARGO_MANIFEST_PATH"
                | "CARGO_MANIFEST_LINKS"
                | "HOST"
                | "TARGET"
                | "PROFILE"
                | "OPT_LEVEL"
                | "DEBUG"
                | "NUM_JOBS"
        )
}

fn build_inherited(
    variables: impl IntoIterator<Item = (OsString, OsString)>,
) -> Arc<BTreeMap<String, String>> {
    let mut environment: BTreeMap<String, String> = variables
        .into_iter()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, _)| !sets_variable(name))
        .collect();
    if let Ok(driver) = std::env::current_exe() {
        let driver = driver.with_file_name(format!("flux{}", std::env::consts::EXE_SUFFIX));
        environment.insert("CARGO".into(), driver.to_string_lossy().into_owned());
    }
    Arc::new(environment)
}

/// The caller's variables, which package sources can read with `env!`. `CARGO`
/// is the `flux` installed beside the `fluxc` that runs this driver.
///
/// When a daemon request override is active, returns that request's filtered
/// environment. Otherwise reads the current process environment freshly so
/// changes are never hidden behind a stale cache.
pub fn inherited_environment() -> Arc<BTreeMap<String, String>> {
    if let Some(active) = OVERRIDE
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
    {
        return Arc::clone(&active.inherited);
    }
    build_inherited(std::env::vars_os())
}

/// Reads a single environment variable from the active request override if one
/// is installed, or from the current process environment otherwise.
pub fn read_variable(key: &str) -> Result<Option<String>, String> {
    if let Some(active) = OVERRIDE
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
    {
        let os_key = OsString::from(key);
        return match active.raw.get(&os_key) {
            Some(value) => value
                .to_str()
                .map(|s| Some(s.to_owned()))
                .ok_or_else(|| format!("environment variable `{key}` is not utf-8")),
            None => Ok(None),
        };
    }
    match std::env::var(key) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err(format!("environment variable `{key}` is not utf-8"))
        }
    }
}

/// Restores the previous environment override on drop.
pub struct OverrideGuard {
    previous: Option<RequestEnvironment>,
}

impl OverrideGuard {
    /// Installs `variables` as the active request environment until dropped.
    pub fn install(variables: impl IntoIterator<Item = (OsString, OsString)>) -> Self {
        let raw: BTreeMap<OsString, OsString> = variables.into_iter().collect();
        let inherited = build_inherited(raw.iter().map(|(k, v)| (k.clone(), v.clone())));
        let next = RequestEnvironment {
            raw: Arc::new(raw),
            inherited,
        };
        let previous = OVERRIDE
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(next);
        Self { previous }
    }
}

impl Drop for OverrideGuard {
    fn drop(&mut self) {
        *OVERRIDE.write().unwrap_or_else(PoisonError::into_inner) = self.previous.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_variable_filters_cargo_managed_names() {
        assert!(sets_variable("CARGO_PKG_NAME"));
        assert!(sets_variable("CARGO_FEATURE_STD"));
        assert!(sets_variable("CARGO_CFG_UNIX"));
        assert!(sets_variable("DEP_FOO_ROOT"));
        assert!(sets_variable("OUT_DIR"));
        assert!(sets_variable("CARGO_MANIFEST_DIR"));
        assert!(!sets_variable("PATH"));
        assert!(!sets_variable("MY_CUSTOM_FLAG"));
    }

    #[test]
    fn override_guard_scopes_request_environment_and_restores_previous() {
        let base_flag = read_variable("FLUX_TEST_OVERRIDE_ONLY").unwrap();
        assert_eq!(base_flag, None);

        {
            let _guard = OverrideGuard::install([
                (
                    OsString::from("FLUX_TEST_OVERRIDE_ONLY"),
                    OsString::from("one"),
                ),
                (OsString::from("OUT_DIR"), OsString::from("/filtered/out")),
            ]);
            let inherited = inherited_environment();
            assert_eq!(
                inherited.get("FLUX_TEST_OVERRIDE_ONLY").map(String::as_str),
                Some("one")
            );
            assert!(!inherited.contains_key("OUT_DIR"));
            assert!(inherited.contains_key("CARGO"));
            assert_eq!(
                read_variable("FLUX_TEST_OVERRIDE_ONLY").unwrap().as_deref(),
                Some("one")
            );
            assert_eq!(
                read_variable("OUT_DIR").unwrap().as_deref(),
                Some("/filtered/out")
            );

            {
                let _nested = OverrideGuard::install([(
                    OsString::from("FLUX_TEST_OVERRIDE_ONLY"),
                    OsString::from("two"),
                )]);
                assert_eq!(
                    inherited_environment()
                        .get("FLUX_TEST_OVERRIDE_ONLY")
                        .map(String::as_str),
                    Some("two")
                );
            }

            assert_eq!(
                inherited_environment()
                    .get("FLUX_TEST_OVERRIDE_ONLY")
                    .map(String::as_str),
                Some("one")
            );
        }

        assert_eq!(read_variable("FLUX_TEST_OVERRIDE_ONLY").unwrap(), None);
    }
}
