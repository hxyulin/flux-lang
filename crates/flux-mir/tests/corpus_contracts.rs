//! Rustc controls for the selected registry crate compatibility gaps.
fn compare(name: &str, source: &str, accepted: bool) {
    let root = std::env::temp_dir().join(format!("flux-itertools-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("case.rs");
    let source = format!("{source}\nfn main() {{}}\n");
    std::fs::write(&path, &source).unwrap();
    let rustc = std::process::Command::new("rustc")
        .args(["--edition=2024", "--emit=metadata", "--out-dir"])
        .arg(&root)
        .arg(&path)
        .output()
        .unwrap();
    assert_eq!(
        rustc.status.success(),
        accepted,
        "rustc {name}: {}",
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
    assert!(
        errors
            .iter()
            .all(|error| !error.message.contains("internal compiler error")),
        "{name}: {errors:?}"
    );
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(errors.is_empty(), accepted, "flux {name}: {errors:?}");
}
#[test]
fn unsized_callback_place() {
    compare(
        "unsized_callback_place",
        "fn call<A,K,F:FnMut(A)->K+?Sized>(f:&mut F,arg:A)->K{(*f)(arg)}",
        true,
    );
    compare(
        "unsized_callback_move",
        "fn call<F:FnOnce()+?Sized>(f:&mut F){(*f)()}",
        false,
    );
}

#[test]
fn elided_trait_object_arguments() {
    let object = "trait Painter<'a> { fn paint(&mut self, color: &'a u32); }";
    compare(
        "elided_trait_object_return",
        &format!("{object} fn take<'a>(p: &'a mut dyn Painter<'a>) -> &'a mut dyn Painter {{ p }}"),
        true,
    );
    compare(
        "elided_trait_object_impl",
        &format!("{object} trait Marker {{}} impl Marker for &dyn Painter {{}}"),
        false,
    );
    compare(
        "invariant_trait_object_lifetime",
        &format!(
            "{object} fn take<'a, 'b>(p: &'a mut dyn Painter<'b>) -> &'a mut dyn Painter<'static> {{ p }}"
        ),
        false,
    );
}

#[test]
fn associated_variant_keeps_owner_lifetime_when_discarded() {
    compare(
        "associated_variant_discarded",
        r#"
enum Value<'a> { Text(&'a str) }
trait Produce { type Output; fn output(&self); }
struct Producer<'a>(&'a str);
impl<'a> Produce for Producer<'a> {
    type Output = Value<'a>;
    fn output(&self) {
        let text = String::from("temporary");
        let _ = Self::Output::Text(&text);
    }
}
"#,
        false,
    );
}

#[test]
fn associated_method_bound_uses_enclosing_trait_contract() {
    compare(
        "associated_method_static_bound",
        "trait Handler<T: 'static> {} trait Dispatch { type Event: 'static; fn run<A: Handler<Self::Event>>(&self); }",
        true,
    );
    compare(
        "associated_method_missing_static_bound",
        "trait Handler<T: 'static> {} trait Dispatch { type Event; fn run<A: Handler<Self::Event>>(&self); }",
        false,
    );
}

#[test]
fn discarded_try_outputs_keep_trait_requirements() {
    compare(
        "try_output_requires_trait",
        r#"
trait UnitOnly {}
impl UnitOnly for () {}
fn fail<T: UnitOnly>() -> Result<T, u8> { Err(6) }
fn run() -> Result<(), u8> { fail()?; Ok(()) }
"#,
        false,
    );
    compare(
        "plain_result_has_no_never_fallback",
        "fn run() -> Result<(), u8> { Err(6u8); Ok(()) }",
        false,
    );
}

#[test]
fn nested_dyn_iterator_output_keeps_its_bound() {
    compare(
        "nested_dyn_cannot_become_static",
        r#"
use std::fmt::Debug;
fn borrowed<'a>(values: &'a [Box<dyn Debug + 'a>])
    -> Box<dyn Iterator<Item = &'a (dyn Debug + 'static)> + 'a> {
    Box::new(values.iter().map(|value| value.as_ref()))
}
"#,
        false,
    );
}

#[test]
fn ordinary_const_arguments_during_legacy_collection() {
    compare(
        "ordinary_const_arguments_during_legacy_collection",
        "fn size<const N:usize>()->usize{N} fn call()->usize{size::<{1+2}>()} macro_rules! call{()=>{size::<{2+3}>()}} fn expanded()->usize{call!()}",
        true,
    );
}
#[test]
fn comparator_key_forwarding() {
    compare(
        "comparator_key_forwarding",
        r#"
use std::cmp::Ordering;
fn helper<I,K,F,C>(_:I,_:F,_:C)where I:Iterator,F:FnMut(&I::Item)->K,C:FnMut(&I::Item,&I::Item,&K,&K)->Ordering{}
fn outer<I:Iterator,K:Ord,F:FnMut(&I::Item)->K>(it:I,key:F){helper(it,key,|_,_,a,b|a.cmp(b));}
"#,
        true,
    );
}
#[test]
fn iterator_output_only_parameter() {
    compare(
        "iterator_output_only_parameter",
        r#"
use std::iter::Fuse;
trait Has<I:Iterator>{type Combination:Iterator<Item=Self>;}
struct Pair<I:Iterator>(I);
impl<I,A>Iterator for Pair<I>where I:Iterator<Item=A>+Clone,A:Clone{type Item=(A,A);fn next(&mut self)->Option<Self::Item>{None}}
impl<I,A>Has<I>for(A,A)where I:Iterator<Item=A>+Clone,I::Item:Clone{type Combination=Pair<Fuse<I>>;}
"#,
        true,
    );
}

#[test]
fn associated_output_reference_contract() {
    compare(
        "associated_output_reference_contract",
        r#"
trait Family<'a>: 'static { type Output: 'a; }
struct Wrap<Y>(Y);
impl<Y:for<'a>Family<'a>>Wrap<Y>{fn get<'a>(&'a self)->&'a <Y as Family<'a>>::Output{loop{}}}
impl<T:?Sized,Y>AsRef<T>for Wrap<Y>where Y:for<'a>Family<'a>,for<'a><Y as Family<'a>>::Output:AsRef<T>{fn as_ref(&self)->&T{self.get().as_ref()}}
"#,
        true,
    );
}

