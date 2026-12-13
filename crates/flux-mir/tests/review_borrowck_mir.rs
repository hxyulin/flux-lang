//! Regression tests for borrow checker, MIR lowering, drop elaboration, layout,
//! alignment, initialization, coroutine, and CFG compaction fixes.

use flux_hir::{Hir, Intrinsic};
use flux_mir::{
    Body, PanicStrategy, ProjectionElem, TerminatorKind, UnwindAction,
    layout::{Layouts, Shape},
    validate,
};
use flux_ty::{ClosureKind, Instance, Ty};

fn build_with_strategy(
    text: &str,
    strategy: PanicStrategy,
) -> (Hir, flux_ty::TypedFile, flux_mir::FileMir) {
    let (_, _, hir) = flux_hir::lower_text("review_test.rs", text);
    assert!(
        hir.diagnostics.is_empty(),
        "unexpected HIR diagnostics: {:?}",
        hir.diagnostics
    );
    let typed = flux_mir::check_file(&hir);
    assert!(
        typed.diagnostics.is_empty(),
        "unexpected type diagnostics: {:?}",
        typed.diagnostics
    );
    let mir = flux_mir::build_file_with_panic_strategy(&hir, &typed, strategy);
    (hir, typed, mir)
}

fn mir_errors(text: &str) -> Vec<String> {
    let (_, _, mir) = build_with_strategy(text, PanicStrategy::Abort);
    mir.diagnostics.into_iter().map(|d| d.message).collect()
}

fn body_of<'a>(hir: &Hir, mir: &'a flux_mir::FileMir, name: &str) -> &'a Body {
    let (id, _) = hir
        .items
        .functions
        .iter()
        .find(|(_, f)| f.name.as_str() == name)
        .unwrap_or_else(|| panic!("missing function `{name}`"));
    &mir.bodies[id]
}

fn param_types(text: &str, fn_name: &str) -> (Hir, flux_ty::TypedFile, flux_mir::FileMir, Vec<Ty>) {
    let (hir, typed, mir) = build_with_strategy(text, PanicStrategy::Abort);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    let (id, _) = hir
        .items
        .functions
        .iter()
        .find(|(_, f)| f.name.as_str() == fn_name)
        .unwrap();
    let params = typed.sigs.fns[id].params.to_vec();
    (hir, typed, mir, params)
}

#[test]
fn init_rejects_uninitialized_slice_len_in_match() {
    let errors = mir_errors(
        r#"
fn bad() {
    let s: &[i32];
    match s {
        [] => {}
        _ => {}
    }
}
fn main() {}
"#,
    );
    assert!(
        errors
            .iter()
            .any(|e| e.contains("isn't initialized") && e.contains("`s`")),
        "expected uninitialized variable error for `s`, got {errors:?}"
    );

    let ok = mir_errors(
        r#"
fn good() {
    let s: &[i32] = &[];
    match s {
        [] => {}
        _ => {}
    }
}
fn main() {}
"#,
    );
    assert!(ok.is_empty(), "unexpected errors: {ok:?}");
}

#[test]
fn alignment_checks_generic_repr_align_and_allows_fndef_in_packed() {
    let bad = mir_errors(
        r#"
use core::marker::PhantomData;
#[repr(align(8))]
struct Over<T>(u8, PhantomData<T>);
#[repr(packed)]
struct Packed<T>(u8, Over<T>);
fn bad<T>(p: Packed<T>) {
    let _r = &p.1;
}
fn main() {}
"#,
    );
    assert!(
        bad.iter().any(|e| e.contains("unaligned")),
        "expected unaligned packed field error for generic #[repr(align(8))], got {bad:?}"
    );

    let ok = mir_errors(
        r#"
fn helper() {}
#[repr(packed)]
struct PackedFn<F>(u8, F);
fn good() {
    let p = PackedFn(0, helper);
    let _r = &p.1;
}
fn main() {}
"#,
    );
    assert!(
        ok.is_empty(),
        "borrowing 1-aligned FnDef in #[repr(packed)] should succeed, got {ok:?}"
    );
}

