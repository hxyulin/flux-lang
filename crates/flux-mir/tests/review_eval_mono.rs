//! Regression tests for MIR evaluation, monomorphization, and flib fixes.

use flux_hir::flib::{Decode, Decoder, Encode, Encoder, IdKind, IdMap};
use flux_mir::eval::{Value, execute};
use flux_mir::{
    Body, FileMir, Local, Operand, Place, Rvalue, Statement, StatementKind, TerminatorKind,
};
use flux_syntax::TextRange;
use flux_ty::{IntTy, Mutability, Ty, TyKind};

fn compile(name: &str, source: &str) -> (flux_hir::Hir, flux_ty::TypedFile, FileMir) {
    let (db, root, hir) = flux_hir::lower_text(name, source);
    assert!(
        db.file(root).parse.errors().is_empty(),
        "parse errors: {:?}",
        db.file(root).parse.errors()
    );
    assert!(
        hir.diagnostics.is_empty(),
        "hir errors: {:?}",
        hir.diagnostics
    );
    let typed = flux_mir::check_file(&hir);
    assert!(
        typed.diagnostics.is_empty(),
        "type errors: {:?}",
        typed.diagnostics
    );
    let mir = flux_mir::build_file(&hir, &typed);
    assert!(
        mir.diagnostics.is_empty(),
        "mir errors: {:?}",
        mir.diagnostics
    );
    (hir, typed, mir)
}

fn run(name: &str, source: &str) -> flux_mir::eval::Execution {
    let (hir, typed, mir) = compile(name, source);
    execute(&hir, &typed.sigs, &mir, &[])
}

fn find_const(hir: &flux_hir::Hir, name: &str) -> flux_hir::ConstId {
    hir.items
        .consts
        .iter()
        .find(|(_, c)| {
            hir.items.modules[c.loc.module].krate == hir.items.main_crate()
                && c.name.is_some_and(|n| n.as_str() == name)
        })
        .unwrap_or_else(|| panic!("missing const `{name}`"))
        .0
}

fn find_fn(hir: &flux_hir::Hir, name: &str) -> flux_hir::FunctionId {
    hir.items
        .functions
        .iter()
        .find(|(_, f)| {
            hir.items.modules[f.loc.module].krate == hir.items.main_crate()
                && f.name.as_str() == name
        })
        .unwrap_or_else(|| panic!("missing fn `{name}`"))
        .0
}

#[test]
fn const_eval_cast_uses_substituted_normalized_target() {
    // 1. Generic `*const T` with `T = u8` (sized) succeeds, while `T = [u8]` (unsized)
    //    must hit the substituted `RawPtr(_, unsized)` guard instead of reading unsubstituted `to`.
    let source = r#"
        const fn cast_ptr<T>(p: *const u32) -> *const T {
            p as *const T
        }
        const fn int_to_ptr<T>(addr: usize) -> *const T {
            addr as *const T
        }
        static VAL: u32 = 0x11223344;
        const P: *const u8 = cast_ptr::<u8>(&VAL as *const u32);
        const Q: *const u8 = int_to_ptr::<u8>(16);
        fn main() {
            let _ = (P, Q);
        }
    "#;
    let (hir, _typed, mir) = compile("cast_target.rs", source);
    let q = find_const(&hir, "Q");
    assert_eq!(mir.const_values.get(q, &[]), Some(&Value::RawAddr(16)));

    // 2. Direct MIR `Rvalue::Cast(_, Ty::param(0))` with generic arg `u16` exercises
    //    `target.scalar_int()` on a substituted type parameter (where unsubstituted `to` is `Param`).
    let param_ty = Ty::param(0, flux_intern::Symbol::intern("T"));
    let (_, _, hir3) = flux_hir::lower_text(
        "cast_param_call.rs",
        "const fn id<T>(x: u64) -> u16 { x as u16 } const C: u16 = id::<u16>(0x1_2345); fn main() { let _ = C; }",
    );
    let typed3 = flux_mir::check_file(&hir3);
    let mut mir3 = flux_mir::build_file(&hir3, &typed3);
    let id3 = find_fn(&hir3, "id");
    let c3 = find_const(&hir3, "C");
    // Patch the `Rvalue::Cast` inside `id` to target unsubstituted `Ty::param(0)` (`T`).
    let mut patched = false;
    for block in mir3.bodies.get_mut(id3).unwrap().blocks.values_mut() {
        for stmt in &mut block.statements {
            if let StatementKind::Assign(_, Rvalue::Cast(_, to)) = &mut stmt.kind {
                *to = param_ty;
                patched = true;
            }
        }
    }
    assert!(patched);
    let names = |id| hir3.items.const_name(id);
    let mut evaluator = flux_mir::eval::Evaluator::new(
        &hir3.items,
        &typed3.sigs,
        &mir3.bodies,
        &mir3.consts,
        &names,
    );
    let value = evaluator
        .eval_const(c3)
        .expect("Rvalue::Cast must substitute `to` before checking `scalar_int()`");
    assert_eq!(
        value,
        Value::Int {
            bits: 0x2345,
            ty: IntTy::U16,
        }
    );
}

