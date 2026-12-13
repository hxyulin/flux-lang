use std::path::PathBuf;
use std::process::ExitCode;

use crate::{build, cargo, flib_build};

use clap::{Parser, Subcommand};
use flux_hir::{Diagnostic, Hir, SourceDb};
use flux_syntax::{LexedStr, PanicStrategy, TextRange};

#[derive(Parser)]
#[command(name = "fluxc", version, about = "The flux compiler")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(hide = true)]
    BuildUnit { request: PathBuf },
    #[command(hide = true)]
    PackageDriver {
        #[arg(long, hide = true)]
        no_daemon: bool,
        #[command(subcommand)]
        command: cargo::Command,
    },
    /// Compile and run a native test harness.
    Test {
        file: PathBuf,
        #[arg(long)]
        no_run: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[command(flatten)]
        options: BuildArgs,
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Print native compiler configuration.
    Print {
        #[arg(value_enum)]
        kind: PrintKind,
        #[command(flatten)]
        codegen: CodegenArgs,
    },
    /// Stage checked built-in types and MIR beside the compiler executable.
    BuildBuiltins {
        /// Include every non-generic built-in definition in one native object.
        #[arg(long)]
        native_object: bool,
        #[arg(short = 'O')]
        optimize: bool,
        #[command(flatten)]
        codegen: CodegenArgs,
    },
    /// Print the tokens of a file, trivia included.
    Lex { file: PathBuf },
    /// Print the syntax tree of a file.
    Parse { file: PathBuf },
    /// Print the HIR of a file: its items and lowered function bodies.
    Hir { file: PathBuf },
    /// Type-check a file and print the MIR of its functions.
    Mir { file: PathBuf },
    /// Interpret the program's MIR and check its memory accesses.
    Miri {
        file: PathBuf,
        #[arg(last = true)]
        args: Vec<std::ffi::OsString>,
    },
    /// Report syntax errors in files.
    Check {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Compile a program or a Flux library.
    Build {
        file: PathBuf,
        /// Compile an executable or a private Fluxlib library.
        #[arg(long, value_enum)]
        crate_type: Option<CrateType>,
        /// Explicit crate identity name.
        #[arg(long)]
        crate_name: Option<String>,
        /// Write metadata without native code (libraries only).
        #[arg(long)]
        metadata_only: bool,
        /// Load an external Flux library as alias=path.
        #[arg(long = "extern", value_parser = parse_extern)]
        externs: Vec<(String, PathBuf)>,
        /// Where to write the executable; the file's name without `.rs` by
        /// default.
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[command(flatten)]
        options: BuildArgs,
        /// Write the executable as a JIT image, which runs under keel's JIT,
        /// instead of linking it (arm64 macOS).
        #[arg(long)]
        jit: bool,
    },
    /// Compile a program and run it, exiting with its exit code.
    Run {
        file: PathBuf,
        #[command(flatten)]
        options: BuildArgs,
        /// Run the program in this process under keel's JIT instead of
        /// linking an executable (arm64 macOS).
        #[arg(long)]
        jit: bool,
        /// Write the compiler's diagnostics to this file instead of
        /// stderr, which the program keeps.
        #[arg(long, value_name = "FILE")]
        compiler_output: Option<PathBuf>,
        /// Arguments for the program.
        #[arg(last = true)]
        args: Vec<String>,
    },
}

#[derive(clap::ValueEnum, Clone, Copy)]
enum PrintKind {
    Host,
    Cfg,
}

#[derive(clap::ValueEnum, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CrateType {
    Bin,
    Lib,
}

