use std::arch::{global_asm, naked_asm};

#[cfg(target_arch = "aarch64")]
global_asm!(".globl _unit_asm_seven", ".p2align 2", "_unit_asm_seven:", "mov x0, #7", "ret");
#[cfg(target_arch = "x86_64")]
global_asm!(".globl unit_asm_seven", "unit_asm_seven:", "mov eax, 7", "ret");
unsafe extern "C" {
    fn unit_asm_seven() -> u32;
}

static BASE: u32 = 40;

extern "C" fn double(value: u32) -> u32 {
    value * 2
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
extern "C" fn bump_double(_: u32) -> u32 {
    naked_asm!("add w0, w0, #1", "b {next}", next = sym double)
}
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
extern "C" fn read_base() -> u32 {
    naked_asm!("adrp x0, {base}@PAGE", "ldr w0, [x0, {base}@PAGEOFF]", "ret", base = sym BASE)
}
#[cfg(not(target_arch = "aarch64"))]
extern "C" fn bump_double(value: u32) -> u32 {
    double(value + 1)
}
#[cfg(not(target_arch = "aarch64"))]
extern "C" fn read_base() -> u32 {
    BASE
}

mod a {
    pub fn helper(v: &[u32]) -> u32 {
        v.iter().map(|x| super::double(*x)).sum::<u32>() + super::BASE
    }
}
mod b {
    pub fn other(v: &[u32]) -> usize {
        v.iter().filter(|x| **x > 2).count()
    }
}

fn main() {
    let v = vec![1, 2, 3, 4];
    // SAFETY: the assembly function takes no arguments and returns a C u32.
    let seven = unsafe { unit_asm_seven() };
    println!("{seven} {} {} {}", bump_double(read_base()), a::helper(&v), b::other(&v));
}
