fn main() -> std::process::ExitCode {
    // A JIT image's `#!` line starts fluxc to run it on the main thread.
    if let Some(code) = flux_cli::jit_exec() {
        return code;
    }
    // Constants may nest calls as deep as their crate's recursion limit.
    let code = flux_mir::eval::with_stack(64 << 20, flux_cli::compiler_main)
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    // `fluxc run --jit` runs the program here, on the main thread.
    flux_cli::run_pending_jit().unwrap_or(code)
}
