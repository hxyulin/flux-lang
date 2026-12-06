//! Source-level checks for MIR execution and memory errors.
#[path = "../../../tests/support/scratch.rs"]
mod scratch;

use std::process::Command;

#[test]
fn missing_main_reports_source_location() {
    let scratch = scratch::Scratch::new(std::env::temp_dir().join("flux-interpreter-no-main"));
    let source = scratch.path().join("no_main.rs");
    std::fs::write(
        &source,
        r#"
#![no_main]
mod nested {
    #[unsafe(no_mangle)]
    extern "C" fn main() -> i32 { 0 }
}
"#,
    )
    .unwrap();
    let panic_handler = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/run/core_panic_handler.rs");
    for file in [source, panic_handler] {
        let actual = Command::new(env!("CARGO_BIN_EXE_fluxc"))
            .arg("miri")
            .arg(&file)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&actual.stderr);
        assert_eq!(actual.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("missing main function"), "{stderr}");
        assert!(
            stderr.contains(&format!(
                "{}:1:1",
                file.file_name().unwrap().to_string_lossy()
            )),
            "{stderr}"
        );
    }
}

#[test]
fn interpreted_output_matches_rustc() {
    let scratch = scratch::Scratch::new(std::env::temp_dir().join("flux-interpreter"));
    let source = scratch.path().join("main.rs");
    std::fs::write(
        &source,
        r#"
fn apply(f: fn(u32) -> u32, value: u32) -> u32 { f(value) }
#[repr(C, packed)]
struct Packed { byte: u8, word: u32 }
#[repr(C, packed)]
struct PackedString { prefix: u8, tail: String }
#[repr(C)]
struct Pair { left: u32, right: u32 }
fn main() {
    assert_eq!(size_of::<u32>(), 4);
    let values = vec![7, apply(|x| x * 2, 21)];
    let offset = values[0];
    let add: Box<dyn Fn(u32) -> u32> = Box::new(move |x| x + offset);
    println!("{} {} {}", values[0], values[1], add(3));
    let mut packed = Packed { byte: 0, word: 8 };
    let reference = &mut packed;
    reference.word += 3;
    let word = reference.word;
    let mut pair = core::mem::MaybeUninit::<Pair>::uninit();
    let pointer = pair.as_mut_ptr();
    let left = unsafe {
        (&raw mut (*pointer).left).write(7);
        (*pointer).left
    };
    println!("{word} {left}");
    let boxed = Box::new(PackedString { prefix: 7, tail: String::from("words") });
    let tail = boxed.tail;
    println!("{} {tail}", boxed.prefix);
    eprintln!("{}", std::env::args().nth(1).unwrap());
}
"#,
    )
    .unwrap();
    let native = scratch.path().join("native");
    let compiler = Command::new("rustc")
        .args(["--edition=2024", "-C", "overflow-checks=off"])
        .arg(&source)
        .arg("-o")
        .arg(&native)
        .output()
        .unwrap();
    assert!(
        compiler.status.success(),
        "{}",
        String::from_utf8_lossy(&compiler.stderr)
    );
    let expected = Command::new(native).arg("argument").output().unwrap();
    let actual = Command::new(env!("CARGO_BIN_EXE_fluxc"))
        .arg("miri")
        .arg(&source)
        .args(["--", "argument"])
        .output()
        .unwrap();
    assert_eq!(
        actual.status.code(),
        expected.status.code(),
        "{}",
        String::from_utf8_lossy(&actual.stderr)
    );
    assert_eq!(actual.stdout, expected.stdout);
    assert_eq!(actual.stderr, expected.stderr);
}

#[test]
fn interpreted_input_and_exit_status() {
    use std::io::Write;
    use std::process::Stdio;

    let scratch = scratch::Scratch::new(std::env::temp_dir().join("flux-interpreter-streams"));
    let source = scratch.path().join("main.rs");
    std::fs::write(
        &source,
        r#"
unsafe extern "C" {
    fn read(fd: i32, buf: *mut u8, count: usize) -> isize;
}
fn main() {
    let mut bytes = [0u8; 4];
    let count = unsafe { read(0, bytes.as_mut_ptr(), bytes.len()) };
    println!("{}", core::str::from_utf8(&bytes[..count as usize]).unwrap());
    println!("{}", std::env::var("FLUX_MIRI_TEST_VALUE").unwrap());
    std::process::exit(17);
}
"#,
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_fluxc"))
        .arg("miri")
        .arg(source)
        .env("FLUX_MIRI_TEST_VALUE", "env")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"test").unwrap();
    let actual = child.wait_with_output().unwrap();
    assert_eq!(
        actual.status.code(),
        Some(17),
        "{}",
        String::from_utf8_lossy(&actual.stderr)
    );
    assert_eq!(actual.stdout, b"test\nenv\n");
}

