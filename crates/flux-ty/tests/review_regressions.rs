//! Focused regression tests for soundness, correctness, and scaling fixes in `flux-ty`.

fn check(source: &str) -> Vec<String> {
    let (_, _, hir) = flux_hir::lower_text("main.rs", source);
    let mut diagnostics: Vec<String> = hir.diagnostics.iter().map(|d| d.message.clone()).collect();
    let typed = flux_ty::check_file(&hir);
    diagnostics.extend(typed.diagnostics.iter().map(|d| d.message.clone()));
    diagnostics
}

#[test]
fn infinite_size_generic_wrapper_backtracking() {
    let errs = check(
        "struct B<T>(T);
         struct A { x: B<i32>, y: B<A> }
         fn main() {}",
    );
    assert!(
        errs.iter()
            .any(|e| e.contains("recursive type `A` has infinite size")),
        "expected E0072 for A {{ x: B<i32>, y: B<A> }}, got: {errs:?}"
    );

    let nested = check(
        "struct B<T>(T);
         struct A(B<B<A>>);
         fn main() {}",
    );
    assert!(
        nested
            .iter()
            .any(|e| e.contains("recursive type `A` has infinite size")),
        "expected E0072 for A(B<B<A>>), got: {nested:?}"
    );

    let ok = check(
        "struct B<T>(T);
         struct A { x: B<i32>, y: B<u32> }
         fn main() {}",
    );
    assert!(ok.is_empty(), "expected valid finite wrapper, got: {ok:?}");
}

#[test]
fn sized_obligation_waits_for_dst_tail_inference_var() {
    let errs = check(
        "struct Dst<T: ?Sized>(i32, T);
         fn require_sized<T: Sized>(_: &T) {}
         fn check_bad(x: &Dst<[u8]>) {
             let r;
             require_sized(r);
             r = x;
         }
         fn main() {}",
    );
    assert!(
        errs.iter()
            .any(|e| e.contains("Sized") || e.contains("size for values")),
        "expected Sized error once DST tail resolves to [u8], got: {errs:?}"
    );

    let ok = check(
        "struct Dst<T: ?Sized>(i32, T);
         fn require_sized<T: Sized>(_: &T) {}
         fn check_ok(x: &Dst<u8>) {
             let r;
             require_sized(r);
             r = x;
         }
         fn main() {}",
    );
    assert!(
        ok.is_empty(),
        "expected Dst<u8> to satisfy Sized, got: {ok:?}"
    );
}

#[test]
fn union_pattern_safety_and_field_rules() {
    // HIR currently rejects direct nominal union patterns, so test `flux-ty`'s
    // `Pat::Record` union checks directly by rewriting a record pattern's
    // `StructId` to the union's `StructId` and running `infer_body`.
    let infer_union_pat = |body_src: &str| -> Vec<String> {
        let source = format!(
            "struct S {{ a: u32, b: f32 }}
             union U {{ a: u32, b: f32 }}
             {body_src}
             fn main() {{}}"
        );
        let (_, _, mut hir) = flux_hir::lower_text("main.rs", &source);
        let (sigs, sig_diags) = flux_ty::signatures(&hir.items);
        assert!(sig_diags.is_empty(), "{sig_diags:?}");
        let union_id = hir
            .items
            .structs
            .iter()
            .find_map(|(id, s)| (s.name.as_str() == "U").then_some(id))
            .unwrap();
        let fn_id = hir
            .items
            .functions
            .iter()
            .find_map(|(id, f)| (f.name.as_str() == "f").then_some(id))
            .unwrap();
        let (mut body, source_map) =
            std::sync::Arc::into_inner(hir.bodies.remove(fn_id).unwrap()).unwrap();
        let pat_ids: Vec<_> = body.pats.iter().map(|(id, _)| id).collect();
        for id in pat_ids {
            if let flux_hir::Pat::Record { strukt, .. } = &mut body.pats[id] {
                *strukt = union_id;
            }
        }
        let result = flux_ty::infer_body(&hir.items, &sigs, fn_id, &body, &source_map);
        result.diagnostics.into_iter().map(|d| d.message).collect()
    };

    let safe_read = infer_union_pat("fn f(u: U) -> u32 { let S { a } = u; a }");
    assert!(
        safe_read
            .iter()
            .any(|e| e.contains("access to union field is unsafe")),
        "expected E0133 for safe union pattern binding, got: {safe_read:?}"
    );

    let wild = infer_union_pat("fn f(u: U) { let S { a: _ } = u; }");
    assert!(
        wild.is_empty(),
        "wildcard union field pattern should not require unsafe, got: {wild:?}"
    );

    let unsafe_read = infer_union_pat("fn f(u: U) -> u32 { unsafe { let S { a } = u; a } }");
    assert!(
        unsafe_read.is_empty(),
        "unsafe union single-field pattern should succeed, got: {unsafe_read:?}"
    );

    let rest = infer_union_pat("fn f(u: U) { unsafe { let S { .. } = u; } }");
    assert!(
        rest.iter()
            .any(|e| e.contains("union patterns") || e.contains("`..`")),
        "expected error for `..` in union pattern, got: {rest:?}"
    );

    let two = infer_union_pat("fn f(u: U) -> (u32, f32) { unsafe { let S { a, b } = u; (a, b) } }");
    assert!(
        two.iter()
            .any(|e| e.contains("union patterns should have exactly one field")),
        "expected error for two-field union pattern, got: {two:?}"
    );
}

