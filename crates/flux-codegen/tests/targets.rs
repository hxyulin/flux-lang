#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
#[path = "../../flux-cli/tests/support/process.rs"]
mod process;

use flux_codegen::{OptimizationTier, Target};

#[test]
fn macho_object_keeps_link_names_outside_assembly_grammar() {
    let source = r#"
#[used]
#[unsafe(link_section = ".native-end,counter.current")]
static COUNTER: u32 = 37;

#[unsafe(export_name = "exact\nname")]
#[unsafe(link_section = "__TEXT,step.fast")]
pub extern "C" fn step(value: u32) -> u32 { value + COUNTER }

unsafe extern "C" {
    #[link_name = "exact\nname"]
    fn call(value: u32) -> u32;
}

fn main() { println!("{}", unsafe { call(5) }); }
"#;
    let (_, _, hir) = flux_hir::lower_text("native-names.rs", source);
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
    let typed = flux_mir::check_file(&hir);
    assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
    let mir = flux_mir::build_file(&hir, &typed);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    let mut module = flux_codegen::lower_module(&hir, &typed, &mir).unwrap();
    let object = flux_codegen::compile_object(
        &mut module,
        Target::Aarch64AppleDarwin,
        OptimizationTier::Fast,
    )
    .unwrap();

    // A Mach-O section header begins with its 16-byte name and segment.
    for (name, segment) in [("counter.current", ".native-end"), ("step.fast", "__TEXT")] {
        let mut header = [0; 32];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[16..16 + segment.len()].copy_from_slice(segment.as_bytes());
        assert!(object.windows(header.len()).any(|bytes| bytes == header));
    }
    let symbol = b"_exact\nname\0";
    assert!(object.windows(symbol.len()).any(|bytes| bytes == symbol));
}

#[test]
fn every_tier_uses_target_selection_for_offset_loads() {
    let source = "func @probe(ptr) -> i64 {\nblock0(v0: ptr):\n v1 = iconst.i64 8\n v2 = ptradd v0, v1\n v3 = load.i64 v2\n return v3\n}\n";
    for tier in [
        OptimizationTier::None,
        OptimizationTier::Fast,
        OptimizationTier::Basic,
        OptimizationTier::Full,
    ] {
        let mut module = keel_ir::parse(source).unwrap();
        let actual =
            flux_codegen::compile_object(&mut module, Target::Aarch64AppleDarwin, tier).unwrap();
        let assembled = |selection| {
            let program = batch_program(&module, Target::Aarch64AppleDarwin, selection, tier);
            keel_asm::assemble_program(&program, Default::default()).unwrap()
        };
        let baseline = assembled(keel_codegen::SelectionTier::Baseline);
        let selected = assembled(keel_codegen::SelectionTier::Full);
        assert!(
            selected.text.len() < baseline.text.len(),
            "the offset load must fold into one memory instruction"
        );
        assert_eq!(
            actual,
            selected.to_macho().unwrap(),
            "{tier:?} must use Keel's target selector"
        );
    }
}

#[test]
fn fast_build_uses_full_selection_and_preserves_timed_output() {
    let source = "func @probe(ptr) -> i64 {\nblock0(v0: ptr):\n v1 = iconst.i64 8\n v2 = ptradd v0, v1\n v3 = load.i64 v2\n return v3\n}\n";
    let mut module = keel_ir::parse(source).unwrap();
    let mut timed_module = module.clone();
    let actual =
        flux_codegen::compile_fast_object(&mut module, Target::Aarch64AppleDarwin).unwrap();
    let selected = keel_codegen::compile_program_with_pipeline(
        &module,
        Target::Aarch64AppleDarwin,
        &keel_codegen::CodegenPipeline {
            selector: &keel_codegen::SelectionTier::Full,
            allocator: &keel_codegen::regalloc::AllocationTier::Full,
        },
    )
    .unwrap();
    let selected = keel_asm::assemble_program(&selected, Default::default()).unwrap();
    assert_eq!(actual, selected.to_macho().unwrap());
    let (timed, parts) = flux_codegen::compile_fast_object_with_timings(
        &mut timed_module,
        Target::Aarch64AppleDarwin,
    );
    assert_eq!(actual, timed.unwrap());
    assert!(
        parts.verify.is_some()
            && parts.optimize.is_some()
            && parts.codegen.is_some()
            && parts.assemble.is_some()
    );
}

