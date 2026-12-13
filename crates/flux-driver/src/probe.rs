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
    if let [flag] = args.as_slice() {
        if flag == "-vV" || flag == "-Vv" {
            return finish(print_version(true));
        }
        if flag == "--version" || flag == "-V" {
            return finish(print_version(false));
        }
    }
    if args.len() == 2 && args[0] == "--print" && args[1] == "cfg" {
        return finish(flux_metadata::target::cfg(true).map(|cfg| {
            for line in cfg {
                println!("{line}");
            }
        }));
    }
    finish(compile(Probe::parse()))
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
    if !probe.emit.split(',').any(|kind| kind == "metadata")
        || probe.crate_type != "lib"
        || probe
            .emit
            .split(',')
            .any(|kind| !matches!(kind, "metadata" | "dep-info"))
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
        jit: false,
    };
    let name = probe
        .crate_name
        .unwrap_or_else(|| crate::build::crate_name(&probe.source));
    let source = crate::build::SourceInput {
        edition: flux_metadata::target::parse_edition(&probe.edition)?,
        cfg: flux_metadata::target::parse_cfg(&probe.cfgs, &[])?,
        ..crate::build::SourceInput::standalone(&probe.source, &name)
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