#[test]
fn bound_dependent_pointer_output() {
    compare(
        "bound_dependent_pointer_output",
        r#"
trait Family<'a>: 'static { type Output: 'a; }
fn forward<'a,Y:for<'s>Family<'s>>(f:for<'s>fn(&'s u32)-><Y as Family<'s>>::Output, value:&'a u32)-><Y as Family<'a>>::Output{f(value)}
"#,
        true,
    );
    compare(
        "unconstrained_pointer_output",
        r#"
trait Family<'a> { type Output; }
type Bad<Y:for<'a>Family<'a>>=for<'a>fn()-><Y as Family<'a>>::Output;
"#,
        false,
    );
    compare(
        "noninjective_pointer_input",
        r#"
trait Family<'a> { type Output; }
type Bad<Y:for<'a>Family<'a>>=for<'a>fn(<Y as Family<'a>>::Output)->&'a ();
"#,
        false,
    );
}

#[test]
fn mutable_associated_reference_cast() {
    compare(
        "mutable_reference_cast",
        r#"
fn change<'a,T:'static,F:for<'b>FnOnce(&'b mut &'a T)>(value:&'a mut &'static T,f:F){let out=unsafe{&mut *(value as *mut &'static T as *mut &'a T)};f(out)}
"#,
        true,
    );
    compare(
        "mutable_associated_reference_cast",
        r#"
trait Family<'a>: 'static{type Output:'a;fn change<F:for<'b>FnOnce(&'b mut Self::Output)>(&'a mut self,f:F);}
impl<'a,T:'static>Family<'a>for &'static T{type Output=&'a T;fn change<F:for<'b>FnOnce(&'b mut Self::Output)>(&'a mut self,f:F){let out=unsafe{&mut *(self as *mut Self as *mut Self::Output)};f(out)}}
"#,
        true,
    );
}
#[test]
fn inferred_projection_owner_on_associated_call() {
    compare(
        "inferred_projection_owner_on_associated_call",
        r#"
trait Family<'a>: 'static {type Output:'a;}
trait FromBorrow<'a,T:?Sized>{fn borrow(value:&'a T)->Self;}
fn build<Y:for<'a>Family<'a>,T:?Sized,F>(_:&T,_:F)where F:for<'a>FnOnce(&'a T)-><Y as Family<'a>>::Output{}
fn outer<Y,T:?Sized>(value:&T)where Y:for<'a>Family<'a>,for<'a><Y as Family<'a>>::Output:FromBorrow<'a,T>{build::<Y,T,_>(value,|x|<Y as Family>::Output::borrow(x))}
"#,
        true,
    );
}

#[test]
fn aggregate_family_output_bounds() {
    compare(
        "aggregate_family_output_bounds",
        r#"
trait Family<'a>:'static{type Output:'a;}
impl<'a,T:for<'b>Family<'b>>Family<'a>for Option<T>{type Output=Option<<T as Family<'a>>::Output>;}
impl<'a,T:for<'b>Family<'b>,U:for<'b>Family<'b>>Family<'a>for(T,U){type Output=(<T as Family<'a>>::Output,<U as Family<'a>>::Output);}
"#,
        true,
    );
    compare(
        "aggregate_static_output",
        r#"
trait Family<'a>{type Output:'static;}
impl<'a,T:for<'b>Family<'b>>Family<'a>for Option<T>{type Output=Option<<T as Family<'a>>::Output>;}
"#,
        true,
    );
}
#[test]
fn ranked_family_impl_headers() {
    compare(
        "ranked_family_impl_headers",
        r#"
trait Family<'a>:'static{type Output:'a;}
struct Wrap<Y:for<'a>Family<'a>>(Y);
impl<Y:for<'a>Family<'a>>PartialEq for Wrap<Y>where for<'a><Y as Family<'a>>::Output:PartialEq{fn eq(&self,_:&Self)->bool{true}}
impl<Y:for<'a>Family<'a>>Eq for Wrap<Y>where for<'a><Y as Family<'a>>::Output:Eq{}
impl<Y:for<'a>Family<'a>>PartialOrd for Wrap<Y>where for<'a><Y as Family<'a>>::Output:PartialOrd{fn partial_cmp(&self,_:&Self)->Option<std::cmp::Ordering>{None}}
impl<Y:for<'a>Family<'a>>Ord for Wrap<Y>where for<'a><Y as Family<'a>>::Output:Ord{fn cmp(&self,_:&Self)->std::cmp::Ordering{std::cmp::Ordering::Equal}}
trait Borrow<'a>:'a{}
impl<Y>Wrap<Y>where Y:for<'a>Family<'a>,for<'a><Y as Family<'a>>::Output:Borrow<'a>{}
"#,
        true,
    );
}

#[test]
fn const_arguments_do_not_store_borrows() {
    compare(
        "const_arguments_do_not_store_borrows",
        r#"
trait Static: 'static {}
struct Bytes<const N:usize>([u8;N]);
impl<const N:usize>Static for Bytes<N>{}
fn keep<const N:usize>(b:Bytes<N>)->Box<dyn std::any::Any>{Box::new(b)}
"#,
        true,
    );
    compare(
        "type_arguments_still_store_borrows",
        r#"
trait Static: 'static {}
struct Bytes<T,const N:usize>([T;N]);
impl<T,const N:usize>Static for Bytes<T,N>{}
"#,
        false,
    );
}
#[test]
fn union_field_implied_copy() {
    compare(
        "union_field_implied_copy",
        "trait Bits where Self:Copy{} union Storage<T:Bits>{value:T,byte:u8}",
        true,
    );
    compare(
        "union_field_missing_copy",
        "trait Bits{} union Storage<T:Bits>{value:T,byte:u8}",
        false,
    );
}

#[test]
fn associated_storage_static_bound() {
    compare(
        "associated_storage_static_bound",
        r#"
trait Bytes:Copy+'static{}
trait Convert:Copy{type Stored:Bytes;}
struct Slice<T:Convert>([T::Stored]);
trait Static:'static{}
impl<T:Convert+'static>Static for Slice<T>{}
"#,
        true,
    );
    compare(
        "associated_storage_missing_static",
        r#"
trait Convert{type Stored;}
struct Slice<T:Convert>([T::Stored]);
trait Static:'static{}
impl<T:Convert>Static for Slice<T>{}
"#,
        false,
    );
}

#[test]
fn fieldless_enum_const_transmutes() {
    compare(
        "enum_const_transmute",
        r#"
#[repr(u8)]#[derive(Copy,Clone)]enum Byte{A=0xEF,B=0xBD}
const X:Byte=unsafe{std::mem::transmute(0xEFu8)};
const Y:u8=unsafe{std::mem::transmute(X)};
const Z:[Byte;2]=unsafe{std::mem::transmute([0xEFu8,0xBDu8])};
const _:()={assert!(Y==0xEF);assert!(Z[1]as u8==0xBD);};
#[repr(i16)]enum Signed{A=-7,B=513}
const S:Signed=unsafe{std::mem::transmute(-7i16)};
const _:()=assert!(S as i16 == -7);
"#,
        true,
    );
    compare(
        "invalid_enum_const_transmute",
        r#"
#[repr(u8)]enum Byte{A=1,B=3}const X:Byte=unsafe{std::mem::transmute(2u8)};
"#,
        false,
    );
}

#[test]
fn explicit_associated_body_type_arguments() {
    compare(
        "explicit_associated_body_type_arguments",
        r#"
trait Family<'a>:'static{type Output:'a;fn view(&'a self)->&'a Self::Output;}
struct View<'a>(&'a str);
impl<'a>Family<'a>for View<'static>{type Output=View<'a>;fn view(&'a self)->&'a Self::Output{unsafe{std::mem::transmute::<&'a Self,&'a Self::Output>(self)}}}
"#,
        true,
    );
}

#[test]
fn trait_parameter_static_contract_in_default_method() {
    compare(
        "trait_parameter_static_contract_in_default_method",
        r#"
trait Value:Copy+'static{}
struct View<'a,T:Value>(&'a [T]);
enum Kind{Fast,Small}
trait Seal{}
trait Access<'a,T:Value>:Seal{const KIND:Kind;fn view(&self)->&View<'a,T>;fn first(&self)->T{self.view().0[0]}}
"#,
        true,
    );
    compare(
        "missing_trait_parameter_static_contract",
        r#"
trait Value:Copy{}
struct View<'a,T:Value>(&'a [T]);
trait Access<'a,T:Value>{fn view(&self)->&View<'a,T>;fn boxed(&self)->Box<dyn std::any::Any>{Box::new(self.view().0[0])}}
"#,
        false,
    );
}