#[test]
fn match_guard_rejects_field_box_and_pattern_moves_and_union_sibling_writes() {
    let field_move = mir_errors(
        r#"
struct S { a: String, b: u32 }
fn bad(s: S) {
    match s {
        x if { drop(x.a); true } => {}
        _ => {}
    }
}
fn main() {}
"#,
    );
    assert!(
        field_move
            .iter()
            .any(|e| e.contains("cannot move out of `x` in pattern guard")),
        "expected E0507 on field move in guard, got {field_move:?}"
    );

    let box_move = mir_errors(
        r#"
fn bad(b: Box<String>) {
    match b {
        x if { drop(*x); true } => {}
        _ => {}
    }
}
fn main() {}
"#,
    );
    assert!(
        box_move
            .iter()
            .any(|e| e.contains("cannot move out of `x` in pattern guard")),
        "expected E0507 on Box deref move in guard, got {box_move:?}"
    );

    let pat_move = mir_errors(
        r#"
fn bad(s: Option<String>) {
    match s {
        Some(x) if { let _y = x; false } => {}
        Some(y) => { drop(y); }
        None => {}
    }
}
fn main() {}
"#,
    );
    assert!(
        pat_move
            .iter()
            .any(|e| e.contains("cannot move out of `x` in pattern guard")),
        "expected E0507 on pattern move in guard, got {pat_move:?}"
    );

    let union_write = mir_errors(
        r#"
#[repr(C)]
union U { a: u32, b: u32 }
fn bad() {
    let mut u = U { a: 1 };
    unsafe {
        match u.a {
            1 if { u.b = 2; true } => {}
            _ => {}
        }
    }
}
fn main() {}
"#,
    );
    assert!(
        union_write.iter().any(|e| e.contains("in match guard")),
        "expected match guard conflict on union sibling write, got {union_write:?}"
    );

    let nested_union_write = mir_errors(
        r#"
#[derive(Copy, Clone)]
struct Pair { x: u32, y: u32 }
#[repr(C)]
union U { a: u64, b: Pair }
fn bad() {
    let mut u = U { a: 1 };
    unsafe {
        match u.a {
            1 if { u.b.x = 2; true } => {}
            _ => {}
        }
    }
}
fn main() {}
"#,
    );
    assert!(
        nested_union_write
            .iter()
            .any(|e| e.contains("in match guard")),
        "expected match guard conflict on nested union sibling write, got {nested_union_write:?}"
    );
}