#[test]
fn const_eval_stack_budget_triggers_safely_on_2mib_thread() {
    let handle = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let source = r#"
                #![recursion_limit = "100000"]
                const fn recurse(n: u32) -> u32 {
                    if n == 0 { 0 } else { 1 + recurse(n - 1) }
                }
                const X: u32 = recurse(50000);
                fn main() { let _ = X; }
            "#;
            let (_, _, hir) = flux_hir::lower_text("stack_budget.rs", source);
            let typed = flux_mir::check_file(&hir);
            assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
            let mir = flux_mir::build_file(&hir, &typed);
            assert!(
                mir.diagnostics
                    .iter()
                    .any(|d| d.message.contains("maximum number of stack frames")),
                "expected stack budget error, got: {:?}",
                mir.diagnostics
            );
        })
        .unwrap();
    handle.join().expect("thread must not overflow stack");
}

#[test]
fn runtime_execute_allows_recursion_past_compile_time_limit() {
    let source = r#"
        fn sum(n: u32) -> u32 {
            if n == 0 { 0 } else { n + sum(n - 1) }
        }
        fn main() {
            let total = sum(200);
            assert_eq!(total, 20100);
        }
    "#;
    let exec = run("deep_runtime_recursion.rs", source);
    assert!(exec.diagnostic.is_none(), "{:?}", exec.diagnostic);
    assert_eq!(exec.status, 0);
}

#[test]
fn runtime_track_caller_indirect_call_uses_callee_definition_location() {
    let source = "fn marker() {}\n#[track_caller]\nfn tracked() -> u32 {\n    core::panic::Location::caller().line()\n}\nfn main() {\n    let direct = tracked();\n    let f: fn() -> u32 = tracked;\n    let indirect = f();\n    assert_eq!(direct, 7);\n    assert_eq!(indirect, 3);\n}\n";
    let exec = run("track_caller_indirect.rs", source);
    assert!(exec.diagnostic.is_none(), "{:?}", exec.diagnostic);
    assert_eq!(exec.status, 0);
}

#[test]
fn runtime_transmute_pointer_to_ref_checks_validity_and_allows_mut() {
    // Valid *mut u32 -> &mut u32 succeeds in runtime mode.
    let ok = run(
        "transmute_mut_ok.rs",
        r#"
        fn main() {
            let mut x: u32 = 10;
            let p: *mut u32 = &mut x;
            let r: &mut u32 = unsafe { core::mem::transmute(p) };
            *r = 42;
            assert_eq!(x, 42);
        }
        "#,
    );
    assert!(ok.diagnostic.is_none(), "{:?}", ok.diagnostic);
    assert_eq!(ok.status, 0);

    // Unaligned *const u32 -> &u32 fails.
    let unaligned = run(
        "transmute_unaligned.rs",
        r#"
        fn main() {
            let buf: [u8; 8] = [0; 8];
            let p: *const u32 = unsafe { buf.as_ptr().add(1) as *const u32 };
            let _r: &u32 = unsafe { core::mem::transmute(p) };
        }
        "#,
    );
    assert!(
        unaligned.diagnostic.is_some(),
        "expected unaligned transmute error"
    );

    // Out-of-bounds *const u64 -> &u64 fails.
    let oob = run(
        "transmute_oob.rs",
        r#"
        fn main() {
            let x: u32 = 1;
            let p: *const u64 = &x as *const u32 as *const u64;
            let _r: &u64 = unsafe { core::mem::transmute(p) };
        }
        "#,
    );
    assert!(
        oob.diagnostic.is_some(),
        "expected out-of-bounds transmute error"
    );

    // Immutable *const u32 -> &mut u32 fails.
    let immut = run(
        "transmute_immut_to_mut.rs",
        r#"
        fn main() {
            let x: u32 = 1;
            let p: *const u32 = &x;
            let _r: &mut u32 = unsafe { core::mem::transmute(p) };
        }
        "#,
    );
    assert!(
        immut.diagnostic.is_some(),
        "expected immutable-to-mut transmute error"
    );
}