#[test]
fn cast_lifetime_annotations() {
    compare(
        "aggregate_cast_lifetimes",
        "struct View<'a>(&'a u8);fn cast<'a>(v:View<'a>)->View<'a>{v as View<'a>}",
        true,
    );
    compare(
        "aggregate_cast_lifetime_escape",
        "struct View<'a>(&'a u8);fn cast<'a>(v:View<'a>)->View<'static>{v as View<'static>}",
        false,
    );
    compare(
        "reference_cast_lifetime_escape",
        "fn cast<'a>(v:&'a u8)->&'static u8{v as &'static u8}",
        false,
    );
    compare(
        "box_cannot_add_auto_traits",
        "fn cast(v:Box<dyn std::any::Any>)->Box<dyn std::any::Any+Send>{v as Box<dyn std::any::Any+Send>}",
        false,
    );
}

#[test]
fn explicit_trait_type_argument_regions() {
    compare(
        "explicit_trait_type_argument_regions",
        r#"
struct Wrap<'a>(&'a u8);
fn forward<'a>(v:Wrap<'a>)->Wrap<'a>{<Wrap<'a> as From<Wrap<'a>>>::from(v)}
"#,
        true,
    );
    compare(
        "explicit_trait_type_argument_escape",
        r#"
struct Wrap<'a>(&'a u8);
fn forward<'a>(v:Wrap<'a>)->Wrap<'static>{<Wrap<'static> as From<Wrap<'static>>>::from(v)}
"#,
        false,
    );
}

#[test]
fn borrowed_stored_family_output() {
    compare(
        "borrowed_stored_family_output",
        r#"
trait Data<'a>{fn text(&self)->&str;}
trait Lookup<'a>{type Data:Data<'a>;}
struct Span<'a,R:Lookup<'a>>{owner:&'a R,data:R::Data}
impl<'a,R:Lookup<'a>>Span<'a,R>{fn text(&self)->&str{self.data.text()}}
"#,
        true,
    );
    compare(
        "borrowed_stored_family_output_escape",
        r#"
trait Data<'a>{fn text(&self)->&str;}
trait Lookup<'a>{type Data:Data<'a>;}
struct Span<'a,R:Lookup<'a>>{owner:&'a R,data:R::Data}
impl<'a,R:Lookup<'a>>Span<'a,R>{fn text(&self)->&'static str{self.data.text()}}
"#,
        false,
    );
}

#[test]
fn family_reference_forwarding() {
    compare(
        "family_reference_forwarding",
        r#"
trait Family<'a>:'static{type Output:'a;fn transform(&'a self)->&'a Self::Output;}
struct Wrap<Y:for<'a>Family<'a>>(Y);
impl<Y:for<'a>Family<'a>>Wrap<Y>{fn get<'a>(&'a self)->&'a <Y as Family<'a>>::Output{self.0.transform()}}
"#,
        true,
    );
}

#[test]
fn stored_family_facts_keep_owner_lifetimes() {
    compare(
        "stored_family_facts_keep_owner_lifetimes",
        r#"
trait Lookup<'a>{type Data;}
trait Tag{} impl<T>Tag for T{}
fn bad<'a,'b,'s,R>(_:&'s <R as Lookup<'a>>::Data,other:<R as Lookup<'b>>::Data)->Box<dyn Tag+'s>
where R:Lookup<'a>+Lookup<'b>{Box::new(other)}
"#,
        false,
    );
}

#[test]
fn target_proc_macro_auto_traits_and_surface() {
    for name in [
        "TokenStream",
        "Span",
        "Group",
        "Ident",
        "Punct",
        "Literal",
        "LexError",
        "token_stream::IntoIter",
    ] {
        compare(
            &format!("proc_macro_send_{}", name.replace("::", "_")),
            &format!(
                "extern crate proc_macro;fn require<T:Send>(){{}}fn check(){{require::<proc_macro::{name}>();}}"
            ),
            false,
        );
        compare(
            &format!("proc_macro_sync_{}", name.replace("::", "_")),
            &format!(
                "extern crate proc_macro;fn require<T:Sync>(){{}}fn check(){{require::<proc_macro::{name}>();}}"
            ),
            false,
        );
    }
    compare(
        "target_proc_macro_no_host_bridge",
        "extern crate proc_macro;fn check(){proc_macro::__flux_enter_host();}",
        false,
    );
    compare(
        "target_proc_macro_no_default_span",
        "extern crate proc_macro;fn check(){let _:proc_macro::Span=Default::default();}",
        false,
    );
    compare(
        "target_proc_macro_span_queries",
        "extern crate proc_macro;fn check(s:proc_macro::Span){let _:usize=s.line();let _:usize=s.column();let _:String=s.file();let _:Option<std::path::PathBuf>=s.local_file();let _:proc_macro::Span=s.start();let _:proc_macro::Span=s.end();}",
        true,
    );
}

#[test]
fn closed_inline_constant_frames() {
    compare(
        "closed_inline_constant_frames",
        r#"
const fn double(x:u32)->u32{x*2}
fn values()->&'static[u32]{const{&[double(7),double(11)]}}
fn generic<T>()->&'static[u32]{const{&[double(13)]}}
fn nested()->u32{const{let mut values=[double(2),const{double(3)}];values[0]+=1;values[0]+values[1]}}
fn generic_value<const N:usize>()->usize{const{N+1}}
"#,
        true,
    );
    compare(
        "inline_constant_local_escape",
        "fn bad()->&'static u32{const{let x=7;&x}}",
        false,
    );
    compare(
        "inline_constant_callback_requires_static",
        "fn callback<T:'static>(){}fn bad<T>()->&'static fn(){&{let f:fn()=callback::<T>;f}}",
        false,
    );
    compare(
        "inline_constant_overflow",
        "fn bad()->u8{const{let x=255u8;x+1}}",
        true,
    );
    compare(
        "inline_constant_panic",
        "fn bad()->u8{const{panic!(\"bad\")}}",
        true,
    );
    compare(
        "inline_constant_interior_borrow",
        "fn bad()->&'static std::cell::Cell<u8>{const{&std::cell::Cell::new(7)}}",
        false,
    );
}

#[test]
fn borrowed_iterator_family_contract() {
    compare(
        "borrowed_iterator_family_contract",
        r#"
trait Store<'a,K:'a,V:'a>{type Iter:Iterator<Item=(&'a K,&'a V)>+'a;}
struct Map<K,V,S>(K,V,S);
impl<'a,K,V,S>IntoIterator for &'a Map<K,V,S>where S:Store<'a,K,V>{type Item=(&'a K,&'a V);type IntoIter=S::Iter;fn into_iter(self)->Self::IntoIter{loop{}}}
"#,
        true,
    );
}

#[test]
fn borrowed_iterator_family_cannot_strengthen_output() {
    compare(
        "borrowed_iterator_family_static",
        r#"
trait Store<'a>{type Iter:Iterator<Item=&'a u8>+'a;}
struct Map<S>(S);
impl<'a,S>IntoIterator for &'a Map<S>where S:Store<'a>{type Item=&'static u8;type IntoIter=S::Iter;fn into_iter(self)->Self::IntoIter{loop{}}}
"#,
        false,
    );
    compare(
        "borrowed_iterator_family_other_owner",
        r#"
trait Store<'a>{type Iter:Iterator<Item=&'a u8>+'a;}
struct Map<'b,S>(&'b (),S);
impl<'a,'b,S>IntoIterator for &'a Map<'b,S>where S:Store<'b>{type Item=&'a u8;type IntoIter=S::Iter;fn into_iter(self)->Self::IntoIter{loop{}}}
"#,
        false,
    );
}

