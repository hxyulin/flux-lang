//! An exhaustive match tests all of its cases but those of one arm.

#[test]
fn the_arm_with_the_most_cases_needs_no_test() {
    let source = r#"
        enum Shape { Dot, Line, Arc, Box, Star, Ring }
        #[inline(never)]
        fn sides(shape: &Shape) -> u8 {
            match shape {
                Shape::Line => 1,
                Shape::Dot | Shape::Arc | Shape::Star | Shape::Ring => 0,
                Shape::Box => 4,
            }
        }
        fn main() {
            let shapes = [Shape::Dot, Shape::Line, Shape::Arc, Shape::Box, Shape::Star, Shape::Ring];
            for shape in &shapes {
                println!("{}", sides(shape));
            }
        }
    "#;
    let (_, _, hir) = flux_hir::lower_text("main.rs", source);
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
    let typed = flux_mir::check_file(&hir);
    assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
    let mir = flux_mir::build_file(&hir, &typed);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    let module = flux_codegen::lower_module(&hir, &typed, &mir).unwrap();
    let sides = (module.functions.iter())
        .find(|f| f.name.contains("sides"))
        .expect("the function");
    let tested: Vec<_> = sides
        .layout_insts()
        .filter_map(|(_, inst)| match sides.inst_data(inst) {
            keel_ir::InstData::Switch { cases, .. } => Some(cases.to_vec()),
            _ => None,
        })
        .collect();
    // `Line` and `Box`, by their places in the declaration.
    assert_eq!(tested, [[1, 3]], "{sides}");
}