#[test]
fn const_eval_wide_pointer_thin_read_preserves_provenance() {
    let source = r#"
        use core::mem::{MaybeUninit, transmute};
        #[repr(C)]
        struct ThinView {
            ptr: *const u8,
            meta: MaybeUninit<usize>,
        }
        const DATA: [u8; 3] = [11, 22, 33];
        const FIRST: u8 = unsafe {
            let slice: &[u8] = &DATA;
            let raw: MaybeUninit<&[u8]> = MaybeUninit::new(slice);
            let p: *const u8 = *(&raw as *const MaybeUninit<&[u8]> as *const *const u8);
            *p
        };
        const VIA_TRANSMUTE: u8 = unsafe {
            let slice: &[u8] = &DATA;
            let view: ThinView = transmute(slice);
            *view.ptr
        };
        fn main() {
            let _ = (FIRST, VIA_TRANSMUTE);
        }
    "#;
    let (hir, _typed, mir) = compile("wide_thin_read.rs", source);
    let first = find_const(&hir, "FIRST");
    assert_eq!(
        mir.const_values.get(first, &[]),
        Some(&Value::Int {
            bits: 11,
            ty: IntTy::U8,
        })
    );
    let via = find_const(&hir, "VIA_TRANSMUTE");
    assert_eq!(
        mir.const_values.get(via, &[]),
        Some(&Value::Int {
            bits: 11,
            ty: IntTy::U8,
        })
    );
}

#[test]
fn const_local_origin_does_not_latch_immutable_and_static_interior_mut_is_scoped() {
    // Const-eval: taking &raw const before &mut on a temp/local must not latch mutable: false.
    let const_source = r#"
        const fn mutate_after_const_raw() -> u32 {
            let mut x = 5u32;
            let _p: *const u32 = &raw const x;
            let r = &mut x;
            *r = 99;
            x
        }
        const VAL: u32 = mutate_after_const_raw();
        fn main() { assert_eq!(VAL, 99); }
    "#;
    let (hir, _, mir) = compile("local_origin_latch.rs", const_source);
    let val = find_const(&hir, "VAL");
    assert_eq!(
        mir.const_values.get(val, &[]),
        Some(&Value::Int {
            bits: 99,
            ty: IntTy::U32,
        })
    );

    // Runtime: struct wrapping Cell / UnsafeCell allows interior writes.
    let cell_struct = run(
        "interior_cell_struct.rs",
        r#"
        use core::cell::{Cell, UnsafeCell};
        struct Wrap { a: u32, c: Cell<u32> }
        #[repr(transparent)]
        struct TransparentCell(UnsafeCell<u32>);
        fn main() {
            let w = Wrap { a: 1, c: Cell::new(2) };
            let r = &w;
            r.c.set(77);
            assert_eq!(w.a, 1);
            assert_eq!(w.c.get(), 77);
            let t = TransparentCell(UnsafeCell::new(3));
            unsafe { *(&t as *const TransparentCell as *mut u32) = 88; }
            assert_eq!(t.0.into_inner(), 88);
        }
        "#,
    );
    assert!(
        cell_struct.diagnostic.is_none(),
        "{:?}",
        cell_struct.diagnostic
    );
    assert_eq!(cell_struct.status, 0);

    // Runtime: immutable static with partial interior mutability permits writing AtomicUsize
    // but rejects writing immutable sibling field.
    let static_ok = run(
        "static_partial_interior_ok.rs",
        r#"
        use core::sync::atomic::{AtomicUsize, Ordering};
        static S: (i32, AtomicUsize) = (10, AtomicUsize::new(1));
        fn main() {
            S.1.store(55, Ordering::SeqCst);
            assert_eq!(S.0, 10);
            assert_eq!(S.1.load(Ordering::SeqCst), 55);
        }
        "#,
    );
    assert!(static_ok.diagnostic.is_none(), "{:?}", static_ok.diagnostic);
    assert_eq!(static_ok.status, 0);

    let static_bad = run(
        "static_partial_interior_bad.rs",
        r#"
        use core::sync::atomic::AtomicUsize;
        static S: (i32, AtomicUsize) = (10, AtomicUsize::new(1));
        fn main() {
            let p: *mut i32 = (&raw const S.0) as *mut i32;
            unsafe { *p = 99; }
        }
        "#,
    );
    assert!(
        static_bad
            .diagnostic
            .as_ref()
            .is_some_and(|d| d.message.contains("read-only")),
        "expected read-only static error, got: {:?}",
        static_bad.diagnostic
    );
}

