trait Limited {}
impl Limited for u8 {}
trait Compute { fn value(&self)->u32; }
trait Inspect { fn active(&self) -> bool; }
struct Wrapper<T>(T);
impl<T:Limited> Wrapper<T> { fn value(&self)->u32{99} }
impl<T> Compute for Wrapper<T> { fn value(&self)->u32{7} }
impl<T: Limited> Wrapper<T> { fn active(self, value: bool) -> bool { value } }
impl<T> Inspect for Wrapper<T> { fn active(&self) -> bool { true } }
fn generic<T>(value:&Wrapper<T>)->u32{value.value()}
fn constrained<T:Limited>(value:&Wrapper<T>)->u32{value.value()}
fn inspected<T>(value: &Wrapper<T>) -> bool { value.active() }
fn main(){
 assert_eq!(Wrapper(()).value(),7);
 assert_eq!(Wrapper(1u8).value(),99);
 assert_eq!(generic(&Wrapper(1u8)),7);
 assert_eq!(constrained(&Wrapper(1u8)),99);
 assert!(inspected(&Wrapper(1u8)));
 assert!(!Wrapper(1u8).active(false));
 println!("{} {}",generic(&Wrapper(())),constrained(&Wrapper(1u8)));
}