#[derive(clap::Args, Clone)]
struct CodegenArgs {
    /// Codegen options: debug-assertions[=yes|no] and panic=abort|unwind.
    #[arg(short = 'C', value_name = "OPT[=VALUE]", value_parser = parse_codegen_option)]
    options: Vec<CodegenOption>,
}
#[derive(Clone, Copy)]
enum CodegenOption {
    DebugAssertions(bool),
    Panic(PanicStrategy),
}
impl CodegenArgs {
    fn apply(&self, options: &mut BuildOptions) {
        for &option in &self.options {
            match option {
                CodegenOption::DebugAssertions(value) => options.debug_assertions = Some(value),
                CodegenOption::Panic(strategy) => options.panic_strategy = strategy,
            }
        }
    }
}
#[derive(clap::Args, Clone)]
struct BuildArgs {
    /// Optimize with keel's full pipeline.
    #[arg(short = 'O')]
    optimize: bool,
    /// Use a short optimization pipeline for faster builds.
    #[arg(long, conflicts_with = "optimize")]
    fast_build: bool,
    /// Print scoped compilation timings (excludes execution).
    #[arg(long)]
    timings: bool,
    #[command(flatten)]
    codegen: CodegenArgs,
}
impl BuildArgs {
    fn resolve(&self) -> BuildOptions {
        let mut options = BuildOptions {
            optimize: self.optimize,
            fast_build: self.fast_build,
            optimize_build_script: false,
            timings: self.timings,
            debug_assertions: None,
            panic_strategy: PanicStrategy::Abort,
            codegen_units: None,
            jit: false,
        };
        self.codegen.apply(&mut options);
        options
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct BuildOptions {
    pub(crate) optimize: bool,
    pub(crate) fast_build: bool,
    pub(crate) optimize_build_script: bool,
    pub(crate) timings: bool,
    pub(crate) debug_assertions: Option<bool>,
    pub(crate) panic_strategy: PanicStrategy,
    /// The profile's `codegen-units`, which bounds how many backend units a
    /// crate splits into. `None` keeps flux's default.
    pub(crate) codegen_units: Option<std::num::NonZeroUsize>,
    /// Write executables as JIT images, which fluxc runs under keel's JIT,
    /// instead of linking them.
    pub(crate) jit: bool,
}

impl BuildOptions {
    /// Whether `cfg(debug_assertions)` holds for the compiled crates.
    pub(crate) fn debug_assertions(&self) -> bool {
        self.debug_assertions.unwrap_or(!self.optimized())
    }

    pub(crate) fn optimized(&self) -> bool {
        self.optimize || self.fast_build || self.optimize_build_script
    }

    pub(crate) fn tier(&self) -> flux_codegen::OptimizationTier {
        if self.fast_build {
            flux_codegen::OptimizationTier::Fast
        } else if self.optimize {
            flux_codegen::OptimizationTier::Full
        } else {
            flux_codegen::OptimizationTier::None
        }
    }

    pub(crate) fn compact_debug(&self) -> bool {
        !self.optimized() && std::env::var_os("FLUX_EXPERIMENT_COMPACT_DEBUG").is_some()
    }

    pub(crate) fn object_options(&self) -> flux_codegen::ObjectOptions {
        flux_codegen::ObjectOptions {
            optimization: if self.fast_build {
                flux_codegen::ObjectOptimization::FastBuild
            } else if self.optimize_build_script {
                flux_codegen::ObjectOptimization::BuildScript
            } else if self.compact_debug() {
                flux_codegen::ObjectOptimization::CompactDebug
            } else {
                flux_codegen::ObjectOptimization::Tier(self.tier())
            },
            panic_strategy: self.panic_strategy,
        }
    }
    pub(crate) fn native_link(
        &self,
        native: &flux_codegen::NativeLink,
    ) -> flux_codegen::NativeLink {
        let mut native = native.clone();
        if self.panic_strategy == PanicStrategy::Unwind {
            native.add_library(flux_hir::NativeLibrary {
                name: flux_intern::Symbol::intern("c++"),
                kind: flux_hir::NativeKind::Dylib,
            });
        }
        native
    }
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.panic_strategy == PanicStrategy::Unwind
            && !cfg!(all(target_arch = "aarch64", target_os = "macos"))
        {
            return Err("panic=unwind is supported only for arm64 macOS".into());
        }
        Ok(())
    }

    pub(crate) fn profile_name(&self) -> &'static str {
        if self.fast_build {
            "fast"
        } else if self.optimize {
            "release"
        } else {
            "debug"
        }
    }
}

/// Parses `-C debug-assertions[=VALUE]` with rustc's boolean spellings.
fn parse_codegen_option(text: &str) -> Result<CodegenOption, String> {
    let (name, value) = text.split_once('=').unwrap_or((text, "yes"));
    if name == "panic" {
        return match value {
            "abort" => Ok(CodegenOption::Panic(PanicStrategy::Abort)),
            "unwind" => Ok(CodegenOption::Panic(PanicStrategy::Unwind)),
            _ => Err(format!(
                "expected `abort` or `unwind` for `panic`, found `{value}`"
            )),
        };
    }
    if name != "debug-assertions" {
        return Err(format!("unsupported codegen option `{name}`"));
    }
    match value {
        "y" | "yes" | "on" | "true" => Ok(CodegenOption::DebugAssertions(true)),
        "n" | "no" | "off" | "false" => Ok(CodegenOption::DebugAssertions(false)),
        _ => Err(format!(
            "expected `yes` or `no` for `debug-assertions`, found `{value}`"
        )),
    }
}