#[test]
fn nested_opaque_output_retains_captures() {
    let views = "fn views<'a>(xs:&'a[&'a[u8]])->impl Iterator<Item=impl AsRef<[u8]>+'a>+'a{xs.iter().copied()}";
    compare(
        "nested_opaque_item_retains_captures",
        &format!(
            "{views}fn first<'a>(xs:&'a[&'a[u8]])->impl AsRef<[u8]>+'a{{views(xs).next().unwrap()}}"
        ),
        true,
    );
    compare(
        "nested_opaque_item_cannot_strengthen_lifetime",
        &format!(
            "{views}fn first(xs:&[&[u8]])->impl AsRef<[u8]>+'static{{views(xs).next().unwrap()}}"
        ),
        false,
    );
    compare(
        "nested_opaque_item_cannot_escape_local_storage",
        &format!(
            "{views}fn first()->impl AsRef<[u8]>{{let local=[1];views(&[&local]).next().unwrap()}}"
        ),
        false,
    );
    compare(
        "nested_opaque_item_requires_its_own_bound",
        "fn values()->impl Iterator<Item=impl AsRef<[u8]>>{[7u8].into_iter()}",
        false,
    );
}

#[test]
fn associated_enum_unit_variant() {
    compare(
        "associated_enum_unit_variant",
        r#"
enum Error<T>{Invalid,Data(T)}trait Convert{type Error;fn convert()->Self::Error;}
struct Value;impl Convert for Value{type Error=Error<u32>;fn convert()->Self::Error{Self::Error::Invalid}}
"#,
        true,
    );
    compare(
        "associated_enum_missing_variant",
        r#"
enum Error{Invalid}trait Convert{type Error;fn convert()->Self::Error;}
struct Value;impl Convert for Value{type Error=Error;fn convert()->Self::Error{Self::Error::Missing}}
"#,
        false,
    );
}

#[test]
fn tuple_assignment_has_no_pattern_ergonomics() {
    compare(
        "tuple_assignment_borrowed",
        "fn bad(){let(mut a,mut b)=(&0u8,&1u8);(a,b)=&(2,3);}",
        false,
    );
    compare(
        "tuple_assignment_nested_borrowed",
        "fn bad(){let(mut a,mut b)=(0u8,&1u8);(a,(b,))=(2,&(3,));}",
        false,
    );
    compare(
        "tuple_assignment_immutable",
        "fn bad(){let(a,mut b)=(0,1);(a,b)=(2,3);}",
        false,
    );
    compare(
        "tuple_assignment_move",
        "fn bad(){let mut a=String::new();let x=String::from(\"x\");(a,_)=(x,0);let _=x.len();}",
        false,
    );
    compare(
        "tuple_assignment_swap",
        "fn swap(){let(mut a,mut b)=(String::from(\"a\"),String::from(\"b\"));(a,b)=(b,a);}",
        true,
    );
}

#[test]
fn higher_ranked_associated_output_bound() {
    compare(
        "higher_ranked_associated_output_bound",
        r#"
trait Family<'a>:'static{type Output:'a;fn view(&'a self)->&'a Self::Output;}
trait Marker:'static{type Data:for<'a>Family<'a>;}
struct Wrap<M:Marker>(M::Data);
impl<M:Marker>Wrap<M>{fn get<'a>(&'a self)->&'a <M::Data as Family<'a>>::Output{self.0.view()}}
"#,
        true,
    );
    compare(
        "higher_ranked_output_impl",
        r#"
trait Family<'a>{}trait Marker{type Data:for<'a>Family<'a>;}
struct All;impl<'a>Family<'a>for All{}impl Marker for(){type Data=All;}
"#,
        true,
    );
    compare(
        "higher_ranked_output_static_impl",
        r#"
trait Family<'a>{}trait Marker{type Data:for<'a>Family<'a>;}
struct OnlyStatic;impl Family<'static>for OnlyStatic{}impl Marker for(){type Data=OnlyStatic;}
"#,
        false,
    );
}

#[test]
fn higher_ranked_output_keeps_each_bound_occurrence() {
    compare(
        "higher_ranked_output_after_static",
        r#"
trait Family<'a>{}trait Marker{type Data:Family<'static>+for<'a>Family<'a>;}
struct OnlyStatic;impl Family<'static>for OnlyStatic{}impl Marker for(){type Data=OnlyStatic;}
"#,
        false,
    );
}

#[test]
fn nongeneric_constant_projection_type_is_normalized() {
    compare(
        "nongeneric_constant_projection_type",
        r#"
trait Marker{type Data;}struct Data{field:u32}struct M;impl Marker for M{type Data=Data;}
struct Baked;impl Baked{const DATA:&'static <M as Marker>::Data=&Data{field:7};}
const DATA:&'static <M as Marker>::Data=&Data{field:11};
fn fields()->u32{Baked::DATA.field+DATA.field}
"#,
        true,
    );
}

#[test]
fn concrete_associated_family_debug_bound() {
    compare(
        "concrete_associated_family_debug_bound",
        r#"
use std::marker::PhantomData;
trait Family<'a>:'static{type Output:'a;}
trait Marker:'static{type Data:for<'a>Family<'a>;}
#[derive(Debug)]struct Data<'a>(&'a str);
impl<'a>Family<'a> for Data<'static>{type Output=Data<'a>;}
struct M;impl Marker for M{type Data=Data<'static>;}
struct Wrap<M:Marker>(PhantomData<M>);
impl<M:Marker>std::fmt::Debug for Wrap<M>where for<'a>&'a <M::Data as Family<'a>>::Output:std::fmt::Debug{fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{f.write_str("wrap")}}
#[derive(Debug)]struct Holder{data:Wrap<M>}
"#,
        true,
    );
}

#[test]
fn higher_ranked_associated_output_equality() {
    compare(
        "higher_ranked_associated_output_equality",
        r#"
trait Family<'a>:'static{type Output:'a;fn view(&'a self)->&'a Self::Output;}
trait Marker:'static{type Data:for<'a>Family<'a,Output=Self::Borrowed<'a>>;type Borrowed<'a>:'a;}
struct Wrap<M:Marker>(M::Data);
impl<M:Marker>Wrap<M>{fn get<'a>(&'a self)->&'a M::Borrowed<'a>{self.0.view()}}
"#,
        true,
    );
    compare(
        "higher_ranked_associated_equality_static_escape",
        r#"
trait Family<'a>:'static{type Output:'a;fn view(&'a self)->&'a Self::Output;}
trait Marker:'static{type Data:for<'a>Family<'a,Output=Self::Borrowed<'a>>;type Borrowed<'a>:'a;}
struct Wrap<M:Marker>(M::Data);
impl<M:Marker>Wrap<M>{fn get<'a>(&'a self)->&'static M::Borrowed<'a>{self.0.view()}}
"#,
        false,
    );
}

