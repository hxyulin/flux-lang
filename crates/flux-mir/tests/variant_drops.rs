//! Which drops of an enum survive instantiation, by the variants that the
//! tests before them leave possible.
use flux_mir::{PanicStrategy, TerminatorKind};

const SOURCE: &str = r#"
struct Noisy(u32);
impl Drop for Noisy { fn drop(&mut self) {} }
enum Value { Nothing, Number(u32), Text(Noisy), Pair(Noisy, Noisy) }
fn peek() -> Result<Option<u8>, Noisy> { Ok(None) }
fn value() -> Value { Value::Nothing }
fn touch(_: &mut Value) {}
fn take(_: Value) {}
fn may_panic() {}

// Only `Ok`, whose value needs no drop, gets past the first `match`.
fn joined_arms() -> Result<Option<u8>, Noisy> {
    loop {
        match match peek() { Ok(byte) => byte, Err(error) => return Err(error) } {
            Some(b' ' | b'\n' | b'\t') => may_panic(),
            other => return Ok(other),
        }
    }
}
fn several_variants() -> u32 {
    let v = value();
    if let Value::Text(_) | Value::Pair(..) = v { loop {} }
    may_panic();
    match v { Value::Number(n) => n, _ => 0 }
}
// The first call unwinds before `v` is written, the second after a test.
fn before_and_after() { let v = value(); let Value::Number(_) = v else { loop {} }; may_panic(); }
fn moved_or_tested(give: bool) {
    let v = value();
    if give { take(v); } else if let Value::Nothing = v {} else { loop {} }
    may_panic();
}
fn assigned() { let v = Value::Number(1); may_panic(); match v { Value::Nothing => {} _ => {} } }

// These still have something to drop.
fn untested() { let _v = value(); may_panic(); }
fn other_variant() { let v = value(); if let Value::Nothing = v { return; } may_panic(); }
fn written_through_a_borrow() {
    let mut v = value();
    if let Value::Nothing = v { touch(&mut v); }  else { loop {} }
}
fn assigned_again() {
    let mut v = value();
    if let Value::Nothing = v { v = value(); } else { loop {} }
    may_panic();
}
fn changed_in_a_loop(again: bool) {
    let mut v = value();
    if let Value::Text(_) | Value::Pair(..) = v { loop {} }
    while again { v = value(); }
}
fn main() {}
"#;

/// The calls of `Drop::drop`, or of the glue that the drops of a type share, in
/// each function of [`SOURCE`], once expanded.
fn drop_calls(strategy: PanicStrategy) -> Vec<(String, usize)> {
    let (_, _, hir) = flux_hir::lower_text("variant_drops.rs", SOURCE);
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
    let typed = flux_mir::check_file(&hir);
    assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
    let functions = hir.items.functions.iter();
    functions
        .filter(|(id, function)| hir.is_program(*id) && function.owner.is_none())
        .map(|(id, function)| {
            let mut body = flux_mir::build_with_panic_strategy(&hir, &typed, id, strategy);
            assert!(body.init_errors.is_empty(), "{:?}", body.init_errors);
            flux_mir::mono::expand_drops(&hir.items, &typed.sigs, &mut body);
            let errors = flux_mir::validate::validate(&hir.items, &typed.sigs, &[], &body);
            assert!(errors.is_empty(), "{}: {errors:?}", function.name);
            let drops = body.blocks.values().filter(|block| {
                matches!(block.terminator.kind, TerminatorKind::Call { func, .. }
                    if matches!(hir.items.functions[func].name.as_str(), "drop" | "drop_in_place"))
            });
            (function.name.to_string(), drops.count())
        })
        .collect()
}

#[test]
fn drops_of_variants_that_a_test_ruled_out_are_removed() {
    for strategy in [PanicStrategy::Abort, PanicStrategy::Unwind] {
        let drops = drop_calls(strategy);
        let count = |name: &str| drops.iter().find(|(n, _)| n == name).unwrap().1;
        for name in [
            "joined_arms",
            "several_variants",
            "before_and_after",
            "moved_or_tested",
            "assigned",
        ] {
            assert_eq!(count(name), 0, "{name} under {strategy:?}");
        }
        for name in [
            "untested",
            "other_variant",
            "written_through_a_borrow",
            "assigned_again",
            "changed_in_a_loop",
        ] {
            assert_ne!(count(name), 0, "{name} under {strategy:?}");
        }
    }
}
