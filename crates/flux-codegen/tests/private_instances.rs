//! Private instance names remain unique and repeatable within a module.

#[test]
fn repeated_lowering_preserves_private_instance_names_and_references() {
    let source = include_str!("../../../tests/run/private_instance_names.rs");
    let (_, _, hir) = flux_hir::lower_text("main.rs", source);
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
    let typed = flux_mir::check_file(&hir);
    assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
    let mir = flux_mir::build_file(&hir, &typed);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    let first = flux_codegen::lower_module(&hir, &typed, &mir).unwrap();
    let second = flux_codegen::lower_module(&hir, &typed, &mir).unwrap();
    assert_eq!(first.to_string(), second.to_string());
    let mut names = std::collections::HashSet::new();
    for function in &first.functions {
        assert!(names.insert(&function.name), "duplicate {}", function.name);
    }
    keel_ir::verify_module(&first).unwrap();
}

/// An optimized program is cached by the content of its units. The instances
/// over a closure must not take new names when an expression before it moves
/// it.
#[test]
fn a_new_statement_renames_no_instance_over_a_later_closure() {
    let names = |statement: &str| {
        let source = format!(
            "fn apply<F: Fn(i32) -> i32>(f: F) -> i32 {{ f(20) }}\n\
             fn main() {{ {statement} let n = 1; assert_eq!(apply(|x| x + n) + apply(|x| x * n), 41); }}\n"
        );
        let (_, _, hir) = flux_hir::lower_text("main.rs", &source);
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let typed = flux_mir::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let mir = flux_mir::build_file(&hir, &typed);
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
        let program = flux_codegen::lower_program(
            &hir,
            &typed,
            &mir,
            &[(hir.items.main_crate(), [1; 32])],
            flux_codegen::ObjectOptimization::Tier(flux_codegen::OptimizationTier::Full),
            None,
            None,
        )
        .unwrap();
        let mut names: Vec<String> = (program.module.functions.iter())
            .map(|function| function.name.clone())
            .filter(|name| name.contains("apply"))
            .collect();
        names.sort();
        names
    };
    let before = names("");
    assert_eq!(before.len(), 2);
    assert_ne!(before[0], before[1]);
    assert_eq!(before, names("let mut a = 1; a += 1; assert_eq!(a, 2);"));
}