/// Run the source compiler CLI.
pub fn compiler_main() -> ExitCode {
    if std::env::var_os("FLUX_COMPILER_PROBE").is_some() {
        return crate::probe::run();
    }
    let cli = Cli::parse();
    if let Command::Print { kind, codegen } = &cli.command {
        let mut options = BuildOptions {
            optimize: false,
            fast_build: false,
            optimize_build_script: false,
            timings: false,
            debug_assertions: None,
            panic_strategy: PanicStrategy::Abort,
            codegen_units: None,
            jit: false,
        };
        codegen.apply(&mut options);
        let result = match kind {
            PrintKind::Host => crate::target::host().map(|host| println!("{host}")),
            PrintKind::Cfg => {
                crate::target::cfg_with_panic(options.debug_assertions(), options.panic_strategy)
                    .map(|cfg| {
                        for line in cfg {
                            println!("{line}");
                        }
                    })
            }
        };
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                eprintln!("error: {message}");
                ExitCode::from(2)
            }
        };
    }
    if let Command::Test {
        file,
        no_run,
        output,
        options,
        args,
    } = &cli.command
    {
        if options
            .codegen
            .options
            .iter()
            .any(|option| matches!(option, CodegenOption::Panic(PanicStrategy::Abort)))
        {
            eprintln!("error: native test harnesses require panic=unwind");
            return ExitCode::from(2);
        }
        let mut options = options.resolve();
        options.panic_strategy = PanicStrategy::Unwind;
        let result = (|| {
            crate::builtins::initialize_for_strategy(options.panic_strategy)?;
            let output = output
                .clone()
                .unwrap_or_else(|| file.with_extension("test"));
            keep_input(file, &output)?;
            let mut source = build::SourceInput::standalone(file, &build::crate_name(file));
            source.cfg.names.extend([
                flux_intern::Symbol::intern("test"),
                flux_intern::Symbol::intern("__flux_test_harness"),
            ]);
            if !build::compile(build::CompileRequest {
                file,
                crate_name: &source.name.clone(),
                output: &output,
                options,
                sources: &[source],
                native: Default::default(),
                jit: None,
            })? {
                return Ok(ExitCode::FAILURE);
            }
            if *no_run {
                return Ok(ExitCode::SUCCESS);
            }
            let output = std::fs::canonicalize(output).map_err(|e| e.to_string())?;
            let status = std::process::Command::new(output)
                .args(args)
                .status()
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(ExitCode::from(build::exit_code(status)))
        })();
        return match result {
            Ok(code) => code,
            Err(message) => {
                eprintln!("error: {message}");
                ExitCode::from(2)
            }
        };
    }
    if let Command::PackageDriver { no_daemon, command } = &cli.command {
        if !no_daemon
            && matches!(
                command,
                cargo::Command::Build { .. }
                    | cargo::Command::Check { .. }
                    | cargo::Command::Run { .. }
                    | cargo::Command::Test { .. }
            )
        {
            let args: Vec<_> = std::env::args_os().skip(2).collect();
            if let Some(crate::daemon::Forwarded::Finished(code)) =
                crate::daemon::forward(&args, None)
            {
                return code;
            }
        }
        return execute_package(command);
    }
    if !matches!(
        cli.command,
        Command::BuildBuiltins { .. }
            | Command::Lex { .. }
            | Command::Parse { .. }
            | Command::Check { .. }
            | Command::BuildUnit { .. }
    ) && let Err(message) = crate::builtins::initialize_for_strategy(match &cli.command {
        Command::Build { options, .. } | Command::Run { options, .. } => {
            options.resolve().panic_strategy
        }
        _ => PanicStrategy::Abort,
    }) {
        eprintln!("error: {message}");
        return ExitCode::from(2);
    }
    if let Command::Run {
        file,
        options,
        jit,
        compiler_output,
        args,
    } = &cli.command
    {
        let run = if *jit { build::run_jit } else { build::run };
        let ran = build::with_compiler_output(compiler_output.as_deref(), || {
            run(file, options.resolve(), args)
        });
        return match ran {
            Ok(code) => code,
            Err(message) => {
                eprintln!("error: {message}");
                ExitCode::from(2)
            }
        };
    }
    if let Command::Miri { file, args } = cli.command {
        return match mir_command(&file, Some(args)) {
            Ok(code) => code,
            Err(message) => {
                eprintln!("error: {message}");
                ExitCode::from(2)
            }
        };
    }
    match run(cli.command) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::from(2)
        }
    }
}

