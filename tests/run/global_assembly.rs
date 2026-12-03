use std::arch::global_asm;

global_asm!(include_str!("support/global_assembly_input.S"));
global_asm!(
    ".text",
    ".globl _flux_global_other",
    ".p2align 2\n_flux_global_other:",
    "add w0, w0, #3",
    "ret",
    options(raw)
);

unsafe extern "C" {
    fn flux_global_add(input: i32) -> i32;
    fn flux_global_other(input: i32) -> i32;
}

fn main() {
    // SAFETY: the assembly functions accept and return one C i32.
    unsafe { println!("{}", flux_global_other(flux_global_add(32))); }
}
