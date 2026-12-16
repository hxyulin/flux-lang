//! Cargo configuration and environment settings that change the compiled program.
use super::{Result, boolean, condition_matches, configuration_paths, read_table};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Clone, Default, Deserialize, Serialize)]
pub(super) struct Configuration {
    /// The `[env]` variables, for compilation, build scripts and tests.
    pub(super) environment: BTreeMap<String, String>,
    pub(super) rustflags: Vec<String>,
    /// The `--cfg` settings in `rustflags`.
    pub(super) cfgs: Vec<String>,
}

impl Configuration {
    pub(super) fn load(root: &Path, host: &str, cfg: &BTreeSet<String>) -> Result<Self> {
        let mut configuration = Self::default();
        let mut target_flags = Vec::new();
        let mut build_flags = Vec::new();
        // Nearer files come first and take precedence.
        for path in configuration_paths(root) {
            if !super::plan_inputs::is_file(&path) {
                continue;
            }
            let table = read_table(&path)?;
            let invalid = |error| format!("{error} in {}", path.display());
            if let Some(variables) = table.get("env").and_then(toml::Value::as_table) {
                let directory = path.parent().and_then(Path::parent).unwrap_or(root);
                for (name, value) in variables {
                    let value = variable(name, value, directory).map_err(invalid)?;
                    if let Some(value) = value {
                        configuration
                            .environment
                            .entry(name.clone())
                            .or_insert(value);
                    }
                }
            }
            if let Some(targets) = table.get("target").and_then(toml::Value::as_table) {
                for (condition, settings) in targets {
                    if let Some(flags) = settings.get("rustflags")
                        && condition_matches(condition, host, cfg)?
                    {
                        target_flags.extend(flag_list(flags).map_err(invalid)?);
                    }
                }
            }
            if let Some(flags) = table.get("build").and_then(|build| build.get("rustflags")) {
                build_flags.extend(flag_list(flags).map_err(invalid)?);
            }
        }
        let inherited = |name: &str| std::env::var(name).ok();
        let words = |text: String| text.split_whitespace().map(str::to_owned).collect();
        let host = host.replace('-', "_").to_ascii_uppercase();
        target_flags.extend(
            inherited(&format!("CARGO_TARGET_{host}_RUSTFLAGS")).map_or_else(Vec::new, words),
        );
        build_flags.extend(inherited("CARGO_BUILD_RUSTFLAGS").map_or_else(Vec::new, words));
        // Cargo uses only the first of these sources that is present.
        configuration.rustflags = if let Some(flags) = inherited("CARGO_ENCODED_RUSTFLAGS") {
            let flags = flags.split('\x1f').filter(|flag| !flag.is_empty());
            flags.map(str::to_owned).collect()
        } else if let Some(flags) = inherited("RUSTFLAGS") {
            words(flags)
        } else if !target_flags.is_empty() {
            target_flags
        } else {
            build_flags
        };
        configuration.cfgs = cfgs(&configuration.rustflags)?;
        Ok(configuration)
    }
}

/// The value an `[env]` entry sets, or `None` if the caller's variable wins.
fn variable(name: &str, value: &toml::Value, directory: &Path) -> Result<Option<String>> {
    let invalid = || format!("expected a string for environment variable `{name}`");
    let (value, force, relative) = match value {
        toml::Value::Table(table) => (
            table.get("value").ok_or_else(invalid)?,
            boolean(table, "force", false)?,
            boolean(table, "relative", false)?,
        ),
        value => (value, false, false),
    };
    let value = value.as_str().ok_or_else(invalid)?;
    if !force && std::env::var_os(name).is_some() {
        return Ok(None);
    }
    Ok(Some(if relative {
        directory.join(value).to_string_lossy().into_owned()
    } else {
        value.to_owned()
    }))
}

fn flag_list(value: &toml::Value) -> Result<Vec<String>> {
    match value {
        toml::Value::String(flags) => Ok(flags.split_whitespace().map(str::to_owned).collect()),
        value => super::strings(Some(value)),
    }
}

/// Reads the `--cfg` settings from rustc flags. Flags for lints, linking,
/// debug information and optimization effort do not change what a program
/// means, so Flux ignores them. Any other flag is an error.
fn cfgs(flags: &[String]) -> Result<Vec<String>> {
    let mut cfgs = Vec::new();
    let mut flags = flags.iter().map(String::as_str);
    while let Some(flag) = flags.next() {
        let unsupported = || format!("rustc flag `{flag}` is not supported yet");
        let (name, attached) = match flag.split_once('=') {
            Some((name, value)) if flag.starts_with("--") => (name, Some(value)),
            _ if flag.starts_with('-') && !flag.starts_with("--") && flag.len() > 2 => {
                // Arguments are ASCII up to their value.
                (
                    flag.get(..2).ok_or_else(unsupported)?,
                    flag.get(2..).map(|value| value.trim_start_matches('=')),
                )
            }
            _ => (flag, None),
        };
        if matches!(name, "-g" | "-v" | "--verbose") && attached.is_none() {
            continue;
        }
        let value = match attached {
            Some(value) => value,
            None => flags.next().ok_or_else(unsupported)?,
        };
        match name {
            "--cfg" => cfgs.push(match value.split_once('=') {
                Some((key, value)) => format!("{}={}", key.trim(), value.trim()),
                None => value.trim().to_owned(),
            }),
            "--check-cfg" | "--cap-lints" | "-A" | "-W" | "-D" | "-F" | "--allow" | "--warn"
            | "--deny" | "--forbid" | "--force-warn" => {}
            "-C" | "--codegen"
                if matches!(
                    value.split('=').next(),
                    Some(
                        "target-cpu"
                            | "codegen-units"
                            | "incremental"
                            | "debuginfo"
                            | "split-debuginfo"
                            | "strip"
                            | "lto"
                            | "embed-bitcode"
                            | "force-frame-pointers"
                            | "linker"
                            | "linker-flavor"
                            | "link-arg"
                            | "link-args"
                    )
                ) => {}
            "-C" | "--codegen" => {
                return Err(format!("rustc flag `-C {value}` is not supported yet"));
            }
            _ => return Err(unsupported()),
        }
    }
    Ok(cfgs)
}

#[cfg(test)]
mod tests {
    #[test]
    fn rustflags_supply_cfgs_and_reject_flags_that_change_code() {
        let cfgs = |text: &str| {
            let flags: Vec<_> = text.split_whitespace().map(str::to_owned).collect();
            super::cfgs(&flags)
        };
        assert_eq!(
            cfgs("--cfg a --cfg=b=\"c\" -Dwarnings -D unused -C target-cpu=native -Clinker=cc -g"),
            Ok(vec!["a".into(), "b=\"c\"".into()])
        );
        for flags in ["-C target-feature=+avx2", "-Cpanic=abort", "-O", "--cfg"] {
            assert!(cfgs(flags).is_err(), "{flags}");
        }
    }
}