#[test]
fn higher_ranked_associated_equality_impl_contract() {
    compare(
        "higher_ranked_associated_equality_impl",
        r#"
trait Family<'a>{type Output;}
trait Marker{type Data:for<'a>Family<'a,Output=Self::Borrowed<'a>>;type Borrowed<'a>;}
struct Data;impl<'a>Family<'a>for Data{type Output=&'a u32;}
impl Marker for(){type Data=Data;type Borrowed<'a>=&'a u32;}
"#,
        true,
    );
    compare(
        "higher_ranked_associated_equality_wrong_impl",
        r#"
trait Family<'a>{type Output;}
trait Marker{type Data:for<'a>Family<'a,Output=Self::Borrowed<'a>>;type Borrowed<'a>;}
struct Data;impl<'a>Family<'a>for Data{type Output=&'static u32;}
impl Marker for(){type Data=Data;type Borrowed<'a>=&'a u32;}
"#,
        false,
    );
}

#[test]
fn associated_equality_through_supertrait_output() {
    compare(
        "associated_equality_through_supertrait_output",
        r#"
trait Data{type Value;}trait Marker:Data{}
trait Property{type Marker:Marker<Value=View<'static>>;}
struct View<'a>(&'a str);
fn accept<M:Data<Value=View<'static>>>(){}
fn forward<P:Property>(){accept::<P::Marker>();}
"#,
        true,
    );
}
#[test]
fn static_associated_output_is_independent_of_owner() {
    compare(
        "static_associated_output_is_independent_of_owner",
        r#"
trait Value:'static{}impl<T:'static>Value for T{}
trait Family<'a>{type Output:Value;}
fn boxed<'a,T:Family<'a>>(x:<T as Family<'a>>::Output)->Box<dyn Value>{Box::new(x)}
"#,
        true,
    );
}

#[test]
fn gat_output_can_outlive_its_complete_inputs() {
    compare(
        "gat_output_can_outlive_inputs",
        r#"
trait Marker:'static{type Borrowed<'a>;fn get<'a>(&'a self)->&'a Self::Borrowed<'a>;}
fn forward<'a,T:Marker>(x:&'a T)->&'a T::Borrowed<'a>{x.get()}
"#,
        true,
    );
    compare(
        "gat_output_cannot_escape_inputs",
        r#"
trait Marker:'static{type Borrowed<'a>;fn get<'a>(&'a self)->&'a Self::Borrowed<'a>;}
fn forward<'a,T:Marker>(x:&'a T)->&'static T::Borrowed<'a>{x.get()}
"#,
        false,
    );
}

#[test]
fn static_gat_default_constructor() {
    let source = "trait Marker:'static{type Borrowed<'a>;}struct View<'a,M:Marker>{data:&'a M::Borrowed<'a>}impl<M:Marker>View<'static,M>{fn new()->Self{loop{}}}impl<M:Marker>Default for View<'static,M>{fn default()->Self{Self::new()}}";
    compare("static_gat_default_constructor", source, true);
}

#[test]
fn explicit_early_function_lifetimes() {
    compare(
        "explicit_early_function_lifetimes",
        "fn first<'a:'a>(x:&'a u8)->&'a u8{x}fn forward<'s>(x:&'s u8)->&'s u8{first::<'s>(x)}",
        true,
    );
    compare(
        "explicit_early_function_static_escape",
        "fn first<'a:'a>(x:&'a u8)->&'a u8{x}fn bad<'s>(x:&'s u8)->&'static u8{first::<'static>(x)}",
        false,
    );
    compare(
        "explicit_late_function_lifetime",
        "fn first<'a>(x:&'a u8)->&'a u8{x}fn bad<'s>(x:&'s u8)->&'s u8{first::<'s>(x)}",
        false,
    );
    compare(
        "explicit_early_lifetime_count",
        "fn first<'a:'a>(x:&'a u8)->&'a u8{x}fn bad<'s>(x:&'s u8)->&'s u8{first::<'s,'s>(x)}",
        false,
    );
}

#[test]
fn associated_constant_selected_storage() {
    compare(
        "associated_constant_selected_storage",
        r#"
trait Family<'a>:'static{type Output:'a;}
struct Data<'a>(&'a u8);
impl<'a>Family<'a>for Data<'static>{type Output=Data<'a>;}
trait Named{
 type Owned:'static+for<'a>Family<'a,Output=Self::Borrowed<'a>>;
 type Borrowed<'a>:'a;
 const SINGLETON:&'static Self::Borrowed<'static>;
 fn identity<'a>(value:&'a <Self::Owned as Family<'a>>::Output)->&'a Self::Borrowed<'a>;
}
struct Concrete;
impl Named for Concrete{
 type Owned=Data<'static>;
 type Borrowed<'a>=Data<'a>;
 const SINGLETON:&'static Self::Owned=&Data(&7);
 fn identity<'a>(value:&'a Data<'a>)->&'a Self::Borrowed<'a>{value}
}
"#,
        true,
    );
}

#[test]
fn static_associated_storage_keeps_sync_requirement() {
    compare(
        "static_associated_storage_sync",
        "trait M{type Data;}struct Marker;impl M for Marker{type Data=std::cell::Cell<u8>;}static S:<Marker as M>::Data=std::cell::Cell::new(7);",
        false,
    );
}

#[test]
fn quantified_object_output() {
    compare(
        "quantified_object_output",
        r#"
trait Lending<'a>{type Output:'a;fn get(&'a self)->Self::Output;}
struct Value(u8);
impl<'a>Lending<'a>for Value{type Output=&'a u8;fn get(&'a self)->&'a u8{&self.0}}
fn erase(value:&Value)->&dyn for<'a>Lending<'a,Output=&'a u8>{value}
fn read<'s>(value:&'s dyn for<'a>Lending<'a,Output=&'a u8>)->&'s u8{value.get()}
"#,
        true,
    );
    compare(
        "quantified_object_static_impl",
        r#"
trait Lending<'a>{type Output:'a;fn get(&'a self)->Self::Output;}
struct Value;
impl Lending<'static>for Value{type Output=&'static u8;fn get(&'static self)->&'static u8{&7}}
fn erase(value:&Value)->&dyn for<'a>Lending<'a,Output=&'a u8>{value}
"#,
        false,
    );
    compare(
        "quantified_object_static_equality",
        r#"
trait Lending<'a>{type Output:'a;fn get(&'a self)->Self::Output;}
struct Value;
impl<'a>Lending<'a>for Value{type Output=&'static u8;fn get(&'a self)->&'static u8{&7}}
fn erase(value:&Value)->&dyn for<'a>Lending<'a,Output=&'a u8>{value}
"#,
        false,
    );
}

#[test]
fn quantified_object_nested_writer_and_capture() {
    compare(
        "quantified_object_nested_writer",
        r#"
use std::io::Write;
trait Maker<'a>{type Writer:Write+'a;fn make(&'a self)->Self::Writer;}
struct Value;
impl<'a>Maker<'a>for Value{type Writer=Box<dyn Write+'a>;fn make(&'a self)->Self::Writer{Box::new(Vec::<u8>::new())}}
fn erase(value:&Value)->&dyn for<'a>Maker<'a,Writer=Box<dyn Write+'a>>{value}
fn write(value:&dyn for<'a>Maker<'a,Writer=Box<dyn Write+'a>>){value.make().write_all(b"x").unwrap();}
"#,
        true,
    );
    compare(
        "quantified_object_capture",
        r#"
trait Pair<'a>{type Output;fn pair(&'a self)->Self::Output;}
fn useit<'s>(value:&(dyn for<'a>Pair<'a,Output=(&'a u8,&'s u8)>+'s))->&'s u8{value.pair().1}
"#,
        true,
    );
    compare(
        "quantified_object_capture_escape",
        r#"
trait Pair<'a>{type Output;fn pair(&'a self)->Self::Output;}
fn useit<'s>(value:&(dyn for<'a>Pair<'a,Output=(&'a u8,&'s u8)>+'s))->&'static u8{value.pair().1}
"#,
        false,
    );
}