#[test]
fn inline_const_block_unsafe_inheritance_matches_rustc() {
    let bad = check(
        "const unsafe fn danger() -> i32 { 1 }
         fn f() -> i32 {
             const { danger() }
         }
         fn main() {}",
    );
    assert!(
        bad.iter().any(|e| e.contains("unsafe")),
        "expected unsafe call error inside safe const block, got: {bad:?}"
    );

    let ok = check(
        "const unsafe fn danger() -> i32 { 1 }
         fn f() -> i32 {
             unsafe { const { danger() } }
         }
         fn main() {}",
    );
    assert!(
        ok.is_empty(),
        "const block inside unsafe block should inherit unsafety (matching rustc), got: {ok:?}"
    );
}

#[test]
fn private_generic_inherent_method_not_callable_externally() {
    let bad = check(
        "mod m {
             pub struct S<T>(pub T);
             impl S<u32> { pub fn f() -> u32 { 1 } }
             impl S<i32> { fn f() -> i32 { 2 } }
         }
         fn main() { let _ = m::S::<i32>::f(); }",
    );
    assert!(
        bad.iter().any(|e| e.contains("private")),
        "expected privacy error calling private generic inherent fn, got: {bad:?}"
    );

    let ok = check(
        "mod m {
             pub struct S<T>(pub T);
             impl S<u32> { pub fn f() -> u32 { 1 } }
             impl S<i32> { fn f() -> i32 { 2 } }
         }
         fn main() { let _ = m::S::<u32>::f(); }",
    );
    assert!(
        ok.is_empty(),
        "calling public generic inherent fn should succeed, got: {ok:?}"
    );
}

#[test]
fn structural_unsizing_rejects_unused_const_generic_transmute() {
    let bad_array = check(
        "struct Tagged<const N: usize, T: ?Sized>(T);
         fn bad(x: &Tagged<1, [u8; 4]>) -> &Tagged<2, [u8]> { x }
         fn main() {}",
    );
    assert!(
        !bad_array.is_empty(),
        "expected error unsizing &Tagged<1, [u8; 4]> to &Tagged<2, [u8]>"
    );

    let ok_array = check(
        "struct Tagged<const N: usize, T: ?Sized>(T);
         fn ok(x: &Tagged<1, [u8; 4]>) -> &Tagged<1, [u8]> { x }
         fn main() {}",
    );
    assert!(
        ok_array.is_empty(),
        "unsizing &Tagged<1, [u8; 4]> to &Tagged<1, [u8]> should succeed, got: {ok_array:?}"
    );

    let bad_obj = check(
        "trait Tr {}
         impl Tr for u8 {}
         struct Tagged<const N: usize, T: ?Sized>(T);
         fn bad(x: &Tagged<1, u8>) -> &Tagged<2, dyn Tr> { x }
         fn main() {}",
    );
    assert!(
        !bad_obj.is_empty(),
        "expected error unsizing &Tagged<1, u8> to &Tagged<2, dyn Tr>"
    );

    let ok_obj = check(
        "trait Tr {}
         impl Tr for u8 {}
         struct Tagged<const N: usize, T: ?Sized>(T);
         fn ok(x: &Tagged<1, u8>) -> &Tagged<1, dyn Tr> { x }
         fn main() {}",
    );
    assert!(
        ok_obj.is_empty(),
        "unsizing &Tagged<1, u8> to &Tagged<1, dyn Tr> should succeed, got: {ok_obj:?}"
    );
}

#[test]
fn dyn_supertrait_same_name_associated_types() {
    let ok = check(
        "trait A { type T; }
         trait B { type T; }
         trait C: A<T = i32> + B<T = u8> {}
         fn upcast_a(x: &dyn C) -> &dyn A<T = i32> { x }
         fn upcast_b(x: &dyn C) -> &dyn B<T = u8> { x }
         fn main() {}",
    );
    assert!(
        ok.is_empty(),
        "upcasting dyn C with distinct supertrait associated types should succeed, got: {ok:?}"
    );

    let bad = check(
        "trait A { type T; }
         trait B { type T; }
         trait C: A<T = i32> + B<T = u8> {}
         fn bad_upcast_b(x: &dyn C) -> &dyn B<T = i32> { x }
         fn main() {}",
    );
    assert!(
        !bad.is_empty(),
        "upcasting dyn C to dyn B<T = i32> must fail when B::T = u8"
    );
}

