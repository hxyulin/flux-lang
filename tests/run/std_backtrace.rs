use std::backtrace::{Backtrace, BacktraceStatus};

#[inline(never)]
#[unsafe(no_mangle)]
pub fn backtrace_fixture_caller(depth: u32, force: bool) -> Backtrace {
    if depth == 0 {
        return if force {
            Backtrace::force_capture()
        } else {
            Backtrace::capture()
        };
    }
    let trace = backtrace_fixture_caller(depth - 1, force);
    std::hint::black_box(depth);
    trace
}

fn main() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Backtrace>();

    if std::env::args().any(|argument| argument == "panic") {
        panic!("backtrace fixture");
    }
    let enabled = std::env::args().any(|argument| argument == "enable");
    // SAFETY: The program has not started any other threads.
    unsafe {
        std::env::set_var("RUST_LIB_BACKTRACE", if enabled { "1" } else { "0" });
        std::env::set_var("RUST_BACKTRACE", if enabled { "0" } else { "1" });
    }
    let forced = backtrace_fixture_caller(40, true);
    let conditional = Backtrace::capture();
    println!("{:?} {:?}", forced.status(), conditional.status());
    // SAFETY: The program still has only one thread.
    unsafe { std::env::remove_var("RUST_LIB_BACKTRACE") };
    println!("{:?}", Backtrace::capture().status());
    assert_eq!(Backtrace::disabled().status(), BacktraceStatus::Disabled);

    let short = format!("{forced}");
    let full = format!("{forced:#}");
    let debug = format!("{forced:?}");
    println!(
        "{} {} {}",
        short.contains("0:"),
        full.contains("0x"),
        debug.starts_with("Backtrace ["),
    );
    // Rustc's abort build can omit unwind metadata for the recursive callers.
    if cfg!(panic = "unwind") {
        println!("{}", short.matches("backtrace_fixture_caller").count() > 32);
    }

    let executable = std::env::current_exe().unwrap();
    for setting in ["0", "1", "full"] {
        let child = std::process::Command::new(&executable)
            .arg("panic")
            .env("RUST_BACKTRACE", setting)
            .env("RUST_LIB_BACKTRACE", "0")
            .output()
            .unwrap();
        let stderr = String::from_utf8(child.stderr).unwrap();
        println!(
            "{} {} {} {} {}",
            child.status.success(),
            stderr.contains("backtrace fixture"),
            stderr.contains("stack backtrace:"),
            stderr.contains("Some details are omitted"),
            stderr.contains("0x"),
        );
    }
}
