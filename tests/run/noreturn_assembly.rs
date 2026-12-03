use std::arch::asm;

fn trap() -> ! {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        asm!("brk #0", options(noreturn, nomem, nostack))
    }
    #[cfg(target_arch = "x86_64")]
    unsafe {
        asm!("ud2", options(noreturn, nomem, nostack))
    }
}

fn main() {
    let arguments = std::env::args().len();
    if arguments == 0 {
        trap();
    }
    println!("arguments {arguments}");
}
