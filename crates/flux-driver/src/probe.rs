//! Bounded compiler queries and compile probes for native build scripts.
use clap::Parser;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "fluxc compiler probe")]
struct Probe {
    source: PathBuf,
    #[arg(long, default_value = "2024")]
    edition: String,
    #[arg(long)]
    crate_name: Option<String>,
    #[arg(long, default_value = "lib")]
    crate_type: String,
    #[arg(long, default_value = "metadata")]
    emit: String,
    #[arg(long)]
    out_dir: PathBuf,
    #[arg(long)]
    target: Option<String>,
    #[arg(long = "cfg")]
    cfgs: Vec<String>,
    #[arg(long)]
    cap_lints: Option<String>,
}

pub fn run() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    // rustc accepts the version and verbose flags in any order and spelling:
    // Cargo passes `-vV`, autocfg `--version --verbose`.
    let version = |flag: &std::ffi::OsString| flag == "--version" || flag == "-V";
    let verbose = |flag: &std::ffi::OsString| flag == "--verbose" || flag == "-v";
    let both = |flag: &std::ffi::OsString| flag == "-vV" || flag == "-Vv";
    if !args.is_empty()
        && args
            .iter()
            .all(|flag| version(flag) || verbose(flag) || both(flag))
        && args.iter().any(|flag| version(flag) || both(flag))
    {
        return finish(print_version(
            args.iter().any(|flag| verbose(flag) || both(flag)),
        ));
    }
    if args.len() == 2 && args[0] == "--print" && args[1] == "cfg" {
        return finish(flux_metadata::target::cfg(true).map(|cfg| {
            for line in cfg {
                println!("{line}");
            }
        }));
    }
    if let Some((print, rest)) = args.split_first()
        && print == "--print"
        && let Some((kind, rest)) = rest.split_first()
        && kind == "target-features"
    {
        return finish(print_target_features(rest));
    }
    finish(compile(Probe::parse()))
}

/// Lists the features `target_feature` accepts. Like rustc, any target may be
/// named: build scripts ask about one whose standard library is not there.
fn print_target_features(args: &[std::ffi::OsString]) -> Result<(), String> {
    let host = flux_metadata::target::host()?;
    let target = match args {
        [] => host,
        [flag, target] if flag == "--target" => target.to_str().ok_or("invalid target")?,
        _ => return Err("expected `--target` and a target".into()),
    };
    let arch = target.split('-').next().unwrap_or_default();
    let mut names: Vec<_> = flux_hir::target_feature_names(arch).collect();
    names.sort_unstable();
    println!("Features supported by fluxc for this target:");
    for name in names {
        println!("    {name}");
    }
    println!();
    Ok(())
}

fn print_version(verbose: bool) -> Result<(), String> {
    // Build scripts use the edition-2024 baseline to select stable APIs.
    const BASELINE: &str = "1.85.0";
    println!("rustc {BASELINE} (fluxc {})", env!("CARGO_PKG_VERSION"));
    if verbose {
        let host = flux_metadata::target::host()?;
        println!("commit-hash: unknown\ncommit-date: unknown\nhost: {host}\nrelease: {BASELINE}");
    }
    Ok(())
}

fn finish(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::from(2)
        }
    }
}

fn compile(probe: Probe) -> Result<(), String> {
    // autocfg asks for LLVM IR to avoid a link and reads only the exit
    // status. Such a probe is checked like a metadata probe and writes no IR.
    if !probe
        .emit
        .split(',')
        .any(|kind| matches!(kind, "metadata" | "llvm-ir"))
        || probe.crate_type != "lib"
        || probe
            .emit
            .split(',')
            .any(|kind| !matches!(kind, "metadata" | "dep-info" | "llvm-ir"))
    {
        return Err("only library metadata compiler probes are supported".into());
    }
    if probe
        .target
        .as_deref()
        .is_some_and(|target| flux_metadata::target::host() != Ok(target))
    {
        return Err("cross-target compiler probes are not supported".into());
    }
    if probe
        .cap_lints
        .as_deref()
        .is_some_and(|level| !matches!(level, "allow" | "warn"))
    {
        return Err("only allow/warn cap-lints are supported for compiler probes".into());
    }
    flux_metadata::builtins::initialize()?;
    std::fs::create_dir_all(&probe.out_dir).map_err(|e| e.to_string())?;
    let directory = probe.out_dir.canonicalize().map_err(|e| e.to_string())?;
    let options = crate::BuildOptions {
        panic_strategy: flux_syntax::PanicStrategy::Abort,
        optimize: false,
        fast_build: false,
        optimize_build_script: false,
        timings: false,
        debug_assertions: None,
        codegen_units: None,
        lto: false,
        strip: None,
        jit: false,
    };
    // Like rustc, `-` reads the crate from standard input.
    let stdin = probe.source.as_os_str() == "-";
    let name = probe.crate_name.unwrap_or_else(|| {
        if stdin {
            "rust_out".into()
        } else {
            crate::build::crate_name(&probe.source)
        }
    });
    let file = if stdin {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
            .map_err(|e| format!("cannot read the probe source: {e}"))?;
        let file = directory.join(format!("{name}.probe.rs"));
        std::fs::write(&file, text).map_err(|e| e.to_string())?;
        file
    } else {
        probe.source
    };
    let source = crate::build::SourceInput {
        edition: flux_metadata::target::parse_edition(&probe.edition)?,
        cfg: flux_metadata::target::parse_cfg(&probe.cfgs, &[])?,
        ..crate::build::SourceInput::standalone(&file, &name)
    };
    if !crate::flib_build::compile(
        &source,
        &directory.join("probe.flib"),
        options,
        crate::CrateType::Lib,
        true,
        &[],
    )? {
        return Err("compiler probe failed".into());
    }
    Ok(())
}