/// Runs a command. `Ok(false)` means the input had errors.
fn run(command: Command) -> Result<bool, String> {
    match command {
        Command::BuildUnit { request } => cargo::native::build::worker(&request),
        Command::BuildBuiltins {
            native_object,
            optimize,
            codegen,
        } => {
            let mut options = BuildOptions {
                optimize,
                fast_build: false,
                optimize_build_script: false,
                timings: false,
                debug_assertions: None,
                panic_strategy: PanicStrategy::Abort,
                codegen_units: None,
                jit: false,
            };
            codegen.apply(&mut options);
            let path = crate::builtins::stage_with_strategy(
                native_object,
                optimize,
                options.panic_strategy,
            )?;
            println!("{}", path.display());
            Ok(true)
        }
        Command::Lex { file } => {
            let text = read(&file)?;
            let lexed = LexedStr::for_source(&text, flux_syntax::Edition::E2024);
            for i in 0..lexed.len() {
                println!(
                    "{:?}@{:?} {:?}",
                    lexed.kind(i),
                    lexed.token_range(i),
                    lexed.token_text(i)
                );
            }
            for error in lexed.errors() {
                let range = lexed.token_range(error.token);
                report(&file, &text, range, &error.message);
            }
            Ok(lexed.errors().is_empty())
        }
        Command::Parse { file } => {
            let text = read(&file)?;
            let parse = flux_syntax::parse_source_file(&text);
            print!("{:#?}", parse.root());
            for error in parse.errors() {
                report(&file, &text, error.range, &error.message);
            }
            Ok(parse.errors().is_empty())
        }
        Command::Hir { file } => {
            let (db, hir) = load(&file)?;
            print!("{}", hir.debug_dump());
            let mut errors = db.syntax_errors();
            errors.extend(crate::identifiers::diagnostics(&db));
            errors.extend(hir.diagnostics.iter().cloned());
            Ok(report_all(&db, &mut errors))
        }
        Command::Mir { file } => mir_command(&file, None).map(|status| status == ExitCode::SUCCESS),
        Command::Miri { .. } => unreachable!("handled in main"),
        Command::Build {
            file,
            output,
            options,
            crate_type,
            crate_name,
            metadata_only,
            externs,
            jit,
        } => {
            let mut options = options.resolve();
            options.jit = jit;
            let name = crate_name.unwrap_or_else(|| build::crate_name(&file));
            if crate_type == Some(CrateType::Lib) {
                let output = output.unwrap_or_else(|| PathBuf::from(format!("{name}.flib")));
                keep_input(&file, &output)?;
                flib_build::library(&file, &output, &name, options, metadata_only, &externs)
            } else {
                if metadata_only {
                    return Err("metadata-only output requires --crate-type lib".into());
                }
                let output = output.unwrap_or_else(|| PathBuf::from(&name));
                keep_input(&file, &output)?;
                if !externs.is_empty() || crate_type.is_some() {
                    return flib_build::compile(
                        &build::SourceInput::standalone(&file, &name),
                        &output,
                        options,
                        CrateType::Bin,
                        false,
                        &externs,
                    );
                }
                build::compile(build::CompileRequest {
                    file: &file,
                    crate_name: &name,
                    output: &output,
                    options,
                    sources: &[],
                    native: Default::default(),
                    jit: None,
                })
            }
        }
        Command::Test { .. }
        | Command::Print { .. }
        | Command::PackageDriver { .. }
        | Command::Run { .. } => {
            unreachable!("handled in main")
        }
        Command::Check { files } => {
            let mut ok = true;
            for file in &files {
                let text = read(file)?;
                let parse = flux_syntax::parse_source_file(&text);
                for error in parse.errors() {
                    report(file, &text, error.range, &error.message);
                }
                ok &= parse.errors().is_empty();
            }
            Ok(ok)
        }
    }
}