#[test]
fn conditional_nested_guard_drop() {
    compare(
        "conditional_nested_guard_drop",
        r#"
struct Resource(std::sync::RwLock<u8>);
struct Guard<'a>(std::sync::RwLockWriteGuard<'a,u8>);
fn check(flag:bool){let value=Resource(std::sync::RwLock::new(7));let guard=Guard(value.0.write().unwrap());if flag{drop(guard);drop(value);}}
"#,
        true,
    );
    compare(
        "conditional_guard_still_borrows",
        r#"
struct Resource(std::sync::RwLock<u8>);
struct Guard<'a>(std::sync::RwLockWriteGuard<'a,u8>);
fn check(flag:bool){let value=Resource(std::sync::RwLock::new(7));let guard=Guard(value.0.write().unwrap());if flag{drop(value);}drop(guard);}
"#,
        false,
    );
}

#[test]
fn auto_trait_projected_field_method() {
    compare(
        "auto_trait_projected_field_method",
        r#"
trait Array{type Item;}impl<T,const N:usize>Array for[T;N]{type Item=T;}
struct Storage<A:Array>(std::marker::PhantomData<A::Item>);
trait Ready{fn ready(&self){}}impl<T:Sync>Ready for T{}
fn check(value:Storage<[u8;8]>){value.ready();}
"#,
        true,
    );
    compare(
        "auto_trait_projected_field_not_sync",
        r#"
trait Array{type Item;}impl<T,const N:usize>Array for[T;N]{type Item=T;}
struct Storage<A:Array>(std::marker::PhantomData<A::Item>);
trait Ready{fn ready(&self){}}impl<T:Sync>Ready for T{}
fn check(value:Storage<[std::cell::Cell<u8>;8]>){value.ready();}
"#,
        false,
    );
}

#[test]
fn lifetime_proof_can_change_finite_impl_path() {
    compare(
        "lifetime_proof_finite_path",
        r#"
trait Mark<'a>{}
struct A;struct B;struct Base;struct Small;
struct Wrap<L,T>(L,T);
impl<'a,L,T:Mark<'a>>Mark<'a>for Wrap<L,T>{}
impl<'a>Mark<'a>for Base{}
impl<'a>Mark<'a>for Small where Wrap<B,Wrap<B,Wrap<B,Base>>>:Mark<'a>{}
fn require<'a,T:Mark<'a>>(_: &'a T){}
fn check<'a>(value:&'a Wrap<A,Small>){require(value);}
"#,
        true,
    );
}

#[test]
fn inherited_binding_for_explicit_self_argument() {
    compare(
        "inherited_self_binding",
        r#"
trait Checked: Sized+std::ops::Add<Self> {}
fn add<T:Checked<Output=T>>(a:T,b:T)->T{a+b}
trait First<A,B>{type Out;}
trait Second<A,B>:First<B,A>{}
fn reordered<T:Second<u8,u16,Out=u32>>(x:<T as First<u16,u8>>::Out)->u32{x}
"#,
        true,
    );
    compare(
        "inherited_wrong_arguments",
        r#"
trait First<A,B>{type Out;}
trait Second<A,B>:First<B,A>{}
fn wrong<T:Second<u8,u16,Out=u32>+First<u8,u16,Out=u64>>(x:<T as First<u16,u8>>::Out)->u64{x}
"#,
        false,
    );
    compare(
        "float_conversion_noninteger",
        "fn bad(x:f32)->bool{unsafe{x.to_int_unchecked()}}",
        false,
    );
}

#[test]
fn quantified_supertrait_region_free_output() {
    compare(
        "quantified_supertrait_output",
        r#"
trait Ops<R=Self,O=Self>:Sized+std::ops::Add<R,Output=O>{}
trait RefOps:Sized+for<'a>Ops<&'a Self>{}
impl<T>RefOps for T where T:for<'a>Ops<&'a T>{}
"#,
        true,
    );
    compare(
        "quantified_supertrait_wrong_output",
        r#"
trait Ops<R=Self,O=Self>:Sized+std::ops::Add<R,Output=O>{}
trait RefOps:Sized+for<'a>Ops<&'a Self,u32>{}
impl<T>RefOps for T where T:for<'a>Ops<&'a T,u64>{}
"#,
        false,
    );
}

#[test]
fn qualified_reference_argument_projection() {
    compare(
        "qualified_input_projection",
        r#"
trait Convert<T>{type Error;}
fn require<'a,T,E>()where T:Convert<&'a u8>,<T as Convert<&'a u8>>::Error:Into<E>{}
trait Output<T>{type Value;fn value(x:T)->Self::Value;}
impl<'a>Output<&'a u8>for(){type Value=&'a u8;fn value(x:&'a u8)->Self::Value{x}}
fn good<'a>(x:&'a u8)-><()as Output<&'a u8>>::Value{<()as Output<&'a u8>>::value(x)}
"#,
        true,
    );
    compare(
        "qualified_input_escape",
        r#"
trait Output<T>{type Value;fn value(x:T)->Self::Value;}
impl<'a>Output<&'a u8>for(){type Value=&'a u8;fn value(x:&'a u8)->Self::Value{x}}
fn bad<'a>(x:&'a u8)-><()as Output<&'static u8>>::Value{<()as Output<&'a u8>>::value(x)}
"#,
        false,
    );
}
#[test]
fn by_value_self_does_not_add_elision_candidates() {
    compare(
        "by_value_self_elision",
        r#"
struct S;
trait Tr{fn get(self,x:&u8)->&u8;}
impl Tr for &'static S{fn get(self,x:&u8)->&u8{x}}
"#,
        true,
    );
    compare(
        "by_value_self_elision_escape",
        r#"
struct S;
trait Tr{fn get(self,x:&u8)->&u8;}
impl Tr for &'static S{fn get(self,x:&u8)->&u8{x}}
fn bad(x:&u8)->&'static u8{(&S).get(x)}
"#,
        false,
    );
}

#[test]
fn qualified_trait_defaults_are_fixed_by_self() {
    compare(
        "qualified_trait_default",
        r#"
struct S;
trait Choice<R=Self>{fn choose(&self,r:&R)->u8;}
impl Choice for S{fn choose(&self,_:&S)->u8{1}}
impl Choice<&S> for S{fn choose(&self,_:&&S)->u8{2}}
fn call(x:&S)->u8{<S as Choice>::choose(x,&x)}
"#,
        true,
    );
}

#[test]
fn qualified_receivers_use_type_defaults() {
    compare(
        "qualified_receiver_constant_default",
        r#"
trait Word { const VALUE: usize; }
struct Wrapper<T: ?Sized = u32>(core::marker::PhantomData<*const T>);
impl<T: ?Sized> Word for Wrapper<T> { const VALUE: usize = 42; }
const VALUE: usize = <Wrapper as Word>::VALUE;
"#,
        true,
    );
    compare(
        "qualified_receiver_missing_argument",
        "struct S<T>(T); impl<T> S<T>{ fn new(x:T)->Self{S(x)} } fn bad(){ let _=<S>::new(1u32); }",
        false,
    );
    compare(
        "qualified_receiver_does_not_infer_default",
        "struct S<T=u8>(T); impl<T> S<T>{ fn new(x:T)->Self{S(x)} } fn bad(){ let _:S<u32>=<S>::new(1u32); }",
        false,
    );
    compare(
        "plain_receiver_infers_arguments",
        "struct S<T=u8>(T); impl<T> S<T>{ fn new(x:T)->Self{S(x)} } fn good(){ let _:S<u32>=S::new(1u32); }",
        true,
    );
}