#[test]
fn supported_object_formats_and_unimplemented_linux_target() {
    let (_, _, hir) = flux_hir::lower_text("main.rs", "fn main() { println!(\"{}\", 42); }");
    assert!(hir.diagnostics.is_empty());
    let typed = flux_mir::check_file(&hir);
    assert!(typed.diagnostics.is_empty());
    let mir = flux_mir::build_file(&hir, &typed);
    assert!(mir.diagnostics.is_empty());
    let module = flux_codegen::lower_module(&hir, &typed, &mir).unwrap();
    for tier in [
        OptimizationTier::None,
        OptimizationTier::Fast,
        OptimizationTier::Basic,
        OptimizationTier::Full,
    ] {
        for (target, magic) in [
            (Target::Aarch64AppleDarwin, [0xcf, 0xfa, 0xed, 0xfe]),
            (Target::X86_64LinuxGnu, *b"\x7fELF"),
        ] {
            let object = flux_codegen::compile_object(&mut module.clone(), target, tier).unwrap();
            assert_eq!(object[..4], magic, "{target:?} {tier:?}");
        }
    }
    assert_eq!(
        flux_codegen::compile_object(
            &mut module.clone(),
            Target::Aarch64LinuxGnu,
            OptimizationTier::None,
        )
        .unwrap_err()
        .to_string(),
        "code generation for AArch64 Linux is not supported yet"
    );
    assert_eq!(
        flux_codegen::link_executable(
            &[],
            Target::Aarch64LinuxGnu,
            std::path::Path::new("unused"),
        )
        .unwrap_err().to_string(),
        "linking for AArch64 Linux is not supported yet"
    );
}

#[test]
fn reserved_workers_preserve_large_darwin_objects() {
    use std::fmt::Write as _;

    let mut source = String::new();
    for index in 0..1024 {
        writeln!(
            source,
            "func @f{index}() -> i64 {{\nblock0:\n v0 = iconst.i64 {index}\n return v0\n}}"
        )
        .unwrap();
    }
    let module = keel_ir::parse(&source).unwrap();
    let target = Target::Aarch64AppleDarwin;
    let serial =
        flux_codegen::compile_object(&mut module.clone(), target, OptimizationTier::None).unwrap();
    let parallel = flux_codegen::workers::with_limit(4, || {
        flux_codegen::compile_object(&mut module.clone(), target, OptimizationTier::None)
    })
    .unwrap();
    assert_eq!(parallel, serial);
}

#[test]
fn small_objects_do_not_depend_on_the_number_of_workers() {
    let text = r#"fn main() { println!("{:?}", vec![1u8, 2].iter().map(|n| n * 2).max()); }"#;
    let (_, _, hir) = flux_hir::lower_text("main.rs", text);
    let typed = flux_mir::check_file(&hir);
    let mir = flux_mir::build_file(&hir, &typed);
    let module = flux_codegen::lower_module(&hir, &typed, &mir).unwrap();
    for target in [Target::Aarch64AppleDarwin, Target::X86_64LinuxGnu] {
        for tier in [OptimizationTier::None, OptimizationTier::Full] {
            // Workers also encode their chunks when there are many of them.
            let [serial, few, many] = [1, 4, 16].map(|jobs| {
                flux_codegen::workers::with_limit(jobs, || {
                    flux_codegen::compile_object(&mut module.clone(), target, tier).unwrap()
                })
            });
            assert!(few == serial, "{target:?} {tier:?}");
            assert!(many == serial, "{target:?} {tier:?}");
        }
    }
}