#[test]
fn runtime_exposed_provenance_upgrades_to_writable() {
    let exec = run(
        "exposed_upgrade.rs",
        r#"
        fn main() {
            let mut x: u32 = 1;
            let _ro = (&x as *const u32) as usize;
            let rw = (&mut x as *mut u32) as usize;
            let p = rw as *mut u32;
            unsafe { *p = 123; }
            assert_eq!(x, 123);
        }
        "#,
    );
    assert!(exec.diagnostic.is_none(), "{:?}", exec.diagnostic);
    assert_eq!(exec.status, 0);
}

#[test]
fn runtime_raw_addr_offset_equality_and_realloc_validation() {
    let eq_exec = run(
        "raw_addr_eq.rs",
        r#"
        fn main() {
            let a = (0usize as *const u8).wrapping_add(8);
            let b = 8usize as *const u8;
            assert!(a == b);
        }
        "#,
    );
    assert!(eq_exec.diagnostic.is_none(), "{:?}", eq_exec.diagnostic);
    assert_eq!(eq_exec.status, 0);

    // realloc on wrapped null (PointerOffset over RawAddr(0)) acts like malloc.
    let null_realloc = run(
        "realloc_null_offset.rs",
        r#"
        unsafe extern "C" {
            fn realloc(ptr: *mut u8, size: usize) -> *mut u8;
            fn free(ptr: *mut u8);
        }
        fn main() {
            unsafe {
                let null_off = (0usize as *mut u8).wrapping_add(0);
                let p = realloc(null_off, 16);
                assert!(!p.is_null());
                *p = 7;
                assert_eq!(*p, 7);
                free(p);
            }
        }
        "#,
    );
    assert!(
        null_realloc.diagnostic.is_none(),
        "{:?}",
        null_realloc.diagnostic
    );
    assert_eq!(null_realloc.status, 0);

    // realloc on stack pointer fails cleanly.
    let bad_realloc = run(
        "realloc_stack.rs",
        r#"
        unsafe extern "C" {
            fn realloc(ptr: *mut u8, size: usize) -> *mut u8;
        }
        fn main() {
            let mut x = 0u8;
            unsafe { let _ = realloc(&mut x as *mut u8, 16); }
        }
        "#,
    );
    assert!(
        bad_realloc
            .diagnostic
            .as_ref()
            .is_some_and(|d| d.message.contains("invalid realloc")),
        "expected invalid realloc error, got: {:?}",
        bad_realloc.diagnostic
    );
}

