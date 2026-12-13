//! `panic=unwind` must not cost a loop its optimizations: a call lands only
//! where a destructor has work to do.
use flux_codegen::{OptimizationTier, Target};
use flux_mir::PanicStrategy;
use keel_ir::{Function, InstData, Module};

const SOURCE: &str = r#"
unsafe extern "C" { fn record_flux_probe(value: u64); }
struct Guard(u64);
impl Drop for Guard { fn drop(&mut self) { unsafe { record_flux_probe(self.0); } } }

// Bounds checks and the iterator calls can panic, and nothing here owns a
// value with a destructor.
#[inline(never)]
pub fn sum_loop(values: &[u64], step: usize) -> u64 {
    let mut total = 0u64;
    for value in values.iter().filter(|value| **value % 3 != 0) {
        total = total.wrapping_add(*value);
    }
    let mut index = 0;
    while index < values.len() {
        total = total.wrapping_add(values[index]).wrapping_add(values[index / 2]);
        index += step;
    }
    total
}

#[inline(never)]
fn quiet(value: u64) -> u64 { value.wrapping_mul(3) ^ 5 }

// The guard has a destructor, and no call here can unwind.
#[inline(never)]
pub fn guarded_quiet(value: u64) -> u64 {
    let _guard = Guard(value);
    quiet(value)
}

// The guard's destructor must run when the bounds check fails.
#[inline(never)]
pub fn guarded_loud(values: &[u64], index: usize) -> u64 {
    let _guard = Guard(index as u64);
    sum_loop(values, index)
}

fn main() {
    let values = [1u64, 2, 3, 4];
    let total = sum_loop(&values, 1) ^ guarded_quiet(7) ^ guarded_loud(&values, 2);
    unsafe { record_flux_probe(total); }
}
"#;

fn lowered(strategy: PanicStrategy) -> Module {
    let (_, _, hir) = flux_hir::lower_text("unwind_optimized.rs", SOURCE);
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
    let typed = flux_mir::check_file(&hir);
    assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
    let mir = flux_mir::build_file_with_panic_strategy(&hir, &typed, strategy);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    let module = flux_codegen::lower_module(&hir, &typed, &mir).unwrap();
    keel_ir::verify_module(&module).unwrap_or_else(|e| panic!("{e:?}\n{module}"));
    module
}

fn optimized(strategy: PanicStrategy) -> Module {
    let mut module = lowered(strategy);
    flux_codegen::compile_object_with_panic_strategy(
        &mut module,
        Target::Aarch64AppleDarwin,
        OptimizationTier::Full,
        strategy,
    )
    .unwrap();
    module
}

fn function<'a>(module: &'a Module, name: &str) -> &'a Function {
    let segment = format!("{}{name}", name.len());
    let mut found = module
        .functions
        .iter()
        .filter(|function| function.name.contains(&segment));
    let function = found.next().unwrap_or_else(|| panic!("no `{name}`"));
    assert!(found.next().is_none(), "several functions named `{name}`");
    function
}

fn instructions(function: &Function) -> usize {
    function.layout_insts().count()
}

fn invokes(function: &Function) -> usize {
    function
        .layout_insts()
        .filter(|(_, inst)| matches!(function.inst_data(*inst), InstData::Invoke { .. }))
        .count()
}

/// The functions that `function` calls on a path that returns.
fn callees(function: &Function) -> Vec<&str> {
    function
        .layout_insts()
        .filter_map(|(_, inst)| match function.inst_data(inst) {
            InstData::Call { func, .. } | InstData::Invoke { func, .. } => {
                Some(function.callee(*func).name.as_str())
            }
            _ => None,
        })
        .filter(|name| !name.contains("panic"))
        .collect()
}

#[test]
fn calls_land_only_where_a_destructor_runs() {
    let module = lowered(PanicStrategy::Unwind);
    let sum = function(&module, "sum_loop");
    assert_eq!(invokes(sum), 0, "{sum}");
    assert!(sum.personality.is_none(), "{sum}");
    // One pad for the call, one for a destructor that panics while unwinding.
    let loud = function(&module, "guarded_loud");
    assert_eq!(invokes(loud), 2, "{loud}");
    assert!(loud.personality.is_some(), "{loud}");
}

#[test]
fn an_unwind_loop_is_optimized_like_an_abort_loop() {
    let unwind = optimized(PanicStrategy::Unwind);
    let abort = optimized(PanicStrategy::Abort);
    let sum = function(&unwind, "sum_loop");
    // Every iterator, closure and indexing call is inlined into the loop.
    assert_eq!(callees(sum), Vec::<&str>::new(), "{sum}");
    assert_eq!(invokes(sum), 0, "{sum}");
    assert!(sum.personality.is_none(), "{sum}");
    let reference = instructions(function(&abort, "sum_loop"));
    assert!(
        instructions(sum) <= reference + reference / 4,
        "{} instructions under unwind, {reference} under abort\n{sum}",
        instructions(sum)
    );
}

#[test]
fn a_call_that_cannot_unwind_needs_no_landing_pad() {
    let unwind = optimized(PanicStrategy::Unwind);
    let quiet = function(&unwind, "guarded_quiet");
    assert_eq!(invokes(quiet), 0, "{quiet}");
    assert!(quiet.personality.is_none(), "{quiet}");
    // A panic in `sum_loop` still runs the guard's destructor.
    let loud = function(&unwind, "guarded_loud");
    assert_eq!(invokes(loud), 1, "{loud}");
    assert!(loud.personality.is_some(), "{loud}");
}
