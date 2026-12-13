//! Regression tests for HIR lowering, macro expansion, name resolution, and metadata fixes.

use flux_hir::flib::{
    CrateIndices, Decoder, Encode, Encoder, IdMap, Positions, read_items, write_items,
};
use flux_hir::{CrateId, Expr, Hir, ItemTree, Literal, Pat, SourceDb, lower_text};
use flux_intern::Symbol;
use flux_syntax::{Edition, TextRange};
use rustc_hash::FxHashMap;

fn lower_single(source: &str) -> Hir {
    lower_text("test.rs", source).2
}

fn find_fn(hir: &Hir, name: &str) -> flux_hir::FunctionId {
    hir.items
        .functions
        .iter()
        .find(|(_, f)| {
            f.name.as_str() == name
                && hir.items.modules[f.loc.module].krate == hir.items.main_crate()
        })
        .map(|(id, _)| id)
        .expect("function exists")
}

#[test]
fn destructuring_assignment_handles_paren_underscore_and_unit_structs() {
    let hir = lower_single(
        "
        struct Unit;
        enum Single { One }
        fn f() {
            let mut x = 0;
            let mut y = 0;
            (_) = 1;
            ((_)) = 2;
            Unit = Unit;
            (Unit, x) = (Unit, 3);
            Single::One = Single::One;
            (Single::One, y) = (Single::One, 4);
            let _ = (x, y);
        }
        ",
    );
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
    let f = find_fn(&hir, "f");
    let body = &hir.bodies[f].0;
    let unit_pats = body
        .pats
        .iter()
        .filter(|(_, p)| matches!(p, Pat::Unit(..)))
        .count();
    assert_eq!(
        unit_pats, 4,
        "expected 4 Pat::Unit patterns in destructuring assignments"
    );
}

#[test]
fn macro_pat_and_paren_pat_preserve_definition_edition() {
    let mut db = SourceDb::new();
    let dep = db.add_with_edition(
        "dep.rs",
        "#[macro_export] macro_rules! make_pat { ($x:ident) => { ($x) }; }",
        Edition::E2021,
    );
    let dep_hir = flux_hir::lower(&mut db, dep, Symbol::intern("dep"));
    assert!(dep_hir.diagnostics.is_empty(), "{:?}", dep_hir.diagnostics);
    let dep_crate = dep_hir.items.main_crate();

    let main = db.add_with_edition(
        "main.rs",
        "fn f(x: i32) { let dep::make_pat!(a) = x; let _ = a; }",
        Edition::E2024,
    );
    let main_hir = flux_hir::lower_source_on(
        &mut db,
        dep_hir.items,
        main,
        Symbol::intern("main"),
        vec![(Symbol::intern("dep"), dep_crate)],
    );
    assert!(
        main_hir.diagnostics.is_empty(),
        "{:?}",
        main_hir.diagnostics
    );
    let f = find_fn(&main_hir, "f");
    let (body, map) = &main_hir.bodies[f];
    let a_pat = body
        .pats
        .iter()
        .find(|(_, p)| {
            matches!(p, Pat::Bind { binding, .. } if body.bindings[*binding].name.as_str() == "a")
        })
        .map(|(id, _)| id)
        .expect("binding `a` pattern");
    assert_eq!(
        map.pat_editions.get(a_pat).copied(),
        Some(Edition::E2024),
        "call-site ident token keeps its own edition, while macro tokens keep macro edition"
    );

    let dep2 = db.add_with_edition(
        "dep2.rs",
        "#[macro_export] macro_rules! bind_x { () => { (x) }; }",
        Edition::E2021,
    );
    let dep2_hir = flux_hir::lower(&mut db, dep2, Symbol::intern("dep2"));
    let dep2_crate = dep2_hir.items.main_crate();
    let main2 = db.add_with_edition(
        "main2.rs",
        "fn f(v: i32) { let dep2::bind_x!() = v; }",
        Edition::E2024,
    );
    let main2_hir = flux_hir::lower_source_on(
        &mut db,
        dep2_hir.items,
        main2,
        Symbol::intern("main2"),
        vec![(Symbol::intern("dep2"), dep2_crate)],
    );
    assert!(
        main2_hir.diagnostics.is_empty(),
        "{:?}",
        main2_hir.diagnostics
    );
    let f2 = find_fn(&main2_hir, "f");
    let (body2, map2) = &main2_hir.bodies[f2];
    let x_pat = body2
        .pats
        .iter()
        .find(|(_, p)| {
            matches!(p, Pat::Bind { binding, .. } if body2.bindings[*binding].name.as_str() == "x")
        })
        .map(|(id, _)| id)
        .expect("macro-defined binding `x`");
    assert_eq!(
        map2.pat_editions.get(x_pat).copied(),
        Some(Edition::E2021),
        "macro-defined pattern wrapped in ParenPat must preserve E2021 edition"
    );
}