#[test]
fn orphan_rule_rejects_uncovered_projection_before_local() {
    let bad = check(
        "trait Tr { type Assoc; }
         struct Local<T>(T);
         impl<T: Tr> core::cmp::PartialEq<Local<T>> for T::Assoc {
             fn eq(&self, _: &Local<T>) -> bool { false }
         }
         fn main() {}",
    );
    assert!(
        bad.iter()
            .any(|e| e.contains("covered by another type") || e.contains("only traits defined")),
        "expected orphan error for uncovered projection before local type, got: {bad:?}"
    );
}

#[test]
fn impl_param_constrain_checks_gat_family_args() {
    let bad = check(
        "trait Fam { type Item<X>; }
         trait Marker<Y> {}
         struct S;
         impl<U, V> Marker<V> for S where S: Fam<Item<U> = V> {}
         fn main() {}",
    );
    assert!(
        bad.iter().any(|e| e.contains("is not constrained")),
        "expected unconstrained parameter error when GAT family arg is unconstrained, got: {bad:?}"
    );
}

#[test]
fn const_param_in_pattern_rejected_and_not_exhaustive() {
    let bad_usize = check(
        "fn f<const N: usize>(x: usize) {
             match x { N => {} }
         }
         fn main() {}",
    );
    assert!(
        bad_usize
            .iter()
            .any(|e| e.contains("constant parameters cannot be referenced in patterns")),
        "expected E0158 for const param in usize pattern, got: {bad_usize:?}"
    );

    let bad_bool = check(
        "fn g<const B: bool>(x: bool) {
             match x { B => {} }
         }
         fn main() {}",
    );
    assert!(
        bad_bool
            .iter()
            .any(|e| e.contains("constant parameters cannot be referenced in patterns")),
        "expected E0158 for const param in bool pattern, got: {bad_bool:?}"
    );
}

#[test]
fn move_closure_packed_field_and_alias_copy() {
    let packed = check(
        "#[repr(packed)]
         struct P { a: i32, b: i32 }
         fn f(p: P) -> i32 {
             let c = move || p.a;
             c()
         }
         fn main() {}",
    );
    assert!(
        packed.is_empty(),
        "move closure reading packed field should succeed, got: {packed:?}"
    );

    let alias_copy = check(
        "trait Tr { type Out; }
         fn f<T: Tr<Out = i32>>(x: T::Out) -> (i32, i32) {
             let c = move || x;
             (c(), c())
         }
         fn main() {}",
    );
    assert!(
        alias_copy.is_empty(),
        "closure capturing Copy associated type via env_projections should be Fn, got: {alias_copy:?}"
    );
}

#[test]
fn const_calling_const_fn_returning_opaque() {
    let ok = check(
        "trait Marker {}
         impl Marker for i32 {}
         const fn make() -> impl Marker + Copy { 42 }
         const C: () = {
             let x = make();
             let _ = (x, x);
         };
         fn main() { let _ = C; }",
    );
    assert!(
        ok.is_empty(),
        "const calling const fn returning impl Trait should succeed, got: {ok:?}"
    );
}

#[test]
fn try_normalize_checks_impl_predicates_in_body() {
    let bad = check(
        "trait Marker {}
         trait Tr { type Out; }
         struct W<T>(T);
         impl<T: Marker> Tr for W<T> { type Out = T; }
         struct NoMarker;
         fn f() {
             let _: <W<NoMarker> as Tr>::Out = loop {};
         }
         fn main() {}",
    );
    assert!(
        bad.iter()
            .any(|e| e.contains("NoMarker: Marker") || e.contains("W<NoMarker>: Tr")),
        "expected unmet impl predicate error when normalizing in body, got: {bad:?}"
    );
}

#[test]
fn recursive_adt_auto_trait_coinductive_cycle_check() {
    let ok = check(
        "struct Node { next: Option<Box<Node>> }
         fn req_send<T: Send>() {}
         fn main() { req_send::<Node>(); }",
    );
    assert!(
        ok.is_empty(),
        "recursive Node with Box<Node> should be Send, got: {ok:?}"
    );

    let bad = check(
        "struct BadNode { next: Option<Box<BadNode>>, ptr: *const u8 }
         fn req_send<T: Send>() {}
         fn main() { req_send::<BadNode>(); }",
    );
    assert!(
        bad.iter().any(|e| e.contains("Send")),
        "recursive BadNode with *const u8 must not be Send, got: {bad:?}"
    );
}

#[test]
fn multi_column_non_exhaustive_witness_generation_is_capped() {
    let errs = check(
        "enum E { A, B, C, D }
         fn f(x: (E, E, E, E, E, E, E, E, E, E, E, E, E, E, E, E)) {
             match x {
                 (E::A, E::A, E::A, E::A, E::A, E::A, E::A, E::A,
                  E::A, E::A, E::A, E::A, E::A, E::A, E::A, E::A) => {}
             }
         }
         fn main() {}",
    );
    assert!(
        errs.iter().any(|e| e.contains("non-exhaustive patterns")),
        "expected non-exhaustive diagnostic quickly without exponential blowup, got: {errs:?}"
    );
}