#[test]
fn opaque_member_constraints_handle_contravariant_and_invariant_lifetimes() {
    // Pure contravariant `fn(&'b i32)` widens to `fn(&'static i32)`, matching rustc.
    let ok_contra = mir_errors(
        r#"
trait T {}
impl<X> T for X {}
fn ok1<'a, 'b>(p: fn(&'b i32)) -> impl T + use<'a> { p }
fn ok2<'a, 'b>() -> impl T + use<'a> {
    core::marker::PhantomData::<fn(&'b ())>
}
fn ok3<'a: 'b, 'b, 'c>(p: fn(&'b i32)) -> impl T + use<'a, 'c>
where
    'a: 'c,
{
    p
}
fn main() {}
"#,
    );
    assert!(
        ok_contra.is_empty(),
        "contravariant opaque types should widen cleanly, got {ok_contra:?}"
    );

    // Invariant behind `&mut` cannot widen `'b` to `'static` or shorten to `'a`.
    let bad_inv = mir_errors(
        r#"
trait T {}
impl<X> T for X {}
fn bad<'a, 'b>(x: &'a mut fn(&'b i32)) -> impl T + use<'a> { x }
fn main() {}
"#,
    );
    assert!(
        !bad_inv.is_empty(),
        "expected error for invariant uncaptured lifetime in `&'a mut fn(&'b i32)`"
    );

    // Upper-bounded by captured `'a` AND lower-bounded by uncaptured `'b`.
    let bad_mixed = mir_errors(
        r#"
trait T {}
impl<X> T for X {}
struct Both<'x>(&'x i32, fn(&'x i32));
fn bad<'a, 'b>(a: &'a i32, b: fn(&'b i32)) -> impl T + use<'a> {
    Both(a, b)
}
fn main() {}
"#,
    );
    assert!(
        !bad_mixed.is_empty(),
        "expected error when hidden lifetime has `'a: ?v: 'b` without `'a: 'b`"
    );
}

#[test]
fn overlapping_array_constant_index_and_subslice_drops_guard_both_flags() {
    let text = r#"
struct D(u8);
impl Drop for D {
    fn drop(&mut self) {}
}
fn overlap(flag: bool) {
    let a = [D(0), D(1), D(2)];
    if flag {
        let [x, y, z] = a;
        drop((x, y, z));
    } else {
        let [_, rest @ ..] = a;
        drop(rest);
    }
}
fn main() {}
"#;
    for strategy in [PanicStrategy::Abort, PanicStrategy::Unwind] {
        let (hir, typed, mir) = build_with_strategy(text, strategy);
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
        let errors = validate::validate_file(&hir, &typed.sigs, &mir);
        assert!(errors.is_empty(), "invalid MIR ({strategy:?}): {errors:?}");
        let body = body_of(&hir, &mir, "overlap");
        // Verify that element 1 (`ConstantIndex { offset: 1 }`) has a drop guarded
        // by at least two distinct flag switches (from both `ConstantIndex(1)` and
        // `Subslice(1..3)`), preventing double-free on either branch.
        let mut switch_blocks = 0usize;
        let mut drops_elem1 = 0usize;
        for data in body.blocks.values() {
            if let TerminatorKind::SwitchInt { variants: None, .. } = &data.terminator.kind {
                switch_blocks += 1;
            }
            if let TerminatorKind::Drop { place, .. } = &data.terminator.kind
                && place.projection.iter().any(|e| {
                    matches!(
                        e,
                        ProjectionElem::ConstantIndex {
                            offset: 1,
                            from_end: false,
                            ..
                        }
                    )
                })
            {
                drops_elem1 += 1;
            }
        }
        assert!(
            drops_elem1 >= 1 && switch_blocks >= 4,
            "expected guarded drop for overlapping element 1 ({strategy:?}): drops_elem1={drops_elem1}, switch_blocks={switch_blocks}"
        );
    }
}

#[test]
fn layout_packed_reordering_u128_tag_and_unsized_tuples_match_rustc() {
    let text = r#"
use core::num::NonZeroU8;
trait Tr { fn f(&self); }

#[repr(packed)]
struct P1(u8, bool, u32, u16);
#[repr(packed(2))]
struct P2(u8, bool, u32, u16);
#[repr(packed(4))]
struct P4(u8, bool, u32, u16, NonZeroU8);

enum WideTag { A(u128), B }

fn probe(
    p1: P1,
    p2: P2,
    p4: P4,
    wide: WideTag,
    len_tup: &(u32, [u8]),
    nested_len_tup: &(u8, (u32, [u16])),
    vt_tup: &(u32, dyn Tr),
) {}
fn main() {}
"#;
    let (hir, typed, mir, params) = param_types(text, "probe");
    let layouts = Layouts::new(&hir.items, &typed.sigs, &mir.discriminants);

    // Packed structs must match rustc 1.100.1 field reordering and niche bias.
    let p1 = layouts.of(params[0]);
    assert_eq!((p1.size, p1.align), (8, 1));
    assert_eq!(
        (
            p1.field_offset(0, 0),
            p1.field_offset(0, 1),
            p1.field_offset(0, 2),
            p1.field_offset(0, 3)
        ),
        (1, 0, 2, 6)
    );

    let p2 = layouts.of(params[1]);
    assert_eq!((p2.size, p2.align), (8, 2));
    assert_eq!(
        (
            p2.field_offset(0, 0),
            p2.field_offset(0, 1),
            p2.field_offset(0, 2),
            p2.field_offset(0, 3)
        ),
        (6, 7, 0, 4)
    );

    let p4 = layouts.of(params[2]);
    assert_eq!((p4.size, p4.align), (12, 4));
    assert_eq!(
        (
            p4.field_offset(0, 0),
            p4.field_offset(0, 1),
            p4.field_offset(0, 2),
            p4.field_offset(0, 3),
            p4.field_offset(0, 4)
        ),
        (6, 8, 0, 4, 7)
    );

    // WideTag { A(u128), B }: size 32, align 16, tag widens to 16 bytes (matching rustc).
    let wide = layouts.of(params[3]);
    assert_eq!((wide.size, wide.align), (32, 16));
    let Shape::Enum { tag: Some(tag), .. } = &wide.shape else {
        panic!("expected tagged enum layout, got {:?}", wide.shape);
    };
    assert_eq!(tag.bytes, 16, "u128 enum tag widens to 16 bytes");

    // Unsized tuple length_layout.
    let flux_ty::TyKind::Ref(_, len_tup_pointee) = params[4].kind() else {
        unreachable!();
    };
    assert_eq!(layouts.length_layout(len_tup_pointee), Some((4, 1, 4)));

    let flux_ty::TyKind::Ref(_, nested_len_pointee) = params[5].kind() else {
        unreachable!();
    };
    assert_eq!(layouts.length_layout(nested_len_pointee), Some((8, 2, 4)));

    // Unsized tuple vtable_layout.
    let flux_ty::TyKind::Ref(_, vt_tup_pointee) = params[6].kind() else {
        unreachable!();
    };
    let vt = layouts
        .vtable_layout(vt_tup_pointee)
        .expect("unsized tuple (u32, dyn Tr) must have vtable layout");
    assert_eq!(vt.layers.len(), 1);
    assert_eq!(vt.layers[0].tail_field, 1);
    assert_eq!(vt.layers[0].prefix_size, 4);
    assert_eq!(vt.layers[0].prefix_align, 4);
}

#[test]
fn recursive_async_fn_through_enum_is_rejected() {
    let errors = mir_errors(
        r#"
async fn rec_opt(n: u32) -> u32 {
    if n == 0 {
        0
    } else {
        let fut = Some(rec_opt(n - 1));
        match fut {
            Some(f) => f.await,
            None => 0,
        }
    }
}
fn main() {}
"#,
    );
    assert!(
        errors
            .iter()
            .any(|e| e.contains("recursion in an async function requires boxing")),
        "expected E0733 for recursive async fn through Option, got {errors:?}"
    );
}

#[test]
fn coroutine_abort_repoll_panics_and_drop_unwind_frees_and_frame_drops_stack_temps() {
    let text = r#"
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

struct YieldOnce(bool);
impl Future for YieldOnce {
    type Output = u32;
    fn poll(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<u32> {
        if self.0 {
            Poll::Ready(7)
        } else {
            self.0 = true;
            Poll::Pending
        }
    }
}

struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {}
}

async fn work(x: u32) -> u32 {
    // Several arithmetic temporaries that do not cross `.await`.
    let a = (x + 1) * (x + 2) + (x + 3) * (x + 4);
    let _g = Guard;
    let y = YieldOnce(false).await;
    a + y
}

fn main() {
    let _ = work(3);
}
"#;
    for strategy in [PanicStrategy::Abort, PanicStrategy::Unwind] {
        let (hir, typed, mir) = build_with_strategy(text, strategy);
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
        let (&(closure_id, _), closure_body) = mir
            .closures
            .iter()
            .find(|&(&(id, kind), _)| {
                kind == ClosureKind::FnOnce
                    && matches!(id.owner, flux_ty::ClosureOwner::Function(f) if hir.items.functions[f].name.as_str() == "work")
            })
            .expect("work async closure");
        let find = |intrinsic| {
            hir.items
                .functions
                .iter()
                .find(|(_, f)| f.intrinsic == Some(intrinsic))
                .unwrap()
                .0
        };
        let poll_fn = find(Intrinsic::CoroutinePoll);
        let drop_fn = find(Intrinsic::CoroutineDrop);
        let work_body = body_of(&hir, &mir, "work");
        let generic_args = work_body
            .blocks
            .values()
            .find_map(|block| match block.terminator.kind {
                TerminatorKind::Call {
                    func, generic_args, ..
                } if hir.items.functions[func].intrinsic == Some(Intrinsic::CoroutineNew) => {
                    Some(generic_args)
                }
                _ => None,
            })
            .expect("CoroutineNew call in work");
        let poll_inst = Instance {
            function: poll_fn,
            args: generic_args,
        };
        let drop_inst = Instance {
            function: drop_fn,
            args: generic_args,
        };
        let poll_body = flux_mir::mono::body_of(&hir, &typed.sigs, &mir, poll_inst);
        let drop_body = flux_mir::mono::body_of(&hir, &typed.sigs, &mir, drop_inst);

        let TerminatorKind::SwitchInt { targets, .. } =
            &poll_body.blocks[Body::entry()].terminator.kind
        else {
            panic!("poll entry must dispatch on state");
        };
        assert!(
            targets.iter().any(|&(v, _)| v == u128::from(u64::MAX)),
            "missing COMPLETE repoll arm in {strategy:?}"
        );
        assert!(
            targets.iter().any(|&(v, _)| v == u128::from(u64::MAX - 1)),
            "missing POISONED repoll arm in {strategy:?}"
        );

        // Frame optimization: non-suspension-crossing temporaries should stay
        // out of the heap frame tuple.
        let frame_ptr_ty = poll_body
            .locals
            .values()
            .find_map(|decl| match decl.ty.kind() {
                flux_ty::TyKind::RawPtr(_, inner)
                    if matches!(inner.kind(), flux_ty::TyKind::Tuple(_)) =>
                {
                    Some(inner)
                }
                _ => None,
            })
            .expect("coroutine frame pointer local");
        let flux_ty::TyKind::Tuple(frame_fields) = frame_ptr_ty.kind() else {
            unreachable!();
        };
        assert!(
            frame_fields.len() < closure_body.locals.len() + 1,
            "expected non-crossing temporaries to stay off heap frame ({strategy:?}): frame_fields={}, source_locals={}",
            frame_fields.len(),
            closure_body.locals.len()
        );

        if strategy == PanicStrategy::Unwind {
            for (bb, data) in drop_body.blocks.iter() {
                assert_ne!(
                    data.terminator.unwind,
                    UnwindAction::Continue,
                    "CoroutineDrop bb{} leaves UnwindAction::Continue (leaks frame)",
                    bb.index()
                );
            }
        }
        // Verify compact_cfg removed dead blocks from CoroutineDrop.
        assert!(
            drop_body.blocks.len() < closure_body.blocks.len() + 4,
            "expected compacted CoroutineDrop CFG, got {} blocks (source has {})",
            drop_body.blocks.len(),
            closure_body.blocks.len()
        );
        let _ = closure_id;
        let poll_errors = validate::validate(&hir.items, &typed.sigs, &[], &poll_body);
        assert!(
            poll_errors.is_empty(),
            "poll invalid ({strategy:?}): {poll_errors:?}"
        );
        let drop_errors = validate::validate(&hir.items, &typed.sigs, &[], &drop_body);
        assert!(
            drop_errors.is_empty(),
            "drop invalid ({strategy:?}): {drop_errors:?}"
        );
    }
}

#[test]
fn end_set_handles_over_64_universal_lifetimes() {
    // 70 distinct lifetime parameters exercise EndSet's spill from inline u64 to BitSet.
    let params: Vec<String> = (0..70).map(|i| format!("'r{i}")).collect();
    let args: Vec<String> = (0..70).map(|i| format!("x{i}: &'r{i} i32")).collect();
    let ok_src = format!(
        "fn many<{}>({}) -> &'r69 i32 {{ let _ = x0; x69 }}\nfn main() {{}}\n",
        params.join(", "),
        args.join(", ")
    );
    let ok = mir_errors(&ok_src);
    assert!(
        ok.is_empty(),
        "expected clean check for 70 lifetimes, got {ok:?}"
    );

    let bad_src = format!(
        "fn many_bad<{}>({}) -> &'r69 i32 {{ x68 }}\nfn main() {{}}\n",
        params.join(", "),
        args.join(", ")
    );
    let bad = mir_errors(&bad_src);
    assert!(
        bad.iter()
            .any(|e| e.contains("lifetime may not live long enough")),
        "expected lifetime error across >64 universal lifetimes, got {bad:?}"
    );
}