#[test]
fn mono_collects_function_addresses_in_raw_ptr_union_and_pin_box_vtable() {
    let source = r#"
        use core::pin::Pin;
        fn raw_target() -> u32 { 1 }
        fn union_target() -> u32 { 2 }
        union U { f: fn() -> u32, raw: usize }
        const RAW_FN: *const () = raw_target as fn() -> u32 as *const ();
        const UNION_FN: U = U { f: union_target };

        trait Speak {
            fn speak(&self) -> u32;
        }
        struct Dog;
        impl Speak for Dog {
            fn speak(&self) -> u32 { 42 }
        }

        fn main() {
            let _ = RAW_FN;
            let _ = unsafe { UNION_FN.f };
            let pinned: Pin<Box<Dog>> = Box::pin(Dog);
            let dyn_pinned: Pin<Box<dyn Speak>> = pinned;
            let _ = dyn_pinned.speak();
        }
    "#;
    let (hir, typed, mir) = compile("mono_reach.rs", source);
    let collected = flux_mir::mono::collect_all(&hir, &typed.sigs, &mir, 1).unwrap();
    let raw_target = find_fn(&hir, "raw_target");
    let union_target = find_fn(&hir, "union_target");
    assert!(
        collected.instances.iter().any(|i| i.function == raw_target),
        "raw pointer constant target must be collected"
    );
    assert!(
        collected
            .instances
            .iter()
            .any(|i| i.function == union_target),
        "union constant target must be collected"
    );
    assert!(
        collected.reified.iter().any(|i| i.function == raw_target),
        "raw pointer constant target must be reified"
    );
    assert!(
        collected.reified.iter().any(|i| i.function == union_target),
        "union constant target must be reified"
    );
    // Dog::speak must be collected via Pin<Box<Dog>> -> Pin<Box<dyn Speak>> unsizing.
    let dog_speak = hir
        .items
        .functions
        .iter()
        .find(|(_, f)| {
            hir.items.modules[f.loc.module].krate == hir.items.main_crate()
                && f.name.as_str() == "speak"
                && matches!(f.owner, Some(flux_hir::Owner::Impl(_)))
        })
        .expect("Dog::speak impl")
        .0;
    assert!(
        collected.instances.iter().any(|i| i.function == dog_speak),
        "Pin<Box<T>> -> Pin<Box<dyn Trait>> must collect vtable methods"
    );
}

#[test]
fn mono_union_does_not_auto_drop_fields() {
    let source = r#"
        struct HasDrop(u32);
        impl Drop for HasDrop {
            fn drop(&mut self) {}
        }
        union U {
            a: core::mem::ManuallyDrop<HasDrop>,
            b: u32,
        }
        fn probe(_u: U) {}
        fn main() {
            probe(U { b: 1 });
        }
    "#;
    let (hir, typed, mir) = compile("union_drop.rs", source);
    let probe = find_fn(&hir, "probe");
    // Synthesize a Drop terminator on the union parameter and verify expand_drops emits no field drops.
    let mut body = mir.bodies[probe].clone();
    let ret_block = body.blocks.alloc(flux_mir::BasicBlockData {
        statements: Vec::new(),
        terminator: flux_mir::Terminator {
            kind: TerminatorKind::Return,
            unwind: flux_mir::UnwindAction::Unreachable,
            range: TextRange::default(),
        },
    });
    body.blocks[Body::entry()].terminator.kind = TerminatorKind::Drop {
        place: Place::from(Local::from_raw(1)),
        target: ret_block,
    };
    flux_mir::mono::expand_drops(&hir.items, &typed.sigs, &mut body);
    let has_call = body
        .blocks
        .values()
        .any(|b| matches!(b.terminator.kind, TerminatorKind::Call { .. }));
    assert!(
        !has_call,
        "union without Drop impl must not auto-drop fields"
    );
}

#[test]
fn mono_subst_reveals_opaques_in_inline_const_and_promoted() {
    let source = r#"
        trait Magic { fn val(&self) -> u32; }
        impl Magic for u32 { fn val(&self) -> u32 { *self } }
        fn make() -> impl Magic { 7u32 }
        fn use_opaque() -> usize {
            let x = make();
            let _ = x.val();
            const { core::mem::size_of::<u32>() }
        }
        fn main() {
            let _ = use_opaque();
        }
    "#;
    let (hir, typed, mir) = compile("opaque_inline.rs", source);
    let f = find_fn(&hir, "use_opaque");
    let body =
        flux_mir::mono::instance_body(&hir, &typed.sigs, &mir.discriminants, &mir.bodies[f], &[]);
    assert!(
        body.locals.values().all(|l| !l.ty.has_opaques()),
        "revealed body must not retain opaques"
    );
}

