//! Coroutine auto traits describe stored state, independently of output type.
#[test]
fn send_sync_storage_matches_rustc() {
    let prelude = "use std::future::{Future,ready};use std::rc::Rc;use std::cell::Cell;fn send<F:Future+Send>(_:F){}fn sync<F:Future+Sync>(_:F){}";
    let deep_type = (0..12).fold("T".to_owned(), |inner, _| format!("({inner},)"));
    let deep_value = (0..12).fold("x".to_owned(), |inner, _| format!("({inner},)"));
    let deep_send = format!(
        "async fn acquire<T>(x:{deep_type}){{ready(()).await;drop(x)}}fn check<T:Send>(x:T){{send(acquire({deep_value}));}}fn main(){{check(7u32)}}"
    );
    let deep_static = format!(
        "struct Static<T>(T);unsafe impl<T:'static>Send for Static<T>{{}}async fn acquire<T>(x:{deep_type}){{ready(()).await;drop(x)}}fn check<'a>(p:&'a u32){{let x=Static(p);send(acquire({deep_value}));}}fn main(){{}}"
    );
    let cases = [
        ("deep_structural_send", deep_send.as_str(), true),
        ("deep_selected_static_bound", deep_static.as_str(), false),
        ("empty", "fn main(){send(async {});}", true),
        ("rc_output", "fn main(){send(async {Rc::new(7)});}", true),
        (
            "raw_output",
            "fn main(){send(async {std::ptr::null::<u32>()});}",
            true,
        ),
        (
            "dead_rc",
            "fn main(){send(async {{let x=Rc::new(7);let _=*x;}ready(()).await;});}",
            true,
        ),
        (
            "held_rc",
            "fn main(){send(async {let x=Rc::new(7);ready(()).await;*x});}",
            false,
        ),
        (
            "impl_trait_send_async",
            "trait Make{fn make()->impl Future<Output=u32>+Send;}impl Make for (){async fn make()->u32{ready(()).await;7}}fn main(){}",
            true,
        ),
        (
            "impl_trait_send_async_held_rc",
            "trait Make{fn make()->impl Future<Output=u32>+Send;}impl Make for (){async fn make()->u32{let x=Rc::new(7);ready(()).await;*x}}fn main(){}",
            false,
        ),
        (
            "impl_trait_send_explicit",
            "trait Make{fn make()->impl Future<Output=u32>+Send;}impl Make for (){fn make()->impl Future<Output=u32>{async{ready(()).await;7}}}fn main(){}",
            true,
        ),
        (
            "impl_trait_send_explicit_held_rc",
            "trait Make{fn make()->impl Future<Output=u32>+Send;}impl Make for (){fn make()->impl Future<Output=u32>{async{let x=Rc::new(7);ready(()).await;*x}}}fn main(){}",
            false,
        ),
        (
            "impl_trait_send_borrowed",
            "trait Make{fn make<T:Sync>(left:&u32,right:&T)->impl Future<Output=u32>+Send;}impl Make for (){async fn make<T:Sync>(left:&u32,right:&T)->u32{ready(()).await;let _=right;*left}}fn main(){}",
            true,
        ),
        (
            "impl_trait_send_awaits_trait_output",
            "trait Make{fn make<T:Sync>(state:&T)->impl Future<Output=u32>+Send;}struct Wrapper<M>(M);impl<M:Make> Make for Wrapper<M>{async fn make<T:Sync>(state:&T)->u32{M::make(state).await}}fn main(){}",
            true,
        ),
        (
            "impl_trait_send_uses_method_bounds",
            "struct Request(u32);trait Extract<S>{fn extract(req:&mut u32,state:&S)->impl Future<Output=Self>+Send where Self:Sized;}trait Ext{fn extract<'a,E,S>(&'a mut self,state:&'a S)->impl Future<Output=E>+Send+'a where E:Extract<S>+'static,S:Send+Sync;}impl Ext for Request{async fn extract<'a,E,S>(&'a mut self,state:&'a S)->E where E:Extract<S>+'static,S:Send+Sync{let mut parts=self.0;let output=E::extract(&mut parts,state).await;self.0=parts;output}}fn main(){}",
            true,
        ),
        (
            "impl_trait_send_static_only",
            "struct Token<'a>(&'a u32);unsafe impl Send for Token<'static>{}trait Make{fn make(value:Token<'_>)->impl Future<Output=()>+Send;}impl Make for (){async fn make(value:Token<'_>){ready(()).await;drop(value)}}fn main(){}",
            false,
        ),
        (
            "drop_only_rc",
            "fn main(){send(async {let _held=Rc::new(7);ready(()).await;});}",
            false,
        ),
        (
            "held_raw",
            "fn main(){send(async {let x=std::ptr::null::<u32>();ready(()).await;x});}",
            false,
        ),
        (
            "captured_rc_without_await",
            "fn main(){let x=Rc::new(7);send(async move{drop(x)});}",
            false,
        ),
        (
            "generic_capture",
            "fn make<T:Send>(x:T){send(async move{ready(()).await;drop(x)});}fn main(){make(7);}",
            true,
        ),
        (
            "generic_non_send_output",
            "async fn make<T:Default>()->T{T::default()}fn main(){send(make::<Rc<u32>>());}",
            true,
        ),
        (
            "generic_spill",
            "async fn make<T:Default>()->T{let x=T::default();ready(()).await;x}fn main(){send(make::<u32>());}",
            true,
        ),
        (
            "generic_non_send_spill",
            "async fn make<T:Default>()->T{let x=T::default();ready(()).await;x}fn main(){send(make::<Rc<u32>>());}",
            false,
        ),
        (
            "associated_storage_equality",
            "trait Family{type Item;fn make()->Self::Item;}async fn stored<T:Family>(){let value=T::make();ready(()).await;drop(value);}fn check<T:Family<Item=u32>>(){send(stored::<T>());}struct Marker;impl Family for Marker{type Item=u32;fn make()->u32{7}}fn main(){check::<Marker>();}",
            true,
        ),
        (
            "associated_non_send_storage",
            "trait Family{type Item;fn make()->Self::Item;}async fn stored<T:Family>(){let value=T::make();ready(()).await;drop(value);}fn check<T:Family<Item=Rc<u32>>>(){send(stored::<T>());}fn main(){}",
            false,
        ),
        (
            "await_output_uninitialized",
            "struct Z;impl Future for Z{type Output=Rc<u32>;fn poll(self:std::pin::Pin<&mut Self>,_:&mut std::task::Context<'_>)->std::task::Poll<Self::Output>{std::task::Poll::Ready(Rc::new(7))}}fn main(){send(async{Z.await});}",
            true,
        ),
        (
            "cell_output_sync",
            "fn main(){sync(async {Cell::new(7)});}",
            true,
        ),
        (
            "held_cell_not_sync",
            "fn main(){sync(async {let x=Cell::new(7);ready(()).await;x.get()});}",
            false,
        ),
        (
            "captured_cell_not_sync",
            "fn main(){let x=Cell::new(7);sync(async move{x.get()});}",
            false,
        ),
        (
            "shared_cell_not_send",
            "fn main(){let x=Cell::new(7);send(async {x.get()});}",
            false,
        ),
        (
            "mutable_cell_send",
            "fn main(){let mut x=Cell::new(7);let p=&mut x;send(async move {p.set(9)});}",
            true,
        ),
        (
            "static_only_saved_state",
            "struct Token<'a>(&'a u32);unsafe impl Send for Token<'static>{}fn check<'a>(p:&'a u32){send(async move{let value=Token(p);ready(()).await;drop(value)});}fn main(){}",
            false,
        ),
        (
            "static_only_saved_state_behind_box",
            "struct Token<'a>(&'a u32);unsafe impl Send for Token<'static>{}fn check<'a>(p:&'a u32){send(async move{let value=Box::new(Token(p));ready(()).await;drop(value)});}fn main(){}",
            false,
        ),
        (
            "await_erased_send_future",
            "use std::pin::Pin;fn check<'a>(future:Pin<Box<dyn Future<Output=u32>+Send+'a>>)->impl Future<Output=u32>+Send+'a{async move{future.await}}fn main(){}",
            true,
        ),
        (
            "await_erased_future_without_send",
            "use std::pin::Pin;fn check<'a>(future:Pin<Box<dyn Future<Output=u32>+'a>>)->impl Future<Output=u32>+Send+'a{async move{future.await}}fn main(){}",
            false,
        ),
        (
            "await_future_with_inherited_send",
            "use std::pin::Pin;trait Transport:Send{}trait Erased:Future<Output=u32>+Transport{}fn check<'a>(future:Pin<Box<dyn Erased+'a>>)->impl Future<Output=u32>+Send+'a{async move{future.await}}fn main(){}",
            true,
        ),
        (
            "saved_projection_needs_lifetime_specific_send",
            r#"
            struct Item<'a>(&'a u32);
            unsafe impl Send for Item<'static> {}
            struct Items<'a>(Option<&'a u32>);
            impl<'a> Iterator for Items<'a> {
                type Item = Item<'a>;
                fn next(&mut self) -> Option<Self::Item> { self.0.take().map(Item) }
            }
            async fn consume(value: &u32) {
                let mut items = Items(Some(value)).peekable();
                assert!(items.peek().is_some());
                ready(()).await;
                drop(items.next());
            }
            fn check(value: &u32) { send(async move { consume(value).await }); }
            fn main() {}
            "#,
            false,
        ),
        (
            "ambiguous_deferred_send_method",
            "trait A{fn choose(&self){}}trait B{fn choose(&self){}}impl<F:Future+Send>A for F{}impl<F:Future>B for F{}fn main(){let f=async{};f.choose();}",
            false,
        ),
        (
            "unpin_unchanged",
            "fn require<F:Future+Unpin>(_:F){}fn main(){require(async {});}",
            false,
        ),
        (
            "partial_move_retained_sibling",
            "struct Pair{a:Rc<u32>,b:Box<u32>}fn main(){send(async{let p=Pair{a:Rc::new(7),b:Box::new(9)};drop(p.b);ready(()).await;*p.a});}",
            false,
        ),
    ];
    compare_with_rustc("storage", prelude, &cases);
}