#[test]
fn discarded_transmute_items_still_check_size() {
    compare(
        "discarded_transmute_bad_size",
        "const _: fn() = || { let _ = core::mem::transmute::<[u8; 0], &'static str>; };",
        false,
    );
    compare(
        "discarded_transmute_dependent_size",
        "fn check<T>() { let _ = core::mem::transmute::<T, u8>; }",
        false,
    );
}

#[test]
fn projected_tail_transmute_checks_pointer_width() {
    for (name, bound, accepted) in [
        ("sized_projection_pointer", "", true),
        ("maybe_unsized_projection_pointer", ": ?Sized", false),
    ] {
        let source = format!(
            "trait Store {{ type Tail{bound}; }}
             struct Record<T: Store>(u64, T::Tail);
             fn bits<T: Store>(record: *const Record<T>) -> usize {{
                 unsafe {{ core::mem::transmute(record) }}
             }}"
        );
        compare(name, &source, accepted);
    }
}

#[test]
fn named_shared_reborrow_preserves_output_lifetime() {
    compare(
        "named_shared_reborrow_escape",
        r#"
fn identity<'a>(value: &'a u32) -> &'a u32 { value }
fn escape<'a>(value: &'a u32) -> impl Fn() -> &'static u32 + 'a {
    || identity(value)
}
"#,
        false,
    );
}

#[test]
fn inherited_binding_rejects_unrepresented_competitors() {
    for (name, supers) in [
        ("concrete_after", "Base<Self>+Base<u8>"),
        ("concrete_before", "Base<u8>+Base<Self>"),
    ] {
        compare(
            name,
            &format!(
                "trait Base<T:?Sized>{{type Out;}} trait Child:{supers}{{}} fn test<T:Child<Out=u8>>(){{}}"
            ),
            false,
        );
    }
    compare(
        "inherited_competing_nested",
        r#"
trait Base<T:?Sized>{type Out;}
trait Extra:Base<u8>{}
trait Child:Base<Self>+Extra{}
fn test<T:Child<Out=u8>>(){}
"#,
        false,
    );
    compare(
        "inherited_lifetime_competitors",
        r#"
trait Base<'a>{type Out;}
trait Child<'a,'b>:Base<'a>+Base<'b>{}
fn test<'a,'b,T:Child<'a,'b,Out=u8>>(){}
"#,
        false,
    );
}

#[test]
fn nonzero_and_unchecked_const_validity() {
    compare(
        "zero_nonzero_transmute",
        "const N:std::num::NonZero<u32>=unsafe{std::mem::transmute(0u32)};",
        false,
    );
    compare(
        "unchecked_shift",
        "const N:u32=unsafe{1u32.unchecked_shl(32)};",
        false,
    );
    compare(
        "zero_nonzero",
        "const N:std::num::NonZero<u32>=unsafe{std::num::NonZero::new_unchecked(0)};",
        false,
    );
    compare(
        "unchecked_overflow",
        "const N:u8=unsafe{255u8.unchecked_add(1)};",
        false,
    );
    compare(
        "unchecked_false",
        "const N:()=unsafe{std::hint::assert_unchecked(false)};",
        false,
    );
    compare(
        "noninteger_nonzero",
        "fn f(x:std::num::NonZero<bool>){}",
        false,
    );
}

#[test]
fn const_pointer_copy_validity() {
    for (name, source, accepted) in [
        (
            "copy_overlap",
            "const N:[u8;3]={let mut a=[1,2,3];unsafe{std::ptr::copy_nonoverlapping(a.as_ptr(),a.as_mut_ptr().add(1),2);}a};",
            false,
        ),
        (
            "copy_projected_overlap",
            "const N:[[u8;2];2]={let mut a=[[1,2],[3,4]];let p=a[1].as_ptr();unsafe{std::ptr::copy_nonoverlapping(p,a.as_mut_ptr().cast::<u8>().add(2),2);}a};",
            false,
        ),
        (
            "copy_source_bounds",
            "const N:[u8;3]={let a=[1u8];let mut b=[0;3];unsafe{std::ptr::copy_nonoverlapping(a.as_ptr(),b.as_mut_ptr(),3);}b};",
            false,
        ),
        (
            "copy_destination_bounds",
            "const N:u8={let a=[1u8,2,3];let mut b=0;unsafe{std::ptr::copy_nonoverlapping(a.as_ptr(),&raw mut b,3);}b};",
            false,
        ),
        (
            "copy_null_empty",
            "const N:()=unsafe{std::ptr::copy_nonoverlapping(std::ptr::null::<u8>(),1usize as *mut u8,0)};",
            false,
        ),
        (
            "copy_unaligned_empty",
            "const N:()=unsafe{std::ptr::copy(1usize as *const u32,4usize as *mut u32,0)};",
            false,
        ),
        (
            "copy_readonly",
            "const N:u8={let a=1u8;unsafe{std::ptr::copy_nonoverlapping(&2u8,&a as *const u8 as *mut u8,1);}a};",
            false,
        ),
        (
            "copy_uninit_read",
            "const N:u32={let a=std::mem::MaybeUninit::<u32>::uninit();let mut b=0;unsafe{std::ptr::copy_nonoverlapping(a.as_ptr(),&raw mut b,1);}b};",
            false,
        ),
        (
            "copy_uninit_erases_value",
            "const N:u32={let a=std::mem::MaybeUninit::<u32>::uninit();let mut b=std::mem::MaybeUninit::new(7u32);unsafe{std::ptr::copy_nonoverlapping(&a,&raw mut b,1);b.assume_init()}};",
            false,
        ),
        (
            "copy_invalid_bool",
            "const N:bool={let a=2u8;let mut b=false;unsafe{std::ptr::copy_nonoverlapping(&a,(&raw mut b).cast::<u8>(),1);}b};",
            false,
        ),
        (
            "copy_size_overflow",
            "const N:()=unsafe{std::ptr::copy_nonoverlapping(4usize as *const u32,8usize as *mut u32,usize::MAX)};",
            false,
        ),
        (
            "copy_empty_same_pointer",
            "const N:()={let mut a=7u32;unsafe{std::ptr::copy_nonoverlapping(&raw const a,&raw mut a,0);}};",
            true,
        ),
        (
            "copy_uninit_without_read",
            "const N:std::mem::MaybeUninit<u32>={let a=std::mem::MaybeUninit::<u32>::uninit();let mut b=std::mem::MaybeUninit::new(7);unsafe{std::ptr::copy_nonoverlapping(&a,&raw mut b,1);}b};",
            true,
        ),
    ] {
        compare(name, source, accepted);
    }
}

#[test]
fn constant_unaligned_reads_check_storage() {
    for (name, source) in [
        (
            "transmute_copy_too_large",
            "const N:u32=unsafe{std::mem::transmute_copy(&[1u8,2,3])};",
        ),
        (
            "transmute_copy_invalid_bool",
            "const N:bool=unsafe{std::mem::transmute_copy(&2u8)};",
        ),
        (
            "unaligned_read_past_end",
            "const N:u32=unsafe{[1u8,2,3,4].as_ptr().add(1).cast::<u32>().read_unaligned()};",
        ),
        (
            "unaligned_read_of_uninit",
            "const N:u32={let a=std::mem::MaybeUninit::<u32>::uninit();unsafe{a.as_ptr().read_unaligned()}};",
        ),
    ] {
        compare(name, source, false);
    }
}