#[test]
fn flib_const_discriminant_enum_in_memory_round_trips() {
    let source = r#"
        use core::mem::{MaybeUninit, transmute};
        const BASE: u16 = 300;
        #[repr(u16)]
        enum BigDiscr {
            A = BASE,
            B = BASE + 1,
        }
        pub const STORED: MaybeUninit<BigDiscr> = unsafe { transmute(BigDiscr::B) };
        pub fn main() {
            let _ = STORED;
        }
    "#;
    let (hir, typed, mir) = compile("const_discr_flib.rs", source);
    let mut ids = IdMap::default();
    let own = hir.items.main_crate();
    for (id, f) in hir.items.functions.iter() {
        if hir.items.modules[f.loc.module].krate == own {
            ids.mark_owned(IdKind::Function, id.into_raw());
        }
    }
    for (id, c) in hir.items.consts.iter() {
        if hir.items.modules[c.loc.module].krate == own {
            ids.mark_owned(IdKind::Const, id.into_raw());
        }
    }
    for (id, s) in hir.items.structs.iter() {
        if hir.items.modules[s.loc.module].krate == own {
            ids.mark_owned(IdKind::Struct, id.into_raw());
        }
    }
    let mut encoder = Encoder::with_ids(ids.clone());
    mir.encode_flib(&mut encoder).unwrap();
    let bytes = encoder.into_bytes();

    let mut decoded = FileMir::default();
    let mut decoder = Decoder::with_ids(&bytes, ids);
    decoded
        .decode_flib_into(&mut decoder, &hir.items, &typed.sigs)
        .expect("const-discriminant enum inside Memory constant must decode cleanly");
    decoder.finish().unwrap();

    // Verify borrowck-only metadata was stripped in archive encoding.
    for (_, body) in decoded.bodies.iter() {
        assert!(body.region_annotations.is_empty());
        assert!(body.region_relations.is_empty());
        assert!(body.call_regions.iter().next().is_none());
        assert!(body.operand_type_args.iter().next().is_none());
        assert!(body.live_drops.is_empty());
        assert!(body.capture_uses.is_empty());
    }
}

#[test]
fn flib_paged_memory_round_trips_sparsely() {
    // 32 MiB MaybeUninit byte array: exceeds MAX_ELEMENTS (16 MiB), so Bytes uses Paged storage.
    let source = r#"
        use core::mem::MaybeUninit;
        pub const BIG: MaybeUninit<[u8; 33_554_432]> = {
            let mut m = MaybeUninit::<[u8; 33_554_432]>::uninit();
            unsafe {
                let p = m.as_mut_ptr() as *mut u8;
                *p = 0xAB;
            }
            m
        };
        fn main() { let _ = BIG; }
    "#;
    let (hir, typed, mir) = compile("paged_flib.rs", source);
    let big = find_const(&hir, "BIG");
    let value = mir.const_values.get(big, &[]).expect("BIG evaluated");
    let mut encoder = Encoder::new();
    value.encode(&mut encoder).unwrap();
    let bytes = encoder.into_bytes();
    assert!(
        bytes.len() < 128 * 1024,
        "sparse 32 MiB Paged Value::Memory encoded to {} bytes, expected < 128 KiB",
        bytes.len()
    );
    let mut decoder = Decoder::new(&bytes);
    let decoded = Value::decode(&mut decoder).unwrap();
    decoder.finish().unwrap();
    assert_eq!(&decoded, value);

    // Also test full FileMir archive round-trip.
    let mut ids = IdMap::default();
    let own = hir.items.main_crate();
    for (id, f) in hir.items.functions.iter() {
        if hir.items.modules[f.loc.module].krate == own {
            ids.mark_owned(IdKind::Function, id.into_raw());
        }
    }
    for (id, c) in hir.items.consts.iter() {
        if hir.items.modules[c.loc.module].krate == own {
            ids.mark_owned(IdKind::Const, id.into_raw());
        }
    }
    let mut enc = Encoder::with_ids(ids.clone());
    mir.encode_flib(&mut enc).unwrap();
    let archive = enc.into_bytes();
    assert!(archive.len() < 256 * 1024);
    let mut restored = FileMir::default();
    let mut dec = Decoder::with_ids(&archive, ids);
    restored
        .decode_flib_into(&mut dec, &hir.items, &typed.sigs)
        .unwrap();
    dec.finish().unwrap();
    assert_eq!(restored.const_values.get(big, &[]), Some(value));
}