fn mir_command(
    file: &std::path::Path,
    args: Option<Vec<std::ffi::OsString>>,
) -> Result<ExitCode, String> {
    let (db, hir) = load(file)?;
    let providers = crate::builtins::active()
        .map(|s| s.providers())
        .transpose()?;
    let roots = providers
        .as_ref()
        .map(|(loaded, imported)| imported.required_functions(&hir.items, loaded.signatures()));
    let typed = if let Some((loaded, imported)) = &providers {
        flux_mir::check_file_from(
            &hir,
            loaded,
            imported,
            &roots.as_ref().expect("provider roots").functions,
        )
    } else {
        flux_mir::check_file(&hir)
    };
    let mut errors = db.syntax_errors();
    errors.extend(crate::identifiers::diagnostics(&db));
    errors.extend(hir.diagnostics.iter().cloned());
    errors.extend(typed.diagnostics.iter().cloned());
    if !errors.is_empty() {
        let more = if let Some((_, imported)) = &providers {
            flux_mir::check_clean_bodies_from(&hir, &typed, &errors, imported)
        } else {
            flux_mir::check_clean_bodies(&hir, &typed, &errors)
        };
        errors.extend(more);
        report_all(&db, &mut errors);
        return Ok(ExitCode::FAILURE);
    }
    let mir = if let Some((_, imported)) = &providers {
        flux_mir::build_file_from(
            &hir,
            &typed,
            imported,
            &roots.as_ref().expect("provider roots").functions,
        )
    } else {
        flux_mir::build_file(&hir, &typed)
    };
    if args.is_none() {
        print!("{}", mir.debug_dump(&hir));
    }
    report_warnings(&db, &mir.warnings);
    let mut errors = mir.diagnostics.clone();
    if !report_all(&db, &mut errors) {
        return Ok(ExitCode::FAILURE);
    }
    if let Some(mut args) = args {
        use std::io::Write;
        args.insert(0, file.as_os_str().to_owned());
        let executed = flux_mir::eval::execute(&hir, &typed.sigs, &mir, &args);
        std::io::stdout()
            .write_all(&executed.stdout)
            .map_err(|error| error.to_string())?;
        std::io::stderr()
            .write_all(&executed.stderr)
            .map_err(|error| error.to_string())?;
        if let Some(diagnostic) = executed.diagnostic {
            report_all(&db, &mut [diagnostic]);
        }
        Ok(ExitCode::from(executed.status))
    } else {
        Ok(ExitCode::SUCCESS)
    }
}

/// Rejects an output path that names the source file.
fn keep_input(file: &std::path::Path, output: &std::path::Path) -> Result<(), String> {
    if let (Ok(input), Ok(existing)) = (file.canonicalize(), output.canonicalize())
        && input == existing
    {
        return Err(format!(
            "the input file `{}` would be overwritten by the output",
            file.display()
        ));
    }
    Ok(())
}

/// Reads the program whose root is `file`, with its modules' files, and
/// lowers it.
fn load(file: &std::path::Path) -> Result<(SourceDb, Hir), String> {
    let suite = crate::builtins::active();
    let mut db = suite.map_or_else(SourceDb::new, |s| s.db.fork());
    let root = db.load(file)?;
    let name = flux_intern::Symbol::intern(&build::crate_name(file));
    let hir = if let Some(suite) = suite {
        flux_hir::lower_source_on(&mut db, (*suite.items).clone(), root, name, Vec::new())
    } else {
        flux_hir::lower(&mut db, root, name)
    };
    Ok((db, hir))
}

/// Warnings do not affect the compilation's success status.
pub(crate) fn report_warnings(db: &SourceDb, warnings: &[Diagnostic]) {
    eprint!("{}", render_warnings(db, warnings));
}

pub(crate) fn render_warnings(db: &SourceDb, warnings: &[Diagnostic]) -> String {
    let mut text = String::new();
    for warning in warnings {
        let mut warning = warning.clone();
        db.resolve_diagnostic(&mut warning);
        let file = db.file(warning.file);
        let (line, column) = line_column(file.text(), warning.range.start());
        text += &format!(
            "{}:{line}:{column}: warning: {}\n",
            file.path.display(),
            warning.message
        );
    }
    text
}

/// Reports `diagnostics` in order of file and position; whether there
/// were none.
pub(crate) fn report_all(db: &SourceDb, diagnostics: &mut [Diagnostic]) -> bool {
    report_remaining(db, diagnostics, &[]);
    diagnostics.is_empty()
}

