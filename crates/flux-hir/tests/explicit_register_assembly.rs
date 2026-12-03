//! Explicit operands preserve register identity and Rust's template restrictions.
use std::process::Command;

#[test]
fn explicit_register_operands_match_rustc() {
    let (register, alias, reserved, foreign) = if cfg!(target_arch = "aarch64") {
        ("x0", "w0", "x29", "rax")
    } else {
        ("rax", "eax", "rsp", "x0")
    };
    let root = std::env::temp_dir().join(format!("flux-explicit-registers-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    for (name, accepted, assembly) in [
        ("input", true, format!("\"\", in(\"{register}\") 1usize")),
        ("alias_input", true, format!("\"\", in(\"{alias}\") 1u32")),
        (
            "overlap",
            false,
            format!("\"\", in(\"{register}\") 1usize, in(\"{alias}\") 2u32"),
        ),
        (
            "late_output_alias",
            true,
            format!("\"\", in(\"{register}\") 1usize, lateout(\"{alias}\") _"),
        ),
        (
            "late_output_before_input",
            true,
            format!("\"\", lateout(\"{alias}\") _, in(\"{register}\") 1usize"),
        ),
        (
            "early_output_alias",
            false,
            format!("\"\", in(\"{register}\") 1usize, out(\"{alias}\") _"),
        ),
        (
            "late_output_twice",
            false,
            format!("\"\", lateout(\"{alias}\") _, lateout(\"{register}\") _"),
        ),
        (
            "reserved",
            false,
            format!("\"\", in(\"{reserved}\") 1usize"),
        ),
        ("foreign", false, format!("\"\", in(\"{foreign}\") 1usize")),
        (
            "placeholder",
            false,
            format!("\"{{0}}\", in(\"{register}\") 1usize"),
        ),
        (
            "named",
            false,
            format!("\"\", value = in(\"{register}\") 1usize"),
        ),
    ] {
        let source = format!("use core::arch::asm; fn main() {{ unsafe {{ asm!({assembly}); }} }}");
        let path = root.join(format!("{name}.rs"));
        std::fs::write(&path, &source).unwrap();
        let oracle = Command::new("rustc")
            .args(["--edition=2024", "--emit=metadata"])
            .arg(&path)
            .arg("-o")
            .arg(root.join(format!("{name}.rmeta")))
            .output()
            .unwrap();
        assert_eq!(
            oracle.status.success(),
            accepted,
            "rustc {name}: {}",
            String::from_utf8_lossy(&oracle.stderr)
        );
        let (_, _, hir) = flux_hir::lower_text(&path, &source);
        assert_eq!(
            hir.diagnostics.is_empty(),
            accepted,
            "Flux {name}: {:?}",
            hir.diagnostics
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn explicit_register_identity_survives_metadata() {
    use flux_hir::AsmRegister;
    use flux_hir::flib::{Decode, Decoder, Encode, Encoder};
    use flux_intern::Symbol;
    for value in [
        AsmRegister::InputFixed(Symbol::intern("x0")),
        AsmRegister::Fixed(Symbol::intern("v1")),
        AsmRegister::OutputFixed(Symbol::intern("rax")),
        AsmRegister::LateOutputFixed(Symbol::intern("x0")),
    ] {
        let mut encoder = Encoder::new();
        value.encode(&mut encoder).unwrap();
        let bytes = encoder.into_bytes();
        let mut decoder = Decoder::new(&bytes);
        assert_eq!(AsmRegister::decode(&mut decoder).unwrap(), value);
        decoder.finish().unwrap();
    }
}

#[test]
fn discarded_outputs_require_a_live_output_for_pure_assembly() {
    let root = std::env::temp_dir().join(format!("flux-discarded-asm-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    for (name, accepted, assembly) in [
        ("output", true, "\"/* {0} */\", out(reg) _"),
        ("split", true, "\"/* {0} */\", inout(reg) 1usize => _"),
        (
            "pure_output",
            false,
            "\"/* {0} */\", out(reg) _, options(pure, nomem)",
        ),
        (
            "pure_split",
            false,
            "\"/* {0} */\", inout(reg) 1usize => _, options(pure, nomem)",
        ),
        ("noreturn", true, "\"\", options(noreturn)"),
        (
            "noreturn_output",
            false,
            "\"/* {0} */\", out(reg) _, options(noreturn)",
        ),
    ] {
        let source = format!("fn main() {{ unsafe {{ core::arch::asm!({assembly}); }} }}");
        let path = root.join(format!("{name}.rs"));
        std::fs::write(&path, &source).unwrap();
        let oracle = Command::new("rustc")
            .args(["--edition=2024", "--emit=metadata"])
            .arg(&path)
            .arg("-o")
            .arg(root.join(format!("{name}.rmeta")))
            .output()
            .unwrap();
        assert_eq!(
            oracle.status.success(),
            accepted,
            "{name}: {}",
            String::from_utf8_lossy(&oracle.stderr)
        );
        let (_, _, hir) = flux_hir::lower_text(&path, &source);
        assert_eq!(
            hir.diagnostics.is_empty(),
            accepted,
            "{name}: {:?}",
            hir.diagnostics
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn assembly_options_read_older_metadata() {
    use flux_hir::AsmOptions;
    use flux_hir::flib::{Decode, Decoder, Encode, Encoder};

    let mut old = Decoder::new(&[1, 0, 0, 0, 1]);
    let options = AsmOptions::decode(&mut old).unwrap();
    old.finish().unwrap();
    assert!(options.nomem && options.pure && !options.noreturn);

    let options = AsmOptions {
        noreturn: true,
        ..AsmOptions::default()
    };
    let mut encoder = Encoder::new();
    options.encode(&mut encoder).unwrap();
    let bytes = encoder.into_bytes();
    let mut decoder = Decoder::new(&bytes);
    assert_eq!(AsmOptions::decode(&mut decoder).unwrap(), options);
    decoder.finish().unwrap();
}