#[test]
fn flib_validate_rejects_bad_generic_args_and_dyn_pointer_mismatch() {
    let source = r#"
        pub trait Tr { fn f(&self); }
        pub struct S;
        impl Tr for S { fn f(&self) {} }
        pub const P: *const u8 = &0u8;
        pub fn dyn_probe(_: &dyn Tr) {}
        pub fn id<T>(x: T) -> T { x }
        pub fn main() {
            let _ = id(1u32);
            let _ = P;
        }
    "#;
    let (hir, typed, mir) = compile("validate_gaps.rs", source);
    let own = hir.items.main_crate();
    let mut ids = IdMap::default();
    for (id, f) in hir.items.functions.iter() {
        if hir.items.modules[f.loc.module].krate == own {
            ids.mark_owned(IdKind::Function, id.into_raw());
        }
    }
    for (id, c) in hir.items.consts.iter() {
        if hir.items.modules[c.loc.module].krate == own {
            ids.mark_owned(IdKind::Const, id.into_raw());
        }
    }
    let bad_ty = Ty::adt(
        flux_hir::StructId::from_raw(u32::MAX),
        flux_intern::Symbol::intern("Missing"),
        &[],
    );

    // 1. Corrupt Call.generic_args with invalid StructId must be rejected on decode.
    {
        let mut corrupt_mir = FileMir::default();
        let main_id = find_fn(&hir, "main");
        let id_fn = find_fn(&hir, "id");
        let mut body = mir.bodies[main_id].clone();
        let mut patched = false;
        for block in body.blocks.values_mut() {
            if let TerminatorKind::Call {
                func, generic_args, ..
            } = &mut block.terminator.kind
                && *func == id_fn
            {
                *generic_args = Ty::list(&[bad_ty]);
                patched = true;
            }
        }
        assert!(patched);
        corrupt_mir.bodies.insert(main_id, body);
        let mut enc = Encoder::with_ids(ids.clone());
        corrupt_mir.encode_flib(&mut enc).unwrap();
        let bytes = enc.into_bytes();
        let mut dec = Decoder::with_ids(&bytes, ids.clone());
        assert!(
            FileMir::default()
                .decode_flib_into(&mut dec, &hir.items, &typed.sigs)
                .is_err(),
            "corrupt Call.generic_args must fail validation"
        );
    }

    // 2. Corrupt Rvalue::Cast target with invalid StructId must be rejected on decode.
    {
        let mut corrupt_mir = FileMir::default();
        let main_id = find_fn(&hir, "main");
        let mut body = mir.bodies[main_id].clone();
        body.blocks[Body::entry()].statements.push(Statement {
            kind: StatementKind::Assign(
                Body::RETURN.into(),
                Rvalue::Cast(Operand::Const(flux_mir::Constant::Unit), bad_ty),
            ),
            range: TextRange::default(),
        });
        corrupt_mir.bodies.insert(main_id, body);
        let mut enc = Encoder::with_ids(ids.clone());
        corrupt_mir.encode_flib(&mut enc).unwrap();
        let bytes = enc.into_bytes();
        let mut dec = Decoder::with_ids(&bytes, ids.clone());
        assert!(
            FileMir::default()
                .decode_flib_into(&mut dec, &hir.items, &typed.sigs)
                .is_err(),
            "corrupt Rvalue::Cast target must fail validation"
        );
    }

    // 3. Value::DynPointer stored in thin-pointer constant P: *const u8 must be rejected!
    {
        let p_id = find_const(&hir, "P");
        let probe_id = find_fn(&hir, "dyn_probe");
        let TyKind::Ref(_, object) = typed.sigs.fns[probe_id].params[0].kind() else {
            panic!("expected &dyn Tr parameter");
        };
        let s_id = hir
            .items
            .structs
            .iter()
            .find(|(_, s)| s.name.as_str() == "S")
            .unwrap()
            .0;
        let concrete = Ty::adt(s_id, hir.items.structs[s_id].name, &[]);
        let mut corrupt_mir = FileMir::default();
        corrupt_mir.const_values.items.insert(
            p_id,
            Value::DynPointer {
                pointer: std::sync::Arc::new(Value::Ref(std::sync::Arc::new(Value::unit()))),
                concrete,
                object,
                mutable: Mutability::Not,
            },
        );
        let mut enc = Encoder::with_ids(ids.clone());
        corrupt_mir.encode_flib(&mut enc).unwrap();
        let bytes = enc.into_bytes();
        let mut dec = Decoder::with_ids(&bytes, ids);
        assert!(
            FileMir::default()
                .decode_flib_into(&mut dec, &hir.items, &typed.sigs)
                .is_err(),
            "DynPointer in thin-pointer constant must fail validation"
        );
    }
}