/// Reports diagnostics while suppressing any that were already printed.
pub(crate) fn report_remaining(
    db: &SourceDb,
    diagnostics: &mut [Diagnostic],
    already_reported: &[Diagnostic],
) {
    for d in diagnostics.iter_mut() {
        db.resolve_diagnostic(d);
    }
    Diagnostic::sort(diagnostics);
    // Each expansion of a macro reports what is wrong in its definition
    // again, at the same place: once is enough.
    let mut seen: std::collections::HashSet<_> = already_reported
        .iter()
        .map(|d| (d.file, d.range, &d.message))
        .collect();
    for d in diagnostics.iter() {
        if !seen.insert((d.file, d.range, &d.message)) {
            continue;
        }
        let f = db.file(d.file);
        report(&f.path, f.text(), d.range, &d.message);
    }
}

fn read(file: &PathBuf) -> Result<String, String> {
    let text = std::fs::read_to_string(file)
        .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    // Like rustc, ignore a leading byte order mark.
    Ok(match text.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_owned(),
        None => text,
    })
}

/// Prints `file:line:column: error: message`.
pub(crate) fn report(file: &std::path::Path, text: &str, range: TextRange, message: &str) {
    let (line, column) = line_column(text, range.start());
    eprintln!("{}:{line}:{column}: error: {message}", file.display());
}

/// One-based line and column (in characters) of `offset`.
fn line_column(text: &str, offset: u32) -> (usize, usize) {
    let before = &text[..offset as usize];
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let line = before.matches('\n').count() + 1;
    let column = before[line_start..].chars().count() + 1;
    (line, column)
}

fn parse_extern(value: &str) -> Result<(String, PathBuf), String> {
    let (name, path) = value
        .split_once('=')
        .ok_or("expected alias=path for --extern")?;
    if name.is_empty()
        || path.is_empty()
        || !name
            .chars()
            .enumerate()
            .all(|(i, c)| c == '_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit()))
    {
        return Err("expected a crate alias and artifact path".into());
    }
    Ok((name.to_owned(), PathBuf::from(path)))
}

#[derive(Parser)]
#[command(name = "flux", version, about = "The Flux package manager")]
struct PackageCli {
    #[command(subcommand)]
    command: cargo::Command,
}

/// Run the package manager CLI.
pub fn package_main() -> ExitCode {
    let cli = PackageCli::parse();
    let compiler = match std::env::current_exe() {
        Ok(path) => path.with_file_name("fluxc"),
        Err(error) => {
            eprintln!("error: cannot locate fluxc: {error}");
            return ExitCode::from(2);
        }
    };
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let mut driver = std::process::Command::new(&compiler);
    driver.arg("package-driver");
    let direct = match cli.command {
        cargo::Command::Check { .. } => true,
        cargo::Command::Build { .. } => {
            std::env::var_os("FLUX_EXPERIMENT_DIRECT_BUILD_CLIENT").is_some()
        }
        _ => false,
    };
    if direct && std::env::var_os("FLUX_COMPILER_PROBE").is_none() {
        match crate::daemon::forward(&args, Some(&compiler)) {
            Some(crate::daemon::Forwarded::Finished(code)) => return code,
            Some(crate::daemon::Forwarded::Declined) => {
                driver.arg("--no-daemon");
            }
            None => {}
        }
    }
    match driver.args(args).status() {
        Ok(status) => ExitCode::from(status.code().unwrap_or(1) as u8),
        Err(error) => {
            eprintln!(
                "error: cannot run {}: {error}; install flux and fluxc together",
                compiler.display()
            );
            ExitCode::from(2)
        }
    }
}

/// Runs the package command `args`, which follow `package-driver`, in this
/// process.
pub(crate) fn run_package_args(args: Vec<std::ffi::OsString>) -> ExitCode {
    let args = ["fluxc".into(), "package-driver".into()]
        .into_iter()
        .chain(args);
    match Cli::try_parse_from(args) {
        Ok(Cli {
            command: Command::PackageDriver { command, .. },
        }) if !matches!(command, cargo::Command::Daemon { .. }) => execute_package(&command),
        Ok(_) => {
            eprintln!("error: the flux daemon runs package commands only");
            ExitCode::from(2)
        }
        Err(error) => {
            let _ = error.print();
            ExitCode::from(error.exit_code() as u8)
        }
    }
}

fn execute_package(command: &cargo::Command) -> ExitCode {
    // Select builtins after the workspace profile determines the target strategy.
    let result = cargo::execute(command);
    match result {
        Ok(code) => code,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::from(2)
        }
    }
}
