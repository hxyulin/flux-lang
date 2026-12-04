//! Assembly remains opaque even when every register output is unused.
#![cfg(target_arch = "aarch64")]

#[test]
fn tied_asm_effects_survive_optimization() {
    let source = r#"
        use core::arch::asm;
        fn main() {
            let mut x=7u64;
            unsafe { asm!("/*{0}*/",inout(reg)x); }
            unsafe { asm!("nop"); }
        }
    "#;
    let (_, _, hir) = flux_hir::lower_text("main.rs", source);
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
    let typed = flux_mir::check_file(&hir);
    assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
    let mir = flux_mir::build_file(&hir, &typed);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    let module = flux_codegen::lower_module(&hir, &typed, &mir).unwrap();
    for tier in [
        keel_opt::OptimizationTier::None,
        keel_opt::OptimizationTier::Full,
    ] {
        let mut module = module.clone();
        keel_opt::optimize_with_tier(&mut module, tier).unwrap();
        keel_ir::verify_module(&module).unwrap();
        let mut holders = 0;
        for function in &module.functions {
            let mut count = 0;
            for (_, instruction) in function.layout_insts() {
                if let keel_ir::InstData::InlineAsm { asm, args } = function.inst_data(instruction)
                    && (asm.template == "nop"
                        || (asm.template.starts_with("/*") && !asm.inputs.is_empty()))
                {
                    count += 1;
                    assert!(asm.clobbers.contains(&keel_ir::AsmClobber::Memory));
                    assert!(asm.clobbers.contains(&keel_ir::AsmClobber::Flags));
                    assert_eq!(
                        function.inst_data(instruction).memory_effects(),
                        keel_ir::MemoryEffects::Barrier
                    );
                    if !asm.outputs.is_empty() {
                        assert_eq!(
                            asm.outputs,
                            [(keel_ir::AsmOperand::Reg, keel_ir::Type::I64)]
                        );
                        assert_eq!(asm.inputs, [keel_ir::AsmOperand::Tied(0)]);
                        assert_eq!(args.len(), 1);
                    }
                }
            }
            // Optimization may inline `main` into the C entry point; each copy
            // keeps both statements.
            if count != 0 {
                assert_eq!(count, 2, "{tier:?}: {:?}", function.name);
                holders += 1;
            }
        }
        assert!(holders > 0, "{tier:?}: the assembly was removed");
        keel_codegen::compile(&module, flux_codegen::Target::Aarch64AppleDarwin).unwrap();
    }
}

#[test]
fn standard_hints_survive_optimization() {
    let source = r#"
        fn main() {
            std::hint::spin_loop();
            std::process::exit(std::hint::black_box(5));
        }
    "#;
    let (_, _, hir) = flux_hir::lower_text("main.rs", source);
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
    let typed = flux_mir::check_file(&hir);
    assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
    let mir = flux_mir::build_file(&hir, &typed);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    let mut module = flux_codegen::lower_module(&hir, &typed, &mir).unwrap();
    keel_opt::optimize_with_tier(&mut module, keel_opt::OptimizationTier::Full).unwrap();
    keel_ir::verify_module(&module).unwrap();

    let mut opaque_input = false;
    let mut spin_hint = false;
    for function in &module.functions {
        for (_, instruction) in function.layout_insts() {
            if let keel_ir::InstData::InlineAsm { asm, args } = function.inst_data(instruction) {
                opaque_input |= asm.template.is_empty()
                    && args.len() == 1
                    && asm.clobbers.contains(&keel_ir::AsmClobber::Memory);
                spin_hint |= asm.template == "/* spin_loop */";
            }
        }
    }
    assert!(
        opaque_input,
        "black_box's input must pass through a barrier"
    );
    assert!(spin_hint, "spin_loop must emit the processor hint");
    for (target, instruction) in [
        (
            flux_codegen::Target::Aarch64AppleDarwin,
            &b"\xdf\x3f\x03\xd5"[..],
        ),
        (flux_codegen::Target::X86_64LinuxGnu, &b"\xf3\x90"[..]),
    ] {
        let object = flux_codegen::compile_object(
            &mut module.clone(),
            target,
            keel_opt::OptimizationTier::None,
        )
        .unwrap();
        assert!(
            object
                .windows(instruction.len())
                .any(|bytes| bytes == instruction)
        );
    }
}
