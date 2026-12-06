//! Typed constant-pointer reads retain allocation layout and frame lifetimes.
#[path = "../../../tests/support/cases.rs"]
#[allow(dead_code, reason = "oracle uses case selection only")]
mod case_filter;
use std::process::Command;

#[test]
fn const_pointer_reads_match_rustc() {
    let dir = std::env::temp_dir().join(format!("flux-pointer-views-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (name, rustc_accepted, flux_accepted, text) in [
        (
            "enum_byte_views",
            true,
            true,
            include_str!("../../../tests/run/const_enum_byte_views.rs"),
        ),
        (
            "invalid_payload_enum_tag",
            false,
            false,
            r#"#[repr(u8)] enum E { A(u8) = 7, B(u8) = 13 } const X:E=unsafe{core::mem::transmute([3u8,0])};fn main(){let _=X;}"#,
        ),
        (
            "uninitialized_struct_padding",
            false,
            false,
            r#"#[repr(C)] struct S(u8,u32);const X:[u8;8]=unsafe{core::mem::transmute(S(1,42))};fn main(){let _=X;}"#,
        ),
        (
            "symbolic_pointer_bytes",
            false,
            false,
            r#"#[repr(transparent)] struct S(&'static u8);const X:[u8;8]=unsafe{core::mem::transmute(S(&9))};fn main(){let _=X;}"#,
        ),
        (
            "byte_backed_raw_slice",
            true,
            true,
            r#"#[repr(transparent)]struct Raw([u8;2]);const X:&[Raw]=unsafe{std::slice::from_raw_parts(b"abcd".as_ptr() as *const Raw,2)};fn main(){assert_eq!(X[1].0,*b"cd");}"#,
        ),
        (
            "static_reference_reborrow",
            true,
            true,
            r#"struct Data{field:u32}static REF:&Data=&Data{field:7};const X:&Data=&*REF;const Y:&u32=&X.field;fn main(){assert_eq!(*Y,7);}"#,
        ),
        (
            "static_associated_storage",
            true,
            true,
            r#"trait M{type Data;}struct Data{bytes:[u8;2]}struct Marker;impl M for Marker{type Data=Data;}static STORE:<Marker as M>::Data=Data{bytes:*b"ab"};const X:&[u8;2]=&STORE.bytes;fn main(){assert_eq!(X,b"ab");}"#,
        ),
        (
            "union_slice_bytes",
            true,
            true,
            r#"#[repr(C)]#[derive(Copy,Clone)]union Bits{bytes:[u8;4],word:[u8;4]}const X:&[Bits]=unsafe{std::slice::from_raw_parts(b"abcdwxyz".as_ptr() as *const Bits,2)};fn main(){assert_eq!(unsafe{X[1].bytes},*b"wxyz");}"#,
        ),
        (
            "union_slice_any_bits",
            true,
            true,
            r#"#[repr(C)]#[derive(Copy,Clone)]union Bits{bytes:[u8;1],flag:bool}const X:&[Bits]=unsafe{std::slice::from_raw_parts(b"\x02".as_ptr() as *const Bits,1)};fn main(){assert_eq!(unsafe{X[0].bytes},[2]);}"#,
        ),
        (
            "union_slice_bounds",
            false,
            false,
            r#"#[repr(C)]#[derive(Copy,Clone)]union Bits{bytes:[u8;4],word:[u8;4]}const X:&[Bits]=unsafe{std::slice::from_raw_parts(b"abcdef".as_ptr() as *const Bits,2)};fn main(){let _=X;}"#,
        ),
        (
            "transparent_slice_markers",
            true,
            true,
            r#"#[repr(transparent)]struct View<T:?Sized>{marker:std::marker::PhantomData<T>,bytes:[u8]}const X:&View<str>=unsafe{std::mem::transmute::<&[u8],&View<str>>(b"abc")};fn main(){assert_eq!(&X.bytes,b"abc");}"#,
        ),
        (
            "transparent_slice_view",
            true,
            true,
            r#"#[repr(transparent)]struct View([u8]);const X:&View=unsafe{&*(b"abc".as_slice() as *const [u8] as *const View)};fn main(){assert_eq!(&X.0,b"abc");}"#,
        ),
        (
            "projected_slice_tail_reborrow",
            true,
            true,
            include_str!("../../../tests/run/const_projected_slice_tail.rs"),
        ),
        (
            "prefixed_slice_tail_view",
            true,
            true,
            include_str!("../../../tests/run/const_prefixed_slice_tail.rs"),
        ),
        (
            "prefixed_slice_tail_requires_prefix_bytes",
            false,
            false,
            r#"#[repr(C,packed)]struct Packet{header:u16,body:[u8]} const VALUE:&Packet=unsafe{&*(std::ptr::slice_from_raw_parts(b"x".as_ptr(),0) as *const Packet)}; fn main(){let _=VALUE;}"#,
        ),
        (
            "reinterpreted_slice_bounds",
            false,
            false,
            r#"#[repr(transparent)]struct Raw([u8;2]);const X:&[Raw]=unsafe{std::slice::from_raw_parts(b"abc".as_ptr() as *const Raw,2)};fn main(){let _=X;}"#,
        ),
        (
            "reinterpreted_slice_bool_validity",
            false,
            false,
            r#"const X:&[bool]=unsafe{std::slice::from_raw_parts(b"ab".as_ptr() as *const bool,2)};fn main(){let _=X;}"#,
        ),
        (
            "shared_mutable_snapshot",
            true,
            true,
            r#"const X:u8={let mut bytes=[0u8;4];bytes[2]=9;unsafe{*bytes.as_ptr().add(2)}};fn main(){assert_eq!(X,9);}"#,
        ),
        (
            "raw_reborrow_of_temp_snapshot",
            true,
            true,
            r#"const X:u8={let mut n=7u8;let r=&n;let p=&raw const **(&r);n=9;unsafe{*p}};fn main(){assert_eq!(X,9);}"#,
        ),
        (
            "raw_reborrow_unchanged_snapshot",
            true,
            true,
            r#"const X:u8={let mut n=7u8;let r=&n;let p=&raw const **(&r);unsafe{*p}};fn main(){assert_eq!(X,7);}"#,
        ),
        (
            "shared_snapshot_after_write",
            true,
            true,
            r#"const X:u8={let mut n=7u8;let p=&n as *const u8;n=9;unsafe{*p}};fn main(){assert_eq!(X,9);}"#,
        ),
        (
            "shared_snapshot_after_raw_write",
            true,
            true,
            r#"const X:u8={let mut n=7u8;let p=&n as *const u8;let q=&raw mut n;unsafe{*q=9;*p}};fn main(){assert_eq!(X,9);}"#,
        ),
        (
            "static_nested_subslice",
            true,
            true,
            r###"static WORDS:[u32;4]=[7,11,13,17];const REST:&[u32]=match &WORDS{[_,rest@..]=>rest};static TABLE:[&[u32];2]=[REST,match REST{[first@..,_]=>first,_=>&[]}];fn main(){assert_eq!(TABLE[1],&[11,13]);}"###,
        ),
        (
            "static_nested_subslice_index",
            true,
            true,
            r###"static WORDS:[u32;4]=[7,11,13,17];const REST:&[u32]=match &WORDS{[_,rest@..]=>rest};const HEAD:&[u32]=match REST{[first@..,_]=>first,_=>&[]};const VALUE:&u32=&HEAD[1];fn main(){assert_eq!(*VALUE,13);}"###,
        ),
        (
            "static_nested_empty_subslice",
            true,
            true,
            r###"static WORDS:[u32;4]=[7,11,13,17];const REST:&[u32]=match &WORDS{[_,rest@..]=>rest};const HEAD:&[u32]=match REST{[first@..,_]=>first,_=>&[]};const EMPTY:&[u32]=match HEAD{[empty@..,_,_]=>empty,_=>&[]};fn main(){assert!(EMPTY.is_empty());}"###,
        ),
        (
            "dead_dynamic_temp",
            false,
            false,
            r###"const fn ptr(n:u8)->*const u8 { &(n+1) } const X:u8=unsafe{*ptr(7)}; fn main(){let _=X;}"###,
        ),
        (
            "pure_arithmetic_promotion",
            true,
            true,
            r###"const fn ptr()->*const u8 { &(1u8+1) } const X:u8=unsafe{*ptr()}; fn main(){let _=X;}"###,
        ),
        (
            "integer_memory_to_pointer",
            true,
            true,
            r###"const X:*const u8=unsafe{*(&37usize as *const usize as *const *const u8)};fn main(){let _=X;}"###,
        ),
        (
            "absolute_pointer_memory_bits",
            true,
            true,
            r###"const X:usize=unsafe{*(&(37usize as *const u8) as *const *const u8 as *const usize)};fn main(){let _=X;}"###,
        ),
        (
            "absolute_pointer_memory_byte",
            true,
            true,
            r###"const X:u8=unsafe{*(&(37usize as *const u8) as *const *const u8 as *const u8)};fn main(){let _=X;}"###,
        ),
        (
            "dead_dynamic_nested",
            false,
            false,
            r###"const fn p(n:u8)->*const u8{let x=&(n+1);*(&x) as *const u8}const X:u8=unsafe{*p(7)};fn main(){let _=X;}"###,
        ),
        (
            "dead_dynamic_array_field",
            false,
            false,
            r###"const fn p(n:u8)->*const u8{&[n,8][0]}const X:u8=unsafe{*p(7)};fn main(){let _=X;}"###,
        ),
        (
            "bad_bool_reference",
            false,
            false,
            r###"const X:&bool=unsafe{&*(&2u8 as *const u8 as *const bool)};fn main(){let _=X;}"###,
        ),
        (
            "bad_char_reference",
            false,
            false,
            r###"const X:&char=unsafe{&*(&0xd800u32 as *const u32 as *const char)};fn main(){let _=X;}"###,
        ),
        (
            "mutable_parameter_storage",
            true,
            true,
            r###"const fn p(mut n:u8)->u8{let q=std::ptr::addr_of!(n);n=9;unsafe{*q}}const X:u8=p(7);fn main(){let _=X;}"###,
        ),
        (
            "cell_ref",
            true,
            true,
            r###"use std::cell::Cell; const X:&u8=unsafe{*(&Cell::new(&1u8) as *const Cell<&u8> as *const &u8)}; fn main(){let _=X;}"###,
        ),
        (
            "generic",
            true,
            true,
            r###"const fn read<T,U:Copy>(x:&T)->U{unsafe{*(x as *const T as *const U)}} const X:u8=read::<u32,u8>(&0x01020304);fn main(){let _=X;}"###,
        ),
        (
            "bytes",
            true,
            true,
            r###"const X:[u8;4]=unsafe{*(&0x01020304u32 as *const u32 as *const [u8;4])}; fn main(){let _=X;}"###,
        ),
        (
            "words",
            true,
            true,
            r###"const X:[u16;4]=unsafe{*(&0x0102030405060708u64 as *const u64 as *const [u16;4])};fn main(){let _=X;}"###,
        ),
        (
            "one_field",
            true,
            true,
            r###"#[repr(C)]struct S(&'static u8);const X:&u8=unsafe{*(&S(&9) as *const S as *const &u8)};fn main(){let _=X;}"###,
        ),
        (
            "struct_target",
            true,
            true,
            r###"#[repr(C)]#[derive(Copy,Clone)]struct S{a:u16,b:u16}const X:S=unsafe{*(&0x04030201u32 as *const u32 as *const S)};fn main(){let _=X;}"###,
        ),
        (
            "char",
            true,
            true,
            r###"const X:char=unsafe{*(&0x1f980u32 as *const u32 as *const char)};fn main(){let _=X;}"###,
        ),
        (
            "bool",
            true,
            true,
            r###"const X:bool=unsafe{*(&1u8 as *const u8 as *const bool)};fn main(){let _=X;}"###,
        ),
        (
            "nonzero",
            true,
            true,
            r###"use std::num::NonZeroU32;const X:NonZeroU32=unsafe{*(&17u32 as *const u32 as *const NonZeroU32)};fn main(){let _=X;}"###,
        ),
        (
            "nonnull",
            true,
            true,
            r###"use std::ptr::NonNull;const X:NonNull<u8>={let p=&1u8 as *const u8;unsafe{*(&p as *const *const u8 as *const NonNull<u8>)}};fn main(){let _=X;}"###,
        ),
        (
            "static_view",
            true,
            true,
            r###"static S:u32=0x01020304;const X:&u8=unsafe{&*(&S as *const u32 as *const u8)};fn main(){let _=X;}"###,
        ),
        (
            "wide_view",
            true,
            true,
            r###"const X:&[u8]={let s:&[u32]=&[0x04030201,8];unsafe{&*(s as *const [u32] as *const [u8])}};fn main(){let _=X;}"###,
        ),
        (
            "str_bytes",
            true,
            true,
            r###"const X:&[u8]="hello".as_bytes();fn main(){let _=X;}"###,
        ),
        (
            "byte_str",
            true,
            true,
            r###"const X:&str=unsafe{std::str::from_utf8_unchecked(&[104,105])};fn main(){let _=X;}"###,
        ),
        (
            "local",
            true,
            true,
            r###"const X:u8={let n=7u8;unsafe{*(&n as *const u8)}};fn main(){let _=X;}"###,
        ),
        (
            "local_call",
            true,
            true,
            r###"const fn read(p:*const u8)->u8{unsafe{*p}}const X:u8={let n=7u8;read(&n as *const u8)};fn main(){let _=X;}"###,
        ),
        (
            "local_reborrow",
            true,
            true,
            r###"const fn reborrow(x:&u8)->&u8{&*x}const X:u8={let n=7u8;*reborrow(&n)};fn main(){let _=X;}"###,
        ),
        (
            "nested_local_ptr",
            true,
            true,
            r###"const X:u8={let n=7u8;let p=&n as *const u8;let q=&p;unsafe{**q}};fn main(){let _=X;}"###,
        ),
        (
            "copy_local_ref",
            true,
            true,
            r###"use std::cell::Cell;const X:u8={let n=7u8;unsafe{**(&Cell::new(&n) as *const Cell<&u8> as *const &u8)}};fn main(){let _=X;}"###,
        ),
        (
            "zst",
            true,
            true,
            r###"static S:u32=9;const X:&()=unsafe{&*(&S as *const u32 as *const ())};fn main(){let _=X;}"###,
        ),
        (
            "bad_bool",
            false,
            false,
            r###"const X:bool=unsafe{*(&2u8 as *const u8 as *const bool)};fn main(){let _=X;}"###,
        ),
        (
            "bad_char",
            false,
            false,
            r###"const X:char=unsafe{*(&0xd800u32 as *const u32 as *const char)};fn main(){let _=X;}"###,
        ),
        (
            "bad_nonzero",
            false,
            false,
            r###"use std::num::NonZeroU32;const X:NonZeroU32=unsafe{*(&0u32 as *const u32 as *const NonZeroU32)};fn main(){let _=X;}"###,
        ),
        (
            "bad_nonnull",
            false,
            false,
            r###"use std::ptr::NonNull;const X:NonNull<u8>=unsafe{*(&(0usize as *mut u8) as *const *mut u8 as *const NonNull<u8>)};fn main(){let _=X;}"###,
        ),
        (
            "oob",
            false,
            false,
            r###"const X:u64=unsafe{*(&1u8 as *const u8 as *const u64)};fn main(){let _=X;}"###,
        ),
        (
            "dead_scope",
            false,
            false,
            r###"const X:u8={let p={let n=7u8;&n as *const u8};unsafe{*p}};fn main(){let _=X;}"###,
        ),
        (
            "dead_frame",
            false,
            false,
            r###"const fn ptr(n:u8)->*const u8{&n}const X:u8=unsafe{*ptr(7)};fn main(){let _=X;}"###,
        ),
        (
            "escape",
            false,
            false,
            r###"const X:&u8={let n=1u8;unsafe{&*(&n as *const u8)}};fn main(){let _=X;}"###,
        ),
        (
            "cell_escape",
            false,
            false,
            r###"use std::cell::Cell;const X:&u8={let n=1u8;unsafe{*(&Cell::new(&n) as *const Cell<&u8> as *const &u8)}};fn main(){let _=X;}"###,
        ),
        (
            "erased_interior",
            false,
            false,
            r###"use std::cell::Cell;const X:*const u8=(&Cell::new(1u8) as *const Cell<u8>) as *const u8;fn main(){let _=X;}"###,
        ),
        (
            "pointer_integer",
            false,
            false,
            r###"const X:usize=unsafe{*(&(&1u8) as *const &u8 as *const usize)};fn main(){let _=X;}"###,
        ),
        (
            "bad_utf8",
            false,
            false,
            r###"const X:&str=unsafe{std::str::from_utf8_unchecked(&[255])};fn main(){let _=X;}"###,
        ),
        (
            "mutable_local",
            true,
            true,
            r###"const X:u8={let mut n=7u8;let p=std::ptr::addr_of!(n);n=9;unsafe{*p}};fn main(){let _=X;}"###,
        ),
        (
            "padding",
            false,
            false,
            r###"#[repr(C)]struct S(u8,u32);const X:u16=unsafe{*(&S(1,2) as *const S as *const u16)};fn main(){let _=X;}"###,
        ),
        (
            "unsize_view",
            true,
            true,
            r###"const X:&[u8]=unsafe{&*(&0x04030201u32 as *const u32 as *const [u8;4])};fn main(){let _=X;}"###,
        ),
        (
            "unsize_view_out_of_bounds",
            false,
            false,
            r###"const X:&[u8]=unsafe{&*(&17u8 as *const u8 as *const [u8;2])};fn main(){let _=X;}"###,
        ),
        (
            "large_zst_view",
            true,
            false,
            r#"const X:[[();16777216];2]=unsafe{*(&() as *const () as *const [[();16777216];2])};fn main(){let _=X;}"#,
        ),
        (
            "box_ref",
            false,
            false,
            r#"const X:&Box<u8>=unsafe{&*(&(&1u8 as *const u8) as *const *const u8 as *const Box<u8>)};fn main(){let _=X;}"#,
        ),
        (
            "box_zst",
            true,
            true,
            r#"const X:&Box<()>=unsafe{&*(&(1usize as *const ()) as *const *const () as *const Box<()>)};fn main(){let _=X;}"#,
        ),
        (
            "box_owned",
            false,
            false,
            r#"const X:Box<u8>=unsafe{*(&(&1u8 as *const u8) as *const *const u8 as *const Box<u8>)};fn main(){let _=X;}"#,
        ),
    ] {
        if !case_filter::selected(name) {
            continue;
        }
        let path = dir.join(format!("{name}.rs"));
        std::fs::write(&path, text).unwrap();
        let rustc = Command::new("rustc")
            .args(["--edition=2024", "--emit=metadata", "--out-dir"])
            .arg(&dir)
            .arg(&path)
            .output()
            .unwrap();
        assert_eq!(
            rustc.status.success(),
            rustc_accepted,
            "rustc {name}: {}",
            String::from_utf8_lossy(&rustc.stderr)
        );
        let (_, _, hir) = flux_hir::lower_text(&path, text);
        let mut errors = hir.diagnostics.clone();
        if errors.is_empty() {
            let typed = flux_mir::check_file(&hir);
            errors.extend(typed.diagnostics.clone());
            if errors.is_empty() {
                errors.extend(flux_mir::build_file(&hir, &typed).diagnostics);
            }
        }
        assert_eq!(errors.is_empty(), flux_accepted, "flux {name}: {errors:?}");
        let reason = match name {
            "invalid_payload_enum_tag" => Some("invalid enum discriminant in constant value"),
            "uninitialized_struct_padding" => Some("use of an uninitialized value"),
            "symbolic_pointer_bytes" => Some("unable to turn pointer into integer"),
            _ => None,
        };
        if let Some(reason) = reason {
            assert!(
                errors
                    .iter()
                    .any(|diagnostic| diagnostic.message.contains(reason)),
                "{name}: {errors:?}"
            );
        }
        if rustc_accepted && !flux_accepted {
            assert!(
                errors.iter().any(|d| d.message.contains("not supported")
                    || d.message.contains("too many fields")),
                "{name}: {errors:?}"
            );
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn large_source_fields_are_read_by_physical_offset() {
    use std::fmt::Write;
    let count = 512;
    let mut text = String::from("#[repr(C)] struct S {");
    for i in 0..count {
        write!(text, "f{i}:u64,").unwrap();
    }
    text.push_str("} const VALUES:[u64;512]=unsafe{*(&S{");
    for i in 0..count {
        write!(text, "f{i}:{i},").unwrap();
    }
    text.push_str("} as *const S as *const [u64;512])};fn main(){let _=VALUES;}");
    let (_, _, hir) = flux_hir::lower_text("large_views.rs", &text);
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
    let typed = flux_mir::check_file(&hir);
    assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
    let mir = flux_mir::build_file(&hir, &typed);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    let id = hir
        .items
        .consts
        .iter()
        .find(|(_, c)| c.name.is_some_and(|name| name.as_str() == "VALUES"))
        .unwrap()
        .0;
    let flux_mir::eval::Value::Aggregate(fields) = mir.const_values.items.get(id).unwrap() else {
        panic!("expected an initialized array");
    };
    assert_eq!(fields.len(), count);
    for (i, field) in fields.iter().enumerate() {
        assert_eq!(
            field,
            &flux_mir::eval::Value::Int {
                bits: i as u128,
                ty: flux_ty::IntTy::U64
            }
        );
    }
}