#[test]
fn or_pattern_does_not_clobber_mutability_and_drains_slice_rest_alt_mode() {
    let hir = lower_single(
        "
        fn f(x: i32) {
            match x {
                mut a | ref mut a => { let _ = a; }
            }
        }
        fn g(s: &[i32]) {
            match s {
                [a @ ..] | [ref a @ ..] => { let _ = a; }
            }
        }
        ",
    );
    assert!(
        hir.diagnostics.iter().any(|d| d
            .message
            .contains("bound inconsistently across alternatives")),
        "expected inconsistent or-pattern binding error: {:?}",
        hir.diagnostics
    );
    let f = find_fn(&hir, "f");
    let (body_f, _) = &hir.bodies[f];
    let a = body_f
        .bindings
        .iter()
        .find(|(_, b)| b.name.as_str() == "a")
        .map(|(_, b)| b)
        .expect("binding a");
    assert!(
        a.mutable,
        "second alternative `ref mut a` must not clobber first alternative `mut a` mutability"
    );

    let g = find_fn(&hir, "g");
    let (body_g, _) = &hir.bodies[g];
    let slice_has_alt_by_ref = body_g
        .pats
        .iter()
        .any(|(id, p)| matches!(p, Pat::Slice { .. }) && body_g.alt_by_ref.get(id).is_some());
    assert!(
        !slice_has_alt_by_ref,
        "alt_mode must be drained onto the rest@.. binding pat, not leaked onto Pat::Slice"
    );
    let bind_has_alt_by_ref = body_g.pats.iter().any(|(id, p)| {
        matches!(p, Pat::Bind { sub: Some(_), .. }) && body_g.alt_by_ref.get(id).is_some()
    });
    assert!(
        bind_has_alt_by_ref,
        "expected alt_by_ref recorded on the `ref a @ ..` binding pattern"
    );
}

#[test]
fn va_start_without_core_reports_diagnostic_instead_of_panicking() {
    let mut db = SourceDb::empty();
    let file = db.add(
        "no_core.rs",
        "unsafe extern \"C\" fn variadic(_: i32, mut ap: ...) {}",
    );
    let items = ItemTree::new(&mut db, file, Symbol::intern("no_core"), false);
    let func = items
        .functions
        .iter()
        .next()
        .map(|(id, _)| id)
        .expect("variadic function collected");
    let lowered = flux_hir::lower_body(db.file(file).parse.tree(), &items, func);
    assert!(
        lowered
            .diagnostics
            .iter()
            .any(|d| d.message.contains("va_start")),
        "expected missing va_start diagnostic, got {:?}",
        lowered.diagnostics
    );
}

#[test]
fn local_inner_macros_does_not_prefix_macro_rules_definition() {
    let hir = lower_single(
        "
        #[macro_export(local_inner_macros)]
        macro_rules! def_helper {
            () => {
                macro_rules! helper {
                    () => { 42 };
                }
            };
        }
        fn f() -> i32 {
            def_helper!();
            helper!()
        }
        ",
    );
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
}