#[test]
fn opt_in_timings_preserve_objects_and_partial_verification_failure() {
    let (_, _, hir) = flux_hir::lower_text("main.rs", "fn main() { println!(\"timed\"); }");
    let typed = flux_mir::check_file(&hir);
    let mir = flux_mir::build_file(&hir, &typed);
    let module = flux_codegen::lower_module(&hir, &typed, &mir).unwrap();
    for tier in [OptimizationTier::None, OptimizationTier::Full] {
        let ordinary =
            flux_codegen::compile_object(&mut module.clone(), Target::Aarch64AppleDarwin, tier)
                .unwrap();
        let (timed, scopes) = flux_codegen::compile_object_with_timings(
            &mut module.clone(),
            Target::Aarch64AppleDarwin,
            tier,
        );
        assert_eq!(timed.unwrap(), ordinary);
        assert!(scopes.verify.is_some());
        assert!(scopes.optimize.is_some());
        assert!(scopes.codegen.is_some());
        assert!(scopes.assemble.is_some());
    }
    // An unterminated block must fail before optimization or native codegen.
    let mut invalid = keel_ir::Module::default();
    let mut function = keel_ir::Function::new("invalid", keel_ir::Signature::new(&[], &[]));
    function.create_block();
    invalid.functions.push(function);
    let ordinary = flux_codegen::compile_object(
        &mut invalid.clone(),
        Target::Aarch64AppleDarwin,
        OptimizationTier::None,
    )
    .unwrap_err();
    let (result, scopes) = flux_codegen::compile_object_with_timings(
        &mut invalid,
        Target::Aarch64AppleDarwin,
        OptimizationTier::None,
    );
    assert_eq!(result.unwrap_err().to_string(), ordinary.to_string());
    assert_eq!(ordinary.stage(), flux_codegen::Stage::Verify);
    assert!(scopes.verify.is_some());
    assert!(scopes.optimize.is_none());
    assert!(scopes.codegen.is_none());
    assert!(scopes.assemble.is_none());
}

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
#[test]
fn specialization_probe_reports_live_imports() {
    let entry = keel_asm::assemble_object(concat!(
        ".text\n.globl _main\n_main:\n",
        "stp x29, x30, [sp, #-16]!\nbl _flux_live_template\n",
        "ldp x29, x30, [sp], #16\nret\n",
    ))
    .unwrap();
    let dead = keel_asm::assemble_object(concat!(
        ".text\n.globl _unused\n_unused:\n",
        "stp x29, x30, [sp, #-16]!\nbl _flux_dead_template\n",
        "ldp x29, x30, [sp], #16\nret\n",
    ))
    .unwrap();
    let inputs = [
        flux_codegen::ObjectInput {
            name: "entry",
            bytes: &entry,
        },
        flux_codegen::ObjectInput {
            name: "dead",
            bytes: &dead,
        },
    ];
    let candidates = [
        "_flux_live_template".to_owned(),
        "_flux_dead_template".to_owned(),
    ]
    .into_iter()
    .collect();
    let image = flux_codegen::probe_specialization_imports(
        &inputs,
        &Default::default(),
        "/flux-test-templates.dylib",
        &candidates,
    )
    .unwrap();
    assert!(
        image
            .windows(20)
            .any(|window| window == b"_flux_live_template\0")
    );
    assert!(
        !image
            .windows(20)
            .any(|window| window == b"_flux_dead_template\0")
    );
}

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
#[test]
fn linker_dead_strip_collects_sections_but_not_individual_functions() {
    let entry = keel_asm::assemble_object(".text\n.globl _main\n_main:\n stp x29, x30, [sp, #-16]!\n bl _live\n mov w0, #0\n ldp x29, x30, [sp], #16\n ret\n").unwrap();
    let shared = keel_asm::assemble_object(".text\n.globl _live\n_live:\n mov x0, #7\n ret\n.globl _dead_same\n_dead_same:\n mov x0, #11\n ret\n").unwrap();
    let unused = keel_asm::assemble_object(
        ".text\n.globl _dead_separate\n_dead_separate:\n mov x0, #13\n ret\n",
    )
    .unwrap();
    let inputs = [
        keel_link::Input {
            name: "entry",
            bytes: &entry,
        },
        keel_link::Input {
            name: "shared",
            bytes: &shared,
        },
        keel_link::Input {
            name: "unused",
            bytes: &unused,
        },
    ];
    let mut sizes = Vec::new();
    for dead_strip in [false, true] {
        let executable = keel_link::link(&inputs, native_link_options(dead_strip)).unwrap();
        let contains = |name: &[u8]| {
            executable
                .bytes
                .windows(name.len())
                .any(|bytes| bytes == name)
        };
        assert!(contains(b"_live\0"));
        assert!(
            contains(b"_dead_same\0"),
            "a live input text section keeps all its functions"
        );
        assert_eq!(contains(b"_dead_separate\0"), !dead_strip);
        sizes.push(executable.bytes.len());
    }
    assert!(
        sizes[1] < sizes[0],
        "discarding an entire unused section must shrink the executable"
    );
    eprintln!("dead_strip off/on bytes: {sizes:?}; unreachable definitions retained: 2/1");
}

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
fn native_link_options(dead_strip: bool) -> keel_link::Options {
    static SDK: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    let sdk = SDK.get_or_init(|| {
        std::env::var_os("SDKROOT")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../out/flib-codegen")
                    .join(format!("{}-dead-strip-sdk", std::process::id()));
                std::fs::create_dir_all(&directory).unwrap();
                let output = process::run(
                    std::process::Command::new("xcrun").args([
                        "--sdk",
                        "macosx",
                        "--show-sdk-path",
                    ]),
                    &directory,
                    "sdk",
                    std::time::Duration::from_secs(30),
                )
                .completed();
                assert!(output.status.success());
                std::path::PathBuf::from(String::from_utf8(output.stdout).unwrap().trim())
            })
    });
    let system = keel_link::Dylib::from_tbd(&sdk.join("usr/lib/libSystem.tbd"), sdk).unwrap();
    keel_link::Options {
        dead_strip,
        dylibs: vec![system],
        ..keel_link::Options::default()
    }
}

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
#[test]
fn dead_strip_removes_unused_exports_from_a_live_text_section() {
    use flux_codegen::{Compilation, OutputKind};
    use flux_intern::Symbol;
    let (mut db, _, mut library) = flux_hir::lower_text_bare(
        "library.rs",
        "pub fn live() -> u64 { 7 } pub fn dead() -> u64 { 11 } fn private_dead() -> u64 { 13 }",
    );
    let library_id = library.items.main_crate();
    let root = db.add("consumer.rs", "fn main() { let _value = a::live(); }");
    let mut hir = flux_hir::lower_source_on(
        &mut db,
        library.items,
        root,
        Symbol::intern("consumer"),
        vec![(Symbol::intern("a"), library_id)],
    );
    let functions: Vec<_> = library.bodies.iter().map(|(id, _)| id).collect();
    for id in functions {
        hir.bodies.insert(id, library.bodies.remove(id).unwrap());
    }
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
    let typed = flux_mir::check_file(&hir);
    assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
    let mir = flux_mir::build_file(&hir, &typed);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    let hashes = [(library_id, [113; 32]), (hir.items.main_crate(), [114; 32])];
    let compilation = Compilation {
        kind: OutputKind::Library(library_id),
        crate_hashes: &hashes,
        imported: &[],
        builtin_object: false,
        required_functions: &[],
        required_instances: &[],
        defer_shared: false,
    };
    let library =
        flux_codegen::lower_crate_with_requirements(&hir, &typed, &mir, compilation).unwrap();
    assert_eq!(
        library.module.functions.len(),
        2,
        "only both public exports belong to the library object"
    );
    let dead = library
        .module
        .functions
        .iter()
        .find(|function| function.name.contains("4dead"))
        .unwrap()
        .name
        .clone();
    assert!(
        !library
            .module
            .functions
            .iter()
            .any(|function| function.name.contains("private_dead"))
    );
    let consumer = flux_codegen::lower_crate(
        &hir,
        &typed,
        &mir,
        Compilation {
            kind: OutputKind::Executable,
            imported: &[library_id],
            required_instances: &library.required_instances,
            ..compilation
        },
    )
    .unwrap();
    for tier in [OptimizationTier::None, OptimizationTier::Full] {
        let library_object = flux_codegen::compile_object(
            &mut library.module.clone(),
            Target::Aarch64AppleDarwin,
            tier,
        )
        .unwrap();
        let consumer_object =
            flux_codegen::compile_object(&mut consumer.clone(), Target::Aarch64AppleDarwin, tier)
                .unwrap();
        let inputs = [
            keel_link::Input {
                name: "library",
                bytes: &library_object,
            },
            keel_link::Input {
                name: "consumer",
                bytes: &consumer_object,
            },
        ];
        let mut sizes = Vec::new();
        for dead_strip in [false, true] {
            let executable = keel_link::link(&inputs, native_link_options(dead_strip)).unwrap();
            // Keel strips atom by atom, so the unreachable export goes even
            // though it shares the live library text section.
            assert_eq!(
                executable
                    .bytes
                    .windows(dead.len())
                    .any(|bytes| bytes == dead.as_bytes()),
                !dead_strip,
                "the unreachable exported function is kept only without dead strip"
            );
            sizes.push(executable.bytes.len());
        }
        assert!(
            sizes[1] < sizes[0],
            "dead strip shrinks the executable: {sizes:?}"
        );
        eprintln!("user library {tier:?}, dead_strip off/on executable bytes: {sizes:?}");
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn linux_native_link_preserves_output_on_failure() {
    let directory = std::env::temp_dir().join(format!("flux-linux-link-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let output = directory.join("program");
    std::fs::write(&output, b"previous executable").unwrap();
    let error =
        flux_codegen::link_executable(b"invalid ELF", Target::X86_64LinuxGnu, &output).unwrap_err();
    assert_eq!(error.stage(), flux_codegen::Stage::Link);
    assert_eq!(std::fs::read(&output).unwrap(), b"previous executable");
    assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
    std::fs::remove_dir_all(directory).unwrap();
}

fn batch_program(
    module: &keel_ir::Module,
    target: Target,
    selection: keel_codegen::SelectionTier,
    tier: OptimizationTier,
) -> keel_asm_ir::Program {
    use keel_codegen::regalloc::{AllocationTier, CallSiteAllocator, RegisterAllocator};
    let mut emission = keel_codegen::EmissionOptions::default();
    let optimized_arm = tier == OptimizationTier::Full && target == Target::Aarch64AppleDarwin;
    emission.pressure_schedule = optimized_arm;
    emission.place_blocks = optimized_arm;
    let allocator: &(dyn RegisterAllocator + Sync) = if optimized_arm {
        &CallSiteAllocator {
            base: AllocationTier::Bounded,
        }
    } else {
        &AllocationTier::Full
    };
    keel_codegen::Request::new(
        target,
        keel_codegen::CodegenPipeline {
            selector: &selection,
            allocator,
        },
    )
    .emission(emission)
    .program(module)
    .unwrap()
}

/// flux gives a local constant that is named by its contents a linker-private
/// name, which a linked image leaves out of its symbol table.
fn hide_constant_names(assembly: &mut keel_asm::Assembly) {
    let content_named = |name: &str| {
        ["___flux_promoted_", "___flux_vtable_", "___flux_str_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
    };
    let mut hidden = std::collections::HashSet::new();
    for symbol in &mut assembly.symbols {
        if symbol.offset.is_some()
            && !symbol.global
            && !symbol.no_dead_strip
            && content_named(&symbol.name)
        {
            hidden.insert(symbol.name.clone());
            symbol.name.insert(0, 'l');
        }
    }
    let rename = |name: &mut String| {
        if hidden.contains(name.as_str()) {
            name.insert(0, 'l');
        }
    };
    for relocation in &mut assembly.relocations {
        rename(&mut relocation.symbol);
        if let Some(symbol) = &mut relocation.subtract_symbol {
            rename(symbol);
        }
    }
}

/// Keep the batch API as an independent reference for chunk layout and metadata.
fn batch_object(module: &keel_ir::Module, target: Target, tier: OptimizationTier) -> Vec<u8> {
    let program = batch_program(module, target, keel_codegen::SelectionTier::Full, tier);
    match target {
        Target::Aarch64AppleDarwin => {
            let mut assembly = keel_asm::assemble_program(&program, Default::default()).unwrap();
            hide_constant_names(&mut assembly);
            assembly.to_macho().unwrap()
        }
        Target::X86_64LinuxGnu => {
            let features =
                keel_codegen::x86_features::module_features(module, Default::default()).unwrap();
            keel_asm::x86::assemble_program_object_with_features(&program, features).unwrap()
        }
        _ => panic!("unexpected comparison target {target:?}"),
    }
}

#[test]
fn streamed_objects_preserve_symbols_relocations_and_unwind_metadata() {
    let source = r#"
        struct Pair { left: u64, right: u64 }
        static DATA: [u8; 4] = [3, 5, 7, 11];
        static CALL: fn(u64) -> u64 = compute;
        #[inline(never)]
        fn compute(mut value: u64) -> u64 {
            let mut i = 0;
            while i < DATA.len() {
                if value & 1 == 0 { value += DATA[i] as u64; }
                else { value ^= DATA[i] as u64; }
                i += 1;
            }
            value
        }
        fn pair(value: u64) -> Pair { Pair { left: compute(value), right: (CALL)(value + 1) } }
        fn main() { let pair = pair(13); println!("{} {}", pair.left, pair.right); }
    "#;
    let (_, _, hir) = flux_hir::lower_text("streamed.rs", source);
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
    let typed = flux_mir::check_file(&hir);
    assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
    let mir = flux_mir::build_file(&hir, &typed);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    let module = flux_codegen::lower_module(&hir, &typed, &mir).unwrap();
    for target in [Target::Aarch64AppleDarwin, Target::X86_64LinuxGnu] {
        for tier in [OptimizationTier::None, OptimizationTier::Full] {
            let mut optimized = module.clone();
            let actual = flux_codegen::compile_object(&mut optimized, target, tier).unwrap();
            let expected = batch_object(&optimized, target, tier);
            assert_eq!(actual, expected, "{target:?} {tier:?}");
            let (timed, scopes) =
                flux_codegen::compile_object_with_timings(&mut module.clone(), target, tier);
            assert_eq!(timed.unwrap(), expected, "timed {target:?} {tier:?}");
            assert!(scopes.codegen.is_some() && scopes.assemble.is_some());
        }
    }
}

#[test]
fn streaming_preserves_assembly_error_stage_and_diagnostic() {
    let mut module =
        keel_ir::parse("func @probe() -> i64 {\nblock0:\n v0 = iconst.i64 7\n return v0\n}\n")
            .unwrap();
    module
        .assembly
        .push(".text\n.this_directive_is_invalid\n".into());
    let target = Target::X86_64LinuxGnu;
    let program = keel_codegen::compile_program_with_pipeline(
        &module,
        target,
        &keel_codegen::CodegenPipeline {
            selector: &keel_codegen::SelectionTier::Baseline,
            allocator: &keel_codegen::regalloc::AllocationTier::Full,
        },
    )
    .unwrap();
    let expected =
        keel_asm::x86::assemble_program_object_with_features(&program, Default::default())
            .unwrap_err();
    let (actual, scopes) =
        flux_codegen::compile_object_with_timings(&mut module, target, OptimizationTier::None);
    let actual = actual.unwrap_err();
    assert_eq!(actual.stage(), flux_codegen::Stage::Assemble);
    assert_eq!(actual.to_string(), expected.to_string());
    assert!(scopes.codegen.is_some() && scopes.assemble.is_some());
}

#[test]
fn lifecycle_arrays_survive_object_emission_on_both_native_formats() {
    use keel_ir::{DataInit, DataItem, DataObject, section::SectionName};

    for (target, name, emitted_name) in [
        (
            Target::Aarch64AppleDarwin,
            "__DATA,__mod_init_func",
            "__mod_init_func",
        ),
        (Target::X86_64LinuxGnu, ".init_array", ".init_array"),
        (Target::X86_64LinuxGnu, ".fini_array", ".fini_array"),
    ] {
        let mut module = keel_ir::parse("func @register() {\nblock0:\n return\n}\n").unwrap();
        let section = SectionName::new(name).unwrap();
        module.data.push(DataObject {
            name: "registration".into(),
            local: false,
            literal: false,
            hidden: false,
            thread_local: false,
            weak_odr: false,
            weak: false,
            section: Some(section),
            retain: false,
            init: Some(DataInit {
                constant: true,
                align: 8,
                items: vec![DataItem::Ptr {
                    symbol: "register".into(),
                    addend: 0,
                }],
            }),
        });
        let object =
            flux_codegen::compile_object(&mut module, target, OptimizationTier::Full).unwrap();
        assert_eq!(module.data[0].section, Some(section));
        let name = emitted_name.as_bytes();
        assert!(object.windows(name.len()).any(|bytes| bytes == name));
    }
}
