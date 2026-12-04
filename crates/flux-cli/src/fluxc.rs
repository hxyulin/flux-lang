fn main() -> std::process::ExitCode {
    // Constants may nest calls as deep as their crate's recursion limit.
    flux_mir::eval::with_stack(64 << 20, flux_cli::compiler_main)
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}