#[test]
fn nostd_and_shadowed_core_or_alloc_do_not_leak_builtin_macros() {
    let nostd_alloc = lower_single(
        "
        #![no_std]
        fn f() {
            let _ = alloc::vec![1, 2];
        }
        ",
    );
    assert!(
        !nostd_alloc.diagnostics.is_empty(),
        "expected error when using alloc::vec! in #![no_std] without extern crate alloc"
    );

    let shadowed_core = lower_single(
        "
        mod core {}
        fn f() {
            core::assert!(true);
        }
        ",
    );
    assert!(
        !shadowed_core.diagnostics.is_empty(),
        "expected error when local `mod core` shadows `core::assert!`"
    );

    let shadowed_alloc = lower_single(
        "
        extern crate alloc;
        mod alloc {}
        fn f() {
            let _ = alloc::vec![1];
        }
        ",
    );
    assert!(
        !shadowed_alloc.diagnostics.is_empty(),
        "expected error when local `mod alloc` shadows `alloc::vec!`"
    );
}

#[test]
fn eager_expansion_sees_local_macros_and_compile_error_and_concat_floats() {
    let hir = lower_single(
        "
        fn f() -> (&'static str, &'static str) {
            macro_rules! word { () => { \"hello\" }; }
            let a = concat!(word!(), \" world\");
            let b = concat!(1_000.5_f64, \",\", 1.0_f32, \",\", 1_0.5_0e+1_0f64, \",\", 1_f32);
            (a, b)
        }
        ",
    );
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
    let f = find_fn(&hir, "f");
    let body = &hir.bodies[f].0;
    let strings: Vec<&str> = body
        .exprs
        .iter()
        .filter_map(|(_, expr)| match expr {
            Expr::Literal(Literal::Str(s)) => Some(s.as_ref()),
            _ => None,
        })
        .collect();
    assert!(
        strings.contains(&"hello world"),
        "expected eager concat!(local_macro!()), got {strings:?}"
    );
    assert!(
        strings.contains(&"1000.5,1.0,10.50e+10,1"),
        "expected cleaned float concat! output, got {strings:?}"
    );

    let ce = lower_single("compile_error!(concat!(\"boom\", \"!\"));");
    assert!(
        ce.diagnostics.iter().any(|d| d.message == "boom!"),
        "expected eager compile_error! message `boom!`, got {:?}",
        ce.diagnostics
    );
}

#[test]
fn per_namespace_undetermined_and_failed_import_first_ns_and_enum_glob_ns() {
    // 1. Multi-pass import where Types resolves before Values, with a competing glob in Values.
    let hir = lower_single(
        "
        mod src_type { pub struct Foo { pub x: i32 } }
        mod src_val { pub fn Foo() -> i32 { 1 } }
        mod glob_val { pub fn Foo() -> i32 { 2 } }
        mod mid {
            pub use crate::src_type::Foo;
            pub use crate::reexport::Foo;
        }
        mod reexport {
            pub use crate::src_val::Foo;
        }
        mod user {
            use crate::glob_val::*;
            use crate::mid::Foo;
            pub fn call() -> i32 { Foo() }
        }
        ",
    );
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
    let call = find_fn(&hir, "call");
    let src_foo = hir
        .items
        .functions
        .iter()
        .find(|(_, f)| {
            f.name.as_str() == "Foo" && hir.items.modules[f.loc.module].name.as_str() == "src_val"
        })
        .map(|(id, _)| id)
        .expect("src_val::Foo");
    assert!(
        hir.bodies[call]
            .0
            .exprs
            .iter()
            .any(|(_, e)| matches!(e, Expr::Path(flux_hir::Res::Function(id)) if *id == src_foo)),
        "expected `user::call` to resolve `Foo` to `src_val::Foo`, not `glob_val::Foo`"
    );

    // 2. Failed import in value/type ns must not hide an existing module `m` on `m::f()`.
    let failed = lower_single(
        "
        mod m { pub fn f() {} }
        mod caller {
            use crate::nonexistent::m;
            use crate::m;
            pub fn run() { m::f(); }
        }
        ",
    );
    assert!(
        failed
            .diagnostics
            .iter()
            .any(|d| d.message.contains("nonexistent")),
        "expected unresolved nonexistent import"
    );
    assert!(
        !failed
            .diagnostics
            .iter()
            .any(|d| d.message.contains("cannot find function `f`")),
        "m::f() should still resolve through module `m`: {:?}",
        failed.diagnostics
    );

    // 3. `use E::*;` must not insert enum variants into Ns::Macros.
    let enum_glob = lower_single(
        "
        enum E { Unit }
        use E::*;
        fn f() -> E { Unit }
        ",
    );
    assert!(
        enum_glob.diagnostics.is_empty(),
        "{:?}",
        enum_glob.diagnostics
    );
    let root = enum_glob.items.module_of(enum_glob.items.main_crate());
    assert!(
        !enum_glob.items.def_map.scopes[root.index()]
            .macros
            .contains_key(&Symbol::intern("Unit")),
        "enum glob must not populate Ns::Macros"
    );
}

#[test]
fn pub_in_super_root_overflow_emits_diagnostic() {
    let hir = lower_single(
        "
        pub(in super) fn root_overflow() {}
        mod child {
            pub(in super::super) fn child_overflow() {}
        }
        ",
    );
    let super_errors = hir
        .diagnostics
        .iter()
        .filter(|d| d.message.contains("too many leading `super` keywords"))
        .count();
    assert_eq!(
        super_errors, 2,
        "expected 2 super-overflow diagnostics, got {:?}",
        hir.diagnostics
    );
}

#[test]
fn unclosed_derive_attribute_does_not_panic() {
    let hir = lower_single(
        "
        #[derive(Copy, Clone
        struct S;
        ",
    );
    let _ = hir;
}

#[test]
fn generic_in_discriminant_allows_fields_qualified_paths_and_locals() {
    let ok = lower_single(
        "
        struct S { T: isize }
        mod m { pub const T: isize = 2; }
        #[repr(isize)]
        enum OkEnum<T> {
            A = S { T: 1 }.T,
            B = m::T,
            C = { let T = 3; T },
            _Marker(core::marker::PhantomData<T>),
        }
        ",
    );
    assert!(
        !ok.diagnostics
            .iter()
            .any(|d| d.message.contains("discriminant")),
        "unexpected generic-in-discriminant errors: {:?}",
        ok.diagnostics
    );

    let err = lower_single(
        "
        #[repr(isize)]
        enum BadEnum<T> {
            A = core::mem::size_of::<T>() as isize,
            B = core::mem::size_of::<Self>() as isize,
            _Marker(core::marker::PhantomData<T>),
        }
        ",
    );
    assert!(
        err.diagnostics.iter().any(|d| d
            .message
            .contains("generic parameters may not be used in enum discriminant")),
        "expected generic parameter discriminant error: {:?}",
        err.diagnostics
    );
    assert!(
        err.diagnostics.iter().any(|d| d
            .message
            .contains("generic `Self` types are not permitted in enum discriminant")),
        "expected Self discriminant error: {:?}",
        err.diagnostics
    );
}

#[test]
fn archive_filters_native_libraries_by_crate_and_hashmap_propagates_positions() {
    let mut db = SourceDb::new();
    let a = db.add(
        "a.rs",
        "#[link(name = \"only_a\", kind = \"static\")] unsafe extern \"C\" { pub fn a_sym(); }",
    );
    let a_hir = flux_hir::lower(&mut db, a, Symbol::intern("a"));
    assert!(a_hir.diagnostics.is_empty(), "{:?}", a_hir.diagnostics);
    let a_id = a_hir.items.main_crate();

    let b = db.add(
        "b.rs",
        "#[link(name = \"only_b\", kind = \"static\")] unsafe extern \"C\" { pub fn b_sym(); }",
    );
    let b_hir = flux_hir::lower_source_on(&mut db, a_hir.items, b, Symbol::intern("b"), vec![]);
    assert!(b_hir.diagnostics.is_empty(), "{:?}", b_hir.diagnostics);
    let b_id = b_hir.items.main_crate();

    // Encode only crate `b`.
    let mut ids = IdMap::strict();
    for index in 0..b_id.0 {
        let dep = CrateId(index);
        CrateIndices::collect(&b_hir.items, dep)
            .add_mapping(&mut ids, dep, index + 1)
            .unwrap();
    }
    CrateIndices::collect(&b_hir.items, b_id)
        .add_mapping(&mut ids, b_id, 0)
        .unwrap();
    let mut encoder = Encoder::with_ids(ids);
    write_items(&b_hir.items, b_id, &mut encoder).unwrap();
    let b_bytes = encoder.into_bytes();

    // Decode `b` onto a fresh core ItemTree (without `a`'s native library).
    let mut decode_db = SourceDb::new();
    let mut decoded = flux_hir::Core::get().items.clone();
    let mut decode_ids = IdMap::strict();
    for index in 0..a_id.0 {
        let dep = CrateId(index);
        CrateIndices::collect(&decoded, dep)
            .add_decode_mapping(&mut decode_ids, dep, index + 1)
            .unwrap();
    }
    // Map `a` to a dummy crate slot if needed; `b` doesn't reference `a`'s items.
    let mut decoder = Decoder::with_ids(&b_bytes, decode_ids);
    read_items(&mut decoded, &mut decode_db, &mut decoder).unwrap();
    decoder.finish().unwrap();

    let names: Vec<&str> = decoded
        .native_libraries
        .iter()
        .map(|l| l.name.as_str())
        .collect();
    assert!(names.contains(&"only_b"), "expected only_b in {names:?}");
    assert!(
        !names.contains(&"only_a"),
        "crate b archive must not leak crate a's native library: {names:?}"
    );

    // HashMap Encode must propagate `Positions::Omitted` into scratch key encoding.
    let mut map1: FxHashMap<TextRange, u32> = FxHashMap::default();
    map1.insert(TextRange::new(10, 20), 1);
    map1.insert(TextRange::new(30, 40), 2);
    let mut map2: FxHashMap<TextRange, u32> = FxHashMap::default();
    map2.insert(TextRange::new(100, 110), 1);
    map2.insert(TextRange::new(200, 210), 2);

    let encode_omitted = |map: &FxHashMap<TextRange, u32>| {
        let mut e = Encoder::new();
        e.positions = Positions::Omitted;
        map.encode(&mut e).unwrap();
        e.into_bytes()
    };
    let mut map_a: FxHashMap<(u32, TextRange), u32> = FxHashMap::default();
    map_a.insert((1, TextRange::new(50, 60)), 10);
    map_a.insert((2, TextRange::new(1, 2)), 20);
    let mut map_b: FxHashMap<(u32, TextRange), u32> = FxHashMap::default();
    map_b.insert((1, TextRange::new(1, 2)), 10);
    map_b.insert((2, TextRange::new(50, 60)), 20);
    let encode_pair_omitted = |map: &FxHashMap<(u32, TextRange), u32>| {
        let mut e = Encoder::new();
        e.positions = Positions::Omitted;
        map.encode(&mut e).unwrap();
        e.into_bytes()
    };
    assert_eq!(encode_pair_omitted(&map_a), encode_pair_omitted(&map_b));
    let _ = (encode_omitted(&map1), encode_omitted(&map2));
}

#[test]
fn line_and_column_builtins_match_multiline_utf8_offsets() {
    let source = "// café\nfn f() -> (u32, u32) {\n    (line!(), column!())\n}\n";
    let hir = lower_single(source);
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
    let f = find_fn(&hir, "f");
    let body = &hir.bodies[f].0;
    let ints: Vec<u128> = body
        .exprs
        .iter()
        .filter_map(|(_, expr)| match expr {
            Expr::Literal(Literal::Int { value, .. }) => Some(*value),
            _ => None,
        })
        .collect();
    assert_eq!(ints, vec![3, 15], "line!() on line 3, column!() at col 15");
}
