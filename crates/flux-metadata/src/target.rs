//! Configuration of the native targets admitted by Flux.

use std::collections::BTreeSet;

pub fn host() -> Result<&'static str, String> {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("aarch64", "macos") => Ok("aarch64-apple-darwin"),
        ("x86_64", "linux") => Ok("x86_64-unknown-linux-gnu"),
        _ => Err("unsupported native target".into()),
    }
}

/// The target's cfg names and values, as `rustc --print cfg` prints them.
pub fn cfg(debug_assertions: bool) -> Result<BTreeSet<String>, String> {
    cfg_with_panic(debug_assertions, flux_syntax::PanicStrategy::Abort)
}

pub fn cfg_with_panic(
    debug_assertions: bool,
    strategy: flux_syntax::PanicStrategy,
) -> Result<BTreeSet<String>, String> {
    host()?;
    let macos = std::env::consts::OS == "macos";
    let mut result = BTreeSet::from(["unix".into()]);
    if debug_assertions {
        result.insert("debug_assertions".into());
    }
    for (name, value) in [
        ("target_os", std::env::consts::OS),
        ("target_arch", std::env::consts::ARCH),
        ("target_family", "unix"),
        ("target_vendor", if macos { "apple" } else { "unknown" }),
        ("target_env", if macos { "" } else { "gnu" }),
        ("target_abi", ""),
        ("target_endian", "little"),
        ("target_pointer_width", "64"),
        ("panic", strategy.as_str()),
    ] {
        result.insert(format!("{name}={value:?}"));
    }
    for width in ["8", "16", "32", "64", "ptr"] {
        result.insert(format!("target_has_atomic={width:?}"));
    }
    for feature in flux_hir::native_target_features() {
        result.insert(format!("target_feature={feature:?}"));
    }
    Ok(result)
}

pub fn parse_edition(value: &str) -> Result<flux_syntax::Edition, String> {
    match value {
        "2015" => Ok(flux_syntax::Edition::E2015),
        "2018" => Ok(flux_syntax::Edition::E2018),
        "2021" => Ok(flux_syntax::Edition::E2021),
        "2024" => Ok(flux_syntax::Edition::E2024),
        _ => Err(format!("unsupported edition {value}")),
    }
}

pub fn parse_cfg(cfgs: &[String], features: &[String]) -> Result<flux_hir::CrateCfg, String> {
    use flux_intern::Symbol;
    let mut cfg = flux_hir::CrateCfg::default();
    cfg.values.extend(
        features
            .iter()
            .map(|f| (Symbol::intern("feature"), Symbol::intern(f))),
    );
    for text in cfgs {
        if let Some((key, value)) = text.split_once('=') {
            let value: String = serde_json::from_str(value)
                .map_err(|e| format!("invalid build cfg {text}: {e}"))?;
            cfg.values
                .push((Symbol::intern(key), Symbol::intern(&value)));
        } else {
            cfg.names.push(Symbol::intern(text));
        }
    }
    Ok(cfg)
}