#[test]
fn interpreted_library_programs() {
    for (name, status, stdout) in [
        ("boxed_iterator_last", 0, "boxed last 100 5\n"),
        ("fib", 109, "0112358314"),
        ("foreign_macro_items", 0, "23 47\n"),
        ("thread_local_no_semicolon", 0, "42\n"),
        (
            "const_operand_promotion",
            0,
            "[4, 8, 8, 3, 18446744073709551615, 4] [true, false, false, false] (4, -4, 3.5)\n0\n8\nitem\n2\n",
        ),
        ("transparent_structs", 0, "transparent 3 37 3 transparent\n"),
    ] {
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../tests/run/{name}.rs"));
        let actual = Command::new(env!("CARGO_BIN_EXE_fluxc"))
            .arg("miri")
            .arg(source)
            .output()
            .unwrap();
        assert_eq!(
            actual.status.code(),
            Some(status),
            "{name}: {}",
            String::from_utf8_lossy(&actual.stderr)
        );
        assert_eq!(actual.stdout, stdout.as_bytes(), "{name}");
    }
}

#[test]
fn memory_errors_include_a_source_location() {
    let scratch = scratch::Scratch::new(std::env::temp_dir().join("flux-interpreter-errors"));
    for (name, source, message) in [
        (
            "uninitialized",
            r#"fn main() { let x = core::mem::MaybeUninit::<u32>::uninit(); let x = unsafe { x.assume_init() }; std::hint::black_box(x); }"#,
            "uninitialized",
        ),
        (
            "bool",
            r#"fn main() { let x: bool = unsafe { core::mem::transmute(2u8) }; std::hint::black_box(x); }"#,
            "invalid bool",
        ),
        (
            "char",
            r#"fn main() { let x: char = unsafe { core::mem::transmute(0xd800u32) }; std::hint::black_box(x); }"#,
            "invalid char",
        ),
        (
            "misaligned",
            r#"fn main() { let x = [0u32; 2]; let p = x.as_ptr().cast::<u8>(); unsafe { std::hint::black_box(*p.add(1).cast::<u32>()); } }"#,
            "misaligned",
        ),
        (
            "misaligned_projection",
            r#"#[repr(C)] struct S { byte: u8, word: u32 } fn main() { let x = [0u32; 3]; let p = x.as_ptr().cast::<u8>(); unsafe { std::hint::black_box((*p.add(1).cast::<S>()).byte); } }"#,
            "misaligned",
        ),
        (
            "enum",
            r#"#[repr(u8)] enum E { A = 2, B = 4 } fn main() { let e: E = unsafe { core::mem::transmute(3u8) }; std::hint::black_box(e); }"#,
            "invalid enum discriminant",
        ),
        (
            "arithmetic",
            r#"fn main() { let x = std::hint::black_box(255u8); unsafe { std::hint::black_box(x.unchecked_add(1)); } }"#,
            "arithmetic precondition violated",
        ),
        (
            "freed",
            r#"fn main() { let p = Box::into_raw(Box::new(42u32)); unsafe { drop(Box::from_raw(p)); std::hint::black_box(*p); } }"#,
            "use after free",
        ),
        (
            "bounds",
            r#"fn main() { let x = [7u32; 1]; let p = x.as_ptr(); unsafe { std::hint::black_box(*p.add(1)); } }"#,
            "out of bounds",
        ),
    ] {
        let path = scratch.path().join(format!("{name}.rs"));
        std::fs::write(&path, source).unwrap();
        let actual = Command::new(env!("CARGO_BIN_EXE_fluxc"))
            .arg("miri")
            .arg(&path)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&actual.stderr);
        assert_eq!(actual.status.code(), Some(1), "{name}: {stderr}");
        assert!(stderr.contains(message), "{name}: {stderr}");
        assert!(stderr.contains(".rs:"), "{name}: {stderr}");
    }
}
