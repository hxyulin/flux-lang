//! Family output lifetimes come from the exact proven projection occurrence.
#[path = "../../../tests/support/cases.rs"]
#[allow(dead_code, reason = "oracle uses case selection only")]
mod case_filter;

#[test]
fn empty_trait_selected_owner_keeps_explicit_guard() {
    let source = "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}trait Host<T:'static>where u32:Mark<<Owner<T>as Family<'static>>::Output>{}fn main(){}";
    let root = std::env::temp_dir().join(format!("flux-empty-family-owner-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("empty.rs");
    std::fs::write(&path, source).unwrap();
    let reference = std::process::Command::new("rustc")
        .args(["--edition=2024", "--emit=metadata"])
        .arg(&path)
        .arg("-o")
        .arg(root.join("empty.rmeta"))
        .output()
        .unwrap();
    assert!(
        reference.status.success(),
        "{}",
        String::from_utf8_lossy(&reference.stderr)
    );
    let (_, _, hir) = flux_hir::lower_text(&path, source);
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
    let typed = flux_mir::check_file(&hir);
    // This valid Rust form has no method declaration at which to replay the
    // selected owner prerequisites. Keep the existing explicit subset error.
    assert!(
        typed.diagnostics.iter().any(|error| {
            error.message == "lifetimes in the generic arguments of bounds are not supported yet"
        }),
        "{:?}",
        typed.diagnostics
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn forwarded_family_outlives_matches_rustc() {
    let root = std::env::temp_dir().join(format!("flux-family-outlives-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    for (name, source, accepted) in [
        (
            "reference_forward",
            "trait Raw{}trait Lock{type Write<'w>:Raw+'w where Self:'w;}impl<T:Lock+?Sized>Lock for &mut T{type Write<'w>=T::Write<'w>where Self:'w;}",
            true,
        ),
        (
            "box_forward",
            "trait Raw{}trait Lock{type Write<'w>:Raw+'w where Self:'w;}impl<T:Lock+?Sized>Lock for Box<T>{type Write<'w>=T::Write<'w>where Self:'w;}",
            true,
        ),
        (
            "two_family_parameters",
            "trait S{type Out<'a,'b>:'a where Self:'a,Self:'b;}struct W<T>(T);impl<T:S>S for W<T>{type Out<'a,'b>=T::Out<'a,'b>where Self:'a,Self:'b;}",
            true,
        ),
        (
            "family_reordered_correct",
            "trait S{type Out<'a,'b>:'a where Self:'a,Self:'b;}trait D{type Out<'a,'b>:'b where Self:'a,Self:'b;}struct W<T>(T);impl<T:S>D for W<T>{type Out<'a,'b>=T::Out<'b,'a>where Self:'a,Self:'b;}",
            true,
        ),
        (
            "family_reordered_wrong",
            "trait S{type Out<'a,'b>:'a where Self:'a,Self:'b;}struct W<T>(T);impl<T:S>S for W<T>{type Out<'a,'b>=T::Out<'b,'a>where Self:'a,Self:'b;}",
            false,
        ),
        (
            "owner_missing",
            "trait S{type Out<'a>:'a where Self:'a;}struct W<T>(T);impl<T>S for W<T>{type Out<'a>=T::Out<'a>where Self:'a;}",
            false,
        ),
        (
            "stricter_static_owner",
            "trait S{type Out<'a>:'a where Self:'a;}struct W<T>(T);impl<T:S>S for W<T>{type Out<'a>=T::Out<'a>where Self:'a,T:'static;}",
            false,
        ),
        (
            "unpromised_static_output",
            "trait S{type Out<'a>:'a where Self:'a;}trait D{type Out<'a>:'static where Self:'a;}struct W<T>(T);impl<T:S>D for W<T>{type Out<'a>=T::Out<'a>where Self:'a;}",
            false,
        ),
        (
            "output_trait_uses_same_family_lifetime",
            "trait Event:Sized+'static{type Trigger<'a>:Trigger<Self>;}trait Entity:Event{}trait Trigger<E:Event>{}struct Components<'a>(&'a u32);impl<'a,E:Entity+Event<Trigger<'a>=Components<'a>>>Trigger<E>for Components<'a>{}struct Add;impl Event for Add{type Trigger<'a>=Components<'a>;}impl Entity for Add{}",
            true,
        ),
        (
            "output_trait_requires_different_family_lifetime",
            "trait Event:Sized+'static{type Trigger<'a>:Trigger<Self>;}trait Entity:Event{}trait Trigger<E:Event>{}struct Components<'a>(&'a u32);impl<'a,E:Entity+Event<Trigger<'static>=Components<'a>>>Trigger<E>for Components<'a>{}struct Add;impl Event for Add{type Trigger<'a>=Components<'a>;}impl Entity for Add{}",
            false,
        ),
        (
            "selected_owner_static_missing",
            "trait S{type Out<'a>:'a where Self:'a;}struct A<T>(T);impl<T:'static>S for A<T>{type Out<'a>=&'a u32 where Self:'a;}struct W<T>(T);impl<T>S for W<T>{type Out<'a>=<A<T>as S>::Out<'a>where Self:'a;}",
            false,
        ),
        (
            "selected_owner_static_present",
            "trait S{type Out<'a>:'a where Self:'a;}struct A<T>(T);impl<T:'static>S for A<T>{type Out<'a>=&'a u32 where Self:'a;}struct W<T>(T);impl<T:'static>S for W<T>{type Out<'a>=<A<T>as S>::Out<'a>where Self:'a;}",
            true,
        ),
        (
            "independent_occurrences_wrong",
            "trait S{type Out<'a>:'a where Self:'a;}trait D{type Out<'a,'b>:'a where Self:'a,Self:'b;}struct W<T>(T);impl<T:S>D for W<T>{type Out<'a,'b>=(T::Out<'a>,T::Out<'b>)where Self:'a,Self:'b;}",
            false,
        ),
        (
            "borrow_escape",
            "trait S{type Out<'a>:'a where Self:'a;fn get(&self)->Self::Out<'_>;}struct W(u32);impl S for W{type Out<'a>=&'a u32 where Self:'a;fn get(&self)->Self::Out<'_>{&self.0}}fn bad()->&'static u32{let w=W(3);w.get()}",
            false,
        ),
        (
            "trait_owner_output_call",
            "trait Family<'a>{type Output:'a;}fn need<'a,T:'a>(_:&'a T){}fn use_output<'a,Y:Family<'a>>(x:&'a Y::Output){need(x)}",
            true,
        ),
        (
            "trait_owner_ranked_compare",
            "trait Family<'a>{type Output:'a;}fn get<'a,Y:Family<'a>>(_: &'a Y)->&'a Y::Output{panic!()}fn compare<Y:for<'a>Family<'a>>(a:&Y,b:&Y)->bool where for<'a><Y as Family<'a>>::Output:PartialEq{get(a)==get(b)}",
            true,
        ),
        (
            "trait_owner_wrong_static_call",
            "trait Family<'a>{type Output:'a;}fn need<T:'static>(_:&T){}fn bad<'a,Y:Family<'a>>(x:&'a Y::Output){need(x)}",
            false,
        ),
        (
            "trait_owner_ranked_partial_order",
            "trait Family<'a>{type Output:'a;}fn get<'a,Y:Family<'a>>(_: &'a Y)->&'a Y::Output{panic!()}fn compare<Y:for<'a>Family<'a>>(a:&Y,b:&Y)->Option<std::cmp::Ordering> where for<'a><Y as Family<'a>>::Output:PartialOrd{get(a).partial_cmp(get(b))}",
            true,
        ),
        (
            "gat_ranked_compare",
            "trait Family{type Output<'a>:'a where Self:'a;}fn get<'a,Y:Family>(_: &'a Y)->&'a Y::Output<'a>{panic!()}fn compare<Y:'static+Family>(a:&Y,b:&Y)->bool where for<'a>Y::Output<'a>:PartialEq{get(a)==get(b)}",
            true,
        ),
        (
            "trait_owner_wrong_occurrence",
            "trait Family<'a>{type Output:'a;}fn get<'a,Y:Family<'a>>(_: &'a Y)->&'a Y::Output{panic!()}fn compare<Y:for<'a>Family<'a>>(a:&Y,b:&Y)->bool where for<'a><Y as Family<'a>>::Output:PartialEq<<Y as Family<'static>>::Output>{get(a)==get(b)}",
            false,
        ),
        (
            "forwarded_reference_implies_matching_output_bound",
            "trait Family<'p>{type Output;}trait Wrapped<'p>{type Output;}struct Wrapper<T>(T);impl<'p,T:Family<'p>> Wrapped<'p> for Wrapper<T>{type Output=T::Output;}fn need<'a,T:'a>(_:&mut &'a(),_:*mut T){}fn check<'a,'b,T:for<'p> Family<'p>>(_:&'a <Wrapper<T> as Wrapped<'b>>::Output,witness:&mut &'a(),item:*mut <T as Family<'b>>::Output){need(witness,item);}",
            true,
        ),
        (
            "forwarded_reference_keeps_distinct_owner_lifetimes",
            "trait Family<'p>{type Output;}trait Wrapped<'p>{type Output;}struct Wrapper<T>(T);impl<'p,T:Family<'p>> Wrapped<'p> for Wrapper<T>{type Output=T::Output;}fn need<'a,T:'a>(_:&mut &'a(),_:*mut T){}fn check<'a,'b,'c,T:for<'p> Family<'p>>(_:&'a <Wrapper<T> as Wrapped<'b>>::Output,witness:&mut &'a(),item:*mut <T as Family<'c>>::Output){need(witness,item);}",
            false,
        ),
        (
            "static_output_generic_call",
            "trait Family<'a>{type Output:'static;}fn keep<T:'static>(x:T)->T{x}fn forward<'a,Y:Family<'a>>(x:Y::Output)->Y::Output{keep(x)}",
            true,
        ),
        (
            "nonstatic_output_generic_call",
            "trait Family<'a>{type Output:'a;}fn keep<T:'static>(x:T)->T{x}fn forward<'a,Y:Family<'a>>(x:Y::Output)->Y::Output{keep(x)}",
            false,
        ),
        (
            "independent_output_generic_call",
            "struct Token<'a>(&'a mut &'a());trait Family<'a>{type Output:'a;}fn keep<'b,T:'b>(x:T,_:Token<'b>)->T{x}fn forward<'a,'b,Y:for<'x>Family<'x>>(x:<Y as Family<'a>>::Output,b:Token<'b>)-><Y as Family<'a>>::Output{keep(x,b)}",
            false,
        ),
        (
            "bounded_output_generic_call",
            "struct Token<'a>(&'a mut &'a());trait Family<'a>{type Output:'a;}fn keep<'b,T:'b>(x:T,_:Token<'b>)->T{x}fn forward<'a:'b,'b,Y:for<'x>Family<'x>>(x:<Y as Family<'a>>::Output,b:Token<'b>)-><Y as Family<'a>>::Output{keep(x,b)}",
            true,
        ),
        (
            "selected_zero_slot_output",
            "trait Family<'a>{type Output:'a;}struct Model;impl<'a>Family<'a>for Model{type Output=u32;}fn need<Y:for<'a>Family<'a>>()where for<'a><Y as Family<'a>>::Output:PartialEq{}fn use_it(){need::<Model>();}",
            true,
        ),
        (
            "selected_two_slot_output",
            "trait Family<'a>{type Output:'a;}struct Model;impl<'a>Family<'a>for Model{type Output=(&'a str,&'a str);}fn need<Y:for<'a>Family<'a>>()where for<'a><Y as Family<'a>>::Output:PartialEq{}fn use_it(){need::<Model>();}",
            true,
        ),
        (
            "selected_borrowed_owner_static",
            "trait Family<'a>{type Output:'a;}struct Model<'p>(&'p str);impl<'a,'p:'a>Family<'a>for Model<'p>{type Output=&'a str;}fn need<Y:for<'a>Family<'a>>()where for<'a><Y as Family<'a>>::Output:PartialEq{}fn use_it(){need::<Model<'static>>();}",
            true,
        ),
        (
            "selected_borrowed_owner_not_general",
            "trait Family<'a>{type Output:'a;}struct Model<'p>(&'p str);impl<'a,'p:'a>Family<'a>for Model<'p>{type Output=&'a str;}fn need<Y:for<'a>Family<'a>>()where for<'a><Y as Family<'a>>::Output:PartialEq{}fn bad<'p>(_:Model<'p>){need::<Model<'p>>();}",
            false,
        ),
        (
            "abstract_owner_with_blanket_impl",
            "trait R{type X;}trait P<X>{type A;}impl<T:'static,X>P<X>for T{type A=u8;}fn good<T,U>()where U:R<X=u8>,T:P<u8,A=u8>+P<U::X,A=<T as P<u8>>::A>{}",
            true,
        ),
        (
            "constant_bound",
            "trait Mark<const N:usize>{}impl Mark<4>for (){}fn good()where ():Mark<{2+2}>{}",
            true,
        ),
        (
            "selected_argument_constant_owner_missing",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R,const N:usize>{}impl Mark<u32,4>for (){}fn bad<T>()where ():Mark<<Owner<T>as Family<'static>>::Output,{2+2}>{}",
            false,
        ),
        (
            "selected_argument_constant_owner_present",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R,const N:usize>{}impl Mark<u32,4>for (){}fn good<T:'static>()where ():Mark<<Owner<T>as Family<'static>>::Output,{2+2}>{}",
            true,
        ),
        (
            "selected_argument_owner_obligation",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}fn bad<T>()where u32:Mark<<Owner<T>as Family<'static>>::Output>{}",
            false,
        ),
        (
            "selected_argument_owner_static",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}fn good<T:'static>()where u32:Mark<<Owner<T>as Family<'static>>::Output>{}",
            true,
        ),
        (
            "selected_argument_clone_owner_missing",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:Clone+'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}fn bad<T:Clone>()where u32:Mark<<Owner<T>as Family<'static>>::Output>{}",
            false,
        ),
        (
            "selected_argument_clone_owner_present",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:Clone+'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}fn good<T:Clone+'static>()where u32:Mark<<Owner<T>as Family<'static>>::Output>{}",
            true,
        ),
        (
            "selected_argument_nested_owner_missing",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}fn bad<T>()where u32:Mark<Option<(<Owner<T>as Family<'static>>::Output,u32)>>{}",
            false,
        ),
        (
            "selected_argument_quantified_owner_deferred",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}fn bad<T>()where for<'a>u32:Mark<<Owner<T>as Family<'a>>::Output>{}",
            true,
        ),
        (
            "selected_argument_quantified_owner_present",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}fn good<T:'static>()where for<'a>u32:Mark<<Owner<T>as Family<'a>>::Output>{}",
            true,
        ),
        (
            "selected_argument_impl_owner_missing",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}struct Wrap<T>(T);impl<T>Wrap<T>where u32:Mark<<Owner<T>as Family<'static>>::Output>{fn method(){}}",
            false,
        ),
        (
            "selected_argument_alias_owner_missing",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}type Projected<T>=<Owner<T>as Family<'static>>::Output;fn bad<T>()where u32:Mark<Projected<T>>{}",
            false,
        ),
        (
            "selected_argument_alias_owner_present",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}type Projected<T>=<Owner<T>as Family<'static>>::Output;fn good<T:'static>()where u32:Mark<Projected<T>>{}",
            true,
        ),
        (
            "selected_argument_explicit_owner_assumption",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}fn allowed<T>()where Owner<T>:Family<'static>,u32:Mark<<Owner<T>as Family<'static>>::Output>{}",
            true,
        ),
        (
            "selected_argument_header_short_missing",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}fn test<'p,T>()where Owner<T>:Family<'p>,u32:Mark<<Owner<T>as Family<'static>>::Output>{}",
            false,
        ),
        (
            "selected_argument_header_short_present",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}fn test<'p,T:'static>()where Owner<T>:Family<'p>,u32:Mark<<Owner<T>as Family<'static>>::Output>{}",
            false,
        ),
        (
            "selected_argument_alias_lifetime",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}type Projected<'p,T>=<Owner<T>as Family<'p>>::Output;fn test<'p,T:'static>()where u32:Mark<Projected<'p,T>>{}",
            true,
        ),
        (
            "selected_argument_equality_owner_missing",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark{type Value;}impl Mark for u32{type Value=u32;}fn bad<T>()where u32:Mark<Value=<Owner<T>as Family<'static>>::Output>{}",
            false,
        ),
        (
            "selected_argument_equality_owner_present",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark{type Value;}impl Mark for u32{type Value=u32;}fn good<T:'static>()where u32:Mark<Value=<Owner<T>as Family<'static>>::Output>{}",
            true,
        ),
        (
            "selected_argument_nested_owner_present",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}fn good<T:'static>()where u32:Mark<Option<(<Owner<T>as Family<'static>>::Output,u32)>>{}",
            true,
        ),
        (
            "selected_argument_impl_owner_present",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}struct Wrap<T>(T);impl<T:'static>Wrap<T>where u32:Mark<<Owner<T>as Family<'static>>::Output>{fn method(){}}",
            true,
        ),
        (
            "selected_argument_trait_owner_missing",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}trait Host<T>where u32:Mark<<Owner<T>as Family<'static>>::Output>{fn method();}",
            false,
        ),
        (
            "selected_argument_trait_owner_present",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<'a,T:'static>Family<'a>for Owner<T>{type Output=u32;}trait Mark<R>{}trait Host<T:'static>where u32:Mark<<Owner<T>as Family<'static>>::Output>{fn method();}",
            true,
        ),
        (
            "selected_argument_trait_wrong_owner_lifetime",
            "struct Owner<T>(T);trait Family<'a>{type Output:'a;}impl<T:'static>Family<'static>for Owner<T>{type Output=u32;}trait Mark<R>{}trait Host<'a,T:'static>where u32:Mark<<Owner<T>as Family<'a>>::Output>{fn method();}",
            false,
        ),
    ] {
        if !case_filter::selected(name) {
            continue;
        }
        let source = format!("{source}fn main(){{}}");
        let path = root.join(format!("{name}.rs"));
        std::fs::write(&path, &source).unwrap();
        let rustc = std::process::Command::new("rustc")
            .args(["--edition=2024", "--emit=metadata"])
            .arg(&path)
            .arg("-o")
            .arg(root.join("case.rmeta"))
            .output()
            .unwrap();
        assert_eq!(
            rustc.status.success(),
            accepted,
            "rustc {name}:{}",
            String::from_utf8_lossy(&rustc.stderr)
        );
        let (_, _, hir) = flux_hir::lower_text(&path, &source);
        let mut errors = hir.diagnostics.clone();
        if errors.is_empty() {
            let typed = flux_mir::check_file(&hir);
            errors.extend(typed.diagnostics.clone());
            if errors.is_empty() {
                errors.extend(flux_mir::build_file(&hir, &typed).diagnostics);
            }
        }
        assert_eq!(errors.is_empty(), accepted, "flux {name}:{errors:?}");
    }
}
