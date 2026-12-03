#![cfg_attr(panic = "abort", no_std)]
#![cfg_attr(panic = "abort", no_main)]

#[cfg(panic = "abort")]
mod native {
    use core::fmt::{self, Write};
    use core::panic::PanicInfo;

    #[link(name = "System")]
    unsafe extern "C" {
        fn write(fd: i32, data: *const u8, len: usize) -> isize;
        fn _exit(status: i32) -> !;
    }

    struct Output;

    impl Write for Output {
        fn write_str(&mut self, data: &str) -> fmt::Result {
            let written = unsafe { write(1, data.as_ptr(), data.len()) };
            if written == data.len() as isize { Ok(()) } else { Err(fmt::Error) }
        }
    }

    #[panic_handler]
    fn handler(info: &PanicInfo<'_>) -> ! {
        let _ = writeln!(Output, "{}", info.message());
        let _ = writeln!(Output, "message needs formatting: {}", info.message().as_str().is_none());
        let _ = writeln!(Output, "has source location: {}", info.location().is_some());
        unsafe { _exit(19) }
    }

    #[unsafe(no_mangle)]
    extern "C" fn main() -> i32 {
        panic!("native panic {}", core::hint::black_box(37));
    }

    // rustc's precompiled core can reference the personality even in this
    // abort-only executable. Reaching it would be a test failure.
    #[unsafe(no_mangle)]
    extern "C" fn rust_eh_personality() -> ! {
        unsafe { _exit(99) }
    }
}

#[cfg(panic = "unwind")]
fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    let result = std::panic::catch_unwind(|| panic!("unwinding Rust panic"));
    println!("caught: {}", result.is_err());
}