/// `impl<T> Send for W<T, T>` needs the same regions in both places, and each
/// region in what a future holds across an `await` may be any.
#[test]
fn repeated_type_parameters_need_equal_regions() {
    let prelude = "use std::future::{Future,ready};use std::ptr::null;struct W<A,B>(*const A,*const B);struct Y<A>(*const A);#[derive(PartialEq,Clone)]struct X<A>(A);trait Tr{}trait Same<T>{}impl<T> Same<T> for T{}fn send<F:Future+Send>(_:F){}";
    let held = |decl: &str, ty: &str, value: &str| {
        format!(
            "{decl}fn check<'a>(p:&'a u32){{send(async move{{let value:{ty}={value};ready(()).await;let _v=(&value,p);}});}}fn main(){{}}"
        )
    };
    let twice = "unsafe impl<T> Send for W<T,T>{}";
    let both = "unsafe impl<A,B> Send for W<A,B>{}";
    let by_trait = "unsafe impl<T:Tr> Send for Y<T>{}impl<T> Tr for W<T,T>{}";
    let equal = "unsafe impl<T:PartialEq> Send for Y<T>{}";
    let two_types = "unsafe impl<T:PartialEq<U>,U> Send for W<Y<T>,Y<U>>{}";
    let cases = [
        (
            "different",
            held(twice, "W<&'a u32,&'static u32>", "W(null(),null())"),
            false,
        ),
        (
            "same_in_two_places",
            held(twice, "W<&'a u32,&'a u32>", "W(null(),null())"),
            false,
        ),
        (
            "without_regions",
            held(twice, "W<u32,u32>", "W(null(),null())"),
            true,
        ),
        (
            "one_parameter_each",
            held(both, "W<&'a u32,&'static u32>", "W(null(),null())"),
            true,
        ),
        (
            "inside_another_type",
            held(
                "unsafe impl<T> Send for Y<W<T,T>>{}",
                "Y<W<&'a u32,&'static u32>>",
                "Y(null())",
            ),
            false,
        ),
        (
            "field",
            held(
                &format!("{twice}struct H<'x>(W<&'x u32,&'static u32>);"),
                "H<'a>",
                "H(W(null(),null()))",
            ),
            false,
        ),
        (
            "field_with_one_region",
            held(
                &format!("{twice}struct H<'x>(W<&'x u32,&'x u32>);"),
                "H<'a>",
                "H(W(null(),null()))",
            ),
            true,
        ),
        (
            "field_with_one_type",
            held(
                &format!("{twice}struct H<A>(W<A,A>);"),
                "H<&'a u32>",
                "H(W(null(),null()))",
            ),
            true,
        ),
        (
            "bound",
            held(by_trait, "Y<W<&'a u32,&'static u32>>", "Y(null())"),
            false,
        ),
        (
            "bound_without_regions",
            held(by_trait, "Y<W<u32,u32>>", "Y(null())"),
            true,
        ),
        (
            "bound_with_argument",
            held(
                "unsafe impl<T:Same<&'static u32>> Send for Y<T>{}",
                "Y<&'a u32>",
                "Y(null())",
            ),
            false,
        ),
        // The impl that `derive(PartialEq)` writes names its parameter twice.
        (
            "derived_bound",
            held(equal, "Y<X<&'a u32>>", "Y(null())"),
            true,
        ),
        (
            "derived_bound_of_pair",
            held(equal, "Y<(X<&'a u32>,X<&'static u32>)>", "Y(null())"),
            true,
        ),
        (
            "derived_bound_between_two",
            held(
                two_types,
                "W<Y<X<&'a u32>>,Y<X<&'static u32>>>",
                "W(null(),null())",
            ),
            false,
        ),
        (
            "awaited_future",
            format!(
                "{twice}async fn inner<'a>(p:&'a u32){{let w:W<&'a u32,&'static u32>=W(null(),null());ready(()).await;let _w=(&w,p);}}fn check<'a>(p:&'a u32){{send(async move{{inner(p).await}});}}fn main(){{}}"
            ),
            false,
        ),
        (
            "generic_function",
            format!(
                "{twice}fn check<A:Send+Copy>(p:A){{send(async move{{let w:W<A,A>=W(null(),null());ready(()).await;let _w=(&w,p);}});}}fn main(){{}}"
            ),
            true,
        ),
    ];
    let cases: Vec<_> = (cases.iter())
        .map(|(name, body, accepted)| (*name, body.as_str(), *accepted))
        .collect();
    compare_with_rustc("repeated", prelude, &cases);
}