#[test]
fn float_receiver_trait_lookup() {
    compare(
        "float_display_receiver",
        "use std::fmt::{self,Display}; struct Zero;impl Display for Zero{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{(0.).fmt(f)}}",
        true,
    );
    compare(
        "float_receiver_unique_impl",
        "trait Value{fn value(self)->f32;}impl Value for f32{fn value(self)->f32{self}}fn call()->f32{(1.).value()}",
        true,
    );
    compare(
        "float_receiver_later_constraint",
        "trait Value{fn value(self);}impl Value for f32{fn value(self){}}impl Value for f64{fn value(self){}}fn call(){let n=1.;n.value();let _:f32=n;}",
        true,
    );
    compare(
        "float_receiver_wrong_impl",
        "trait Value{fn value(self);}impl Value for bool{fn value(self){}}fn call(){(1.).value();}",
        false,
    );
    compare(
        "unknown_receiver_stays_unknown",
        "fn call(){let n; n.to_string();}",
        false,
    );
}

#[test]
fn const_generic_layout_dependencies_retry() {
    compare(
        "const_generic_transmute_dependency",
        r#"
#[derive(Clone,Copy)]struct R<const N:u8>(u8);
const fn bound()->u8{23}
type Hours=R<{bound()}>;
#[repr(C)]#[derive(Clone,Copy)]struct Time{hour:Hours,pad:[u8;7]}
impl Time{const MIN:Self=Self{hour:R(0),pad:[0;7]};const fn bits(self)->u8{unsafe{std::mem::transmute::<Self,u64>(self) as u8}}}
type Seconds=R<{Time::MIN.bits()}>;
struct Timestamp{seconds:Seconds}
fn test()->u8{Timestamp{seconds:R(7)}.seconds.0}
"#,
        true,
    );
}

#[test]
fn const_generic_retry_keeps_layout_errors() {
    compare(
        "const_generic_transmute_wrong_size",
        r#"
#[derive(Clone,Copy)]struct R<const N:u8>(u8);
const fn bound()->u8{23}
type Hours=R<{bound()}>;
#[repr(C)]#[derive(Clone,Copy)]struct Time{hour:Hours,pad:[u8;6]}
impl Time{const MIN:Self=Self{hour:R(0),pad:[0;6]};const fn bits(self)->u8{unsafe{std::mem::transmute::<Self,u64>(self) as u8}}}
type Seconds=R<{Time::MIN.bits()}>;
struct Timestamp{seconds:Seconds}
"#,
        false,
    );
}

#[test]
fn deferred_operator_inputs_remain_constrained() {
    compare(
        "operator_unknown_input",
        "fn f(){let x=Default::default();let _=x+1;}",
        false,
    );
    compare("operator_missing_bound", "fn f<T>(x:T){let _=x+1;}", false);
    compare(
        "operator_wrong_rhs",
        "struct S;impl std::ops::Add for S{type Output=S;fn add(self,_:S)->S{S}}fn f(){let _=S+1u32;}",
        false,
    );
    compare(
        "operator_wrong_result",
        "fn f(){let x=Default::default();let y=x+1;let _:u8=x;let _:u16=y;}",
        false,
    );
    compare(
        "operator_later_primitive",
        "fn f(){let x=Default::default();let y=x+1;let _:i32=x;let _:i32=y;}",
        true,
    );
}

#[test]
fn type_macros_keep_const_argument_identity() {
    compare(
        "type_macro_const",
        r#"
struct Family<const N: u8>;
const fn select(_: &str) -> u8 { 6 }
trait Send<R> { fn send() -> R; }
impl Send<u32> for Family<6> { fn send() -> u32 { 42 } }
macro_rules! family { () => { Family<{ select("selector") }> }; }
macro_rules! outer { () => { <family!() as Send<_>>::send() }; }
fn call() -> u32 { outer!() }
"#,
        true,
    );
    compare(
        "type_macro_bad_const",
        r#"
struct Family<const N: u8>;
macro_rules! family { () => { Family<{ panic!("bad const") }> }; }
fn call(_: family!()) {}
"#,
        false,
    );
}

#[test]
fn byte_offsets_keep_constant_allocation_bounds() {
    compare(
        "byte_past_end",
        "static DATA:[u8;2]=[1,2]; const BAD:*const u8=unsafe{DATA.as_ptr().byte_add(3)}; fn use_it(){let _=BAD;}",
        false,
    );
    compare(
        "byte_before_start",
        "static DATA:[u8;2]=[1,2]; const BAD:*const [u8]=unsafe{(&DATA as *const [u8]).byte_sub(1)}; fn use_it(){let _=BAD;}",
        false,
    );
    compare(
        "byte_one_past_and_back",
        "static DATA:[u8;2]=[1,2]; const GOOD:*const [u8]=unsafe{(&DATA as *const [u8]).byte_add(2).byte_sub(2)}; const LENGTH:usize=GOOD.len();",
        true,
    );
}

#[test]
fn associated_input_keeps_its_selected_lifetime() {
    compare(
        "associated_input_keeps_its_selected_lifetime",
        r#"
trait Event { type Trigger<'a>; }
struct Added;
impl Event for Added { type Trigger<'a> = &'a u8; }
struct Input<'w, 't, E: Event>(&'w mut E::Trigger<'t>);
trait Static {}
impl<T: 'static> Static for T {}
trait Adapt { type Arg: Static; }
struct Observer<'a>(&'a u8);
impl<'a> Adapt for Observer<'a> { type Arg = Input<'a, 'a, Added>; }
"#,
        false,
    );
}

#[test]
fn inline_constant_promotion_rejects_mutable_storage() {
    compare(
        "inline_cell_is_not_promoted",
        "use std::cell::Cell; fn f() -> &'static Cell<u8> { &const { Cell::new(42) } }",
        false,
    );
    compare(
        "inline_destructor_is_not_promoted",
        "struct Droppable; impl Drop for Droppable { fn drop(&mut self) {} } fn f() -> &'static Droppable { &const { Droppable } }",
        false,
    );
}

#[test]
fn inherited_callable_bound_can_require_static_input() {
    compare(
        "static_inherited_call_rejects_local_input",
        r#"
trait Transform: Fn(&'static u32) -> u32 {}
fn apply<F: Transform>(transform: F) -> u32 {
    let value = 41;
    transform(&value)
}
"#,
        false,
    );
}

#[test]
fn array_length_inference_requires_a_body() {
    compare(
        "inferred_array_length_in_signature",
        "fn bytes() -> [u8; _] { [42] }",
        false,
    );
}

#[test]
fn transmute_cannot_equate_distinct_unsized_tails() {
    compare(
        "transmute_distinct_tails",
        r#"
struct Header<T: ?Sized>(u8, T);
unsafe fn convert<T: ?Sized, U: ?Sized>(ptr: *const T) -> *const Header<U> {
    unsafe { core::mem::transmute(ptr) }
}
"#,
        false,
    );
}

#[test]
fn opaque_callable_output_keeps_the_ranked_input() {
    compare(
        "opaque_callable_cannot_replace_ranked_input",
        r#"
trait Choose { fn choose(self) -> impl FnMut(&u32) -> &u32; }
struct Picker;
fn constant(_: &u32) -> &'static u32 { &42 }
impl Choose for Picker {
    fn choose(self) -> impl FnMut(&u32) -> &'static u32 { constant }
}
"#,
        false,
    );
}