/// Checks that rustc and flux both accept each program, or neither does.
fn compare_with_rustc(group: &str, prelude: &str, cases: &[(&str, &str, bool)]) {
    let root = std::env::temp_dir().join(format!("flux-async-{group}-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    for &(name, body, accepted) in cases {
        let source = format!("{prelude}{body}");
        let path = root.join(format!("{name}.rs"));
        std::fs::write(&path, &source).unwrap();
        let reference = std::process::Command::new("rustc")
            .args(["--edition=2024", "--emit=metadata"])
            .arg(&path)
            .arg("-o")
            .arg(root.join(format!("{name}.rmeta")))
            .output()
            .unwrap();
        assert_eq!(
            reference.status.success(),
            accepted,
            "rustc {name}: {}",
            String::from_utf8_lossy(&reference.stderr)
        );
        let (_, _, hir) = flux_hir::lower_text(&path, &source);
        assert!(hir.diagnostics.is_empty(), "{name}: {:?}", hir.diagnostics);
        let typed = flux_mir::check_file(&hir);
        if accepted {
            assert!(
                typed.diagnostics.is_empty(),
                "{name}: {:?}",
                typed.diagnostics
            );
            assert!(
                !typed.sigs.pending_auto_trait_proofs,
                "{name}: unresolved pending flag"
            );
            assert!(
                typed
                    .bodies
                    .iter()
                    .map(|(_, result)| result)
                    .chain(typed.consts.iter().map(|(_, result)| result))
                    .all(|r| r.deferred_auto_traits.is_empty())
            );
            let mir = flux_mir::build_file(&hir, &typed);
            assert!(mir.diagnostics.is_empty(), "{name}: {:?}", mir.diagnostics);
        } else {
            let mut errors = typed.diagnostics.clone();
            if errors.is_empty() {
                errors.extend(flux_mir::build_file(&hir, &typed).diagnostics);
            }
            assert!(!errors.is_empty(), "flux accepted {name}");
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn type_only_proofs_fail_closed_at_build_and_export() {
    let (_, _, hir) = flux_hir::lower_text(
        "pending.rs",
        "fn require<F:std::future::Future+Send>(_:F){}fn main(){require(async{});}",
    );
    let typed = flux_ty::check_file(&hir);
    assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
    assert!(typed.sigs.pending_auto_trait_proofs);
    assert!(
        typed
            .bodies
            .iter()
            .map(|(_, result)| result)
            .any(|r| !r.deferred_auto_traits.is_empty())
    );
    let mir = flux_mir::build_file(&hir, &typed);
    assert!(!mir.diagnostics.is_empty());
    assert!(
        typed
            .sigs
            .encode_flib(&mut flux_hir::flib::Encoder::new())
            .is_err()
    );
    let fork = typed.sigs.fork_for_extension();
    assert!(fork.pending_auto_trait_proofs);
    assert!(
        fork.encode_flib(&mut flux_hir::flib::Encoder::new())
            .is_err()
    );
    let goal = typed
        .bodies
        .iter()
        .flat_map(|(_, result)| result.deferred_auto_traits.iter())
        .next()
        .unwrap();
    let mut proved = flux_mir::check_file(&hir);
    assert!(proved.diagnostics.is_empty(), "{:?}", proved.diagnostics);
    assert!(
        proved
            .sigs
            .coroutine_witnesses
            .values()
            .any(|stored| stored.is_empty())
    );
    assert!(flux_solve::traits::holds(
        &hir.items,
        &proved.sigs,
        &goal.caller_bounds,
        goal.predicate
    ));
    let fork = proved.sigs.fork_for_extension();
    assert_eq!(
        fork.coroutine_witnesses.len(),
        proved.sigs.coroutine_witnesses.len()
    );
    proved.sigs.coroutine_witnesses.clear();
    assert!(
        !flux_solve::traits::holds(
            &hir.items,
            &proved.sigs,
            &goal.caller_bounds,
            goal.predicate
        ),
        "missing witness became an empty proof"
    );
}
