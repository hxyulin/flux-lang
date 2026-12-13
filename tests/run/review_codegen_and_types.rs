// End-to-end checks for codegen, const eval, trait objects, and async fixes:
// - `#[track_caller]` called directly vs indirectly via `fn()` pointer
// - `Pin<Box<T>>` unsizing to `Pin<Box<dyn Trait>>` and calling a vtable method
// - `dyn Trait` with same-named associated types across supertraits
// - volatile write on a local before `Vec::push`
// - generic const evaluation of `Rvalue::Cast` and `const fn -> impl Trait` used in `const`
// - `async` / coroutine with stack temporaries across `.await` polled to completion

use core::future::Future;
use core::marker::PhantomPinned;
use core::panic::Location;
use core::pin::{Pin, pin};
use core::task::{Context, Poll, Waker};

#[track_caller]
fn tracked_line() -> u32 {
    Location::caller().line()
}

#[track_caller]
fn tracked_wrapper() -> u32 {
    tracked_line()
}

trait Stepper {
    fn step(self: Pin<&mut Self>, delta: u32) -> u32;
}

struct Counter {
    total: u32,
    _pin: PhantomPinned,
}

impl Stepper for Counter {
    fn step(self: Pin<&mut Self>, delta: u32) -> u32 {
        // SAFETY: we only mutate `total` without moving `self`.
        let this = unsafe { self.get_unchecked_mut() };
        this.total += delta;
        this.total
    }
}

trait LeftAssoc {
    type Item;
    fn left_item(&self) -> <Self as LeftAssoc>::Item;
}

trait RightAssoc {
    type Item;
    fn right_item(&self) -> <Self as RightAssoc>::Item;
}

trait BothAssoc: LeftAssoc<Item = i32> + RightAssoc<Item = &'static str> {}

struct BothPair(i32, &'static str);

impl LeftAssoc for BothPair {
    type Item = i32;
    fn left_item(&self) -> i32 {
        self.0
    }
}

impl RightAssoc for BothPair {
    type Item = &'static str;
    fn right_item(&self) -> &'static str {
        self.1
    }
}

impl BothAssoc for BothPair {}

fn upcast_left(x: &dyn BothAssoc) -> &dyn LeftAssoc<Item = i32> {
    x
}

fn upcast_right(x: &dyn BothAssoc) -> &dyn RightAssoc<Item = &'static str> {
    x
}

trait BaseAssoc {
    type Item;
    fn base_item(&self) -> <Self as BaseAssoc>::Item;
}

trait SubAssoc: BaseAssoc<Item = i32> {
    type Item;
    fn sub_item(&self) -> <Self as SubAssoc>::Item;
}

struct DualPair(i32, &'static str);

impl BaseAssoc for DualPair {
    type Item = i32;
    fn base_item(&self) -> i32 {
        self.0
    }
}

impl SubAssoc for DualPair {
    type Item = &'static str;
    fn sub_item(&self) -> &'static str {
        self.1
    }
}

trait HasAddr {
    const ADDR: usize;
}

struct MarkerA;
impl HasAddr for MarkerA {
    const ADDR: usize = 0x1000;
}

struct MarkerB;
impl HasAddr for MarkerB {
    const ADDR: usize = 0x2040;
}

const fn cast_generic_ptr<T: HasAddr>() -> *const T {
    T::ADDR as *const T
}

const fn cast_generic_bytes<T: HasAddr>() -> *const u8 {
    cast_generic_ptr::<T>() as *const u8
}

trait PairSum {
    fn sum(&self) -> u32;
}

impl PairSum for (u32, u32) {
    fn sum(&self) -> u32 {
        self.0 + self.1
    }
}

const fn make_opaque_pair() -> impl PairSum + Copy {
    (17u32, 25u32)
}

const fn size_of_val_ty<T: Copy>(_: T) -> usize {
    core::mem::size_of::<T>()
}

const PTR_A: *const u8 = cast_generic_bytes::<MarkerA>();
const PTR_B: *const u8 = cast_generic_bytes::<MarkerB>();
const OPAQUE_SIZE_IN_CONST: usize = size_of_val_ty(make_opaque_pair());
const OPAQUE_IN_CONST: u32 = {
    let x = make_opaque_pair();
    let _pair = (x, x);
    42
};

struct YieldOnce(bool);

impl Future for YieldOnce {
    type Output = u32;
    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<u32> {
        let this = self.get_mut();
        if this.0 {
            this.0 = false;
            Poll::Pending
        } else {
            Poll::Ready(5)
        }
    }
}

async fn sum_with_refs(nums: &[u32], label: &String) -> u32 {
    let first = YieldOnce(true).await;
    let mut total = first + (label.len() as u32);
    for &n in nums {
        total += n;
    }
    let second = YieldOnce(true).await;
    total + second
}

fn main() {
    // 1. `#[track_caller]` direct vs indirect via `fn()` pointer.
    let fp: fn() -> u32 = tracked_line;
    let fp_wrap: fn() -> u32 = tracked_wrapper;
    let direct1 = tracked_line();
    let direct2 = tracked_wrapper();
    let indirect1 = fp();
    let indirect2 = fp_wrap();
    println!(
        "track_caller direct=({}, {}) indirect=({}, {}) diff=({}, {})",
        direct1,
        direct2,
        indirect1,
        indirect2,
        direct1 != indirect1,
        direct2 != indirect2
    );

    // 2. `Pin<Box<T>>` unsizing to `Pin<Box<dyn Trait>>` and vtable dispatch.
    let concrete: Pin<Box<Counter>> = Box::pin(Counter {
        total: 10,
        _pin: PhantomPinned,
    });
    let mut erased: Pin<Box<dyn Stepper>> = concrete;
    let s1 = erased.as_mut().step(5);
    let s2 = erased.as_mut().step(27);
    println!("pin_unsize {} {}", s1, s2);

    // 3. `dyn Trait` with same-named associated types across supertraits.
    let pair = DualPair(77, "sub_val");
    let obj: &dyn SubAssoc<Item = &'static str> = &pair;
    let both = BothPair(88, "right_str");
    let dyn_both: &dyn BothAssoc = &both;
    let left_obj = upcast_left(dyn_both);
    let right_obj = upcast_right(dyn_both);
    println!(
        "assoc_dyn {} {} {} {}",
        obj.sub_item(),
        obj.base_item(),
        left_obj.left_item(),
        right_obj.right_item()
    );

    // 4. Volatile write on a local before `Vec::push`.
    let mut values: Vec<u64> = Vec::new();
    for i in 1u64..=4 {
        let mut slot = 0u64;
        unsafe {
            core::ptr::write_volatile(&mut slot, i * 111);
        }
        values.push(slot);
        let check = unsafe { core::ptr::read_volatile(&slot) };
        assert_eq!(check, i * 111);
    }
    println!("volatile {:?}", values);

    // 5. Generic const eval of `Rvalue::Cast` and `const fn -> impl Trait` in `const`.
    let opaque_val = const { make_opaque_pair() };
    println!(
        "const_eval {:#x} {:#x} {} {} {}",
        PTR_A as usize,
        PTR_B as usize,
        OPAQUE_SIZE_IN_CONST,
        OPAQUE_IN_CONST,
        opaque_val.sum()
    );

    // 6. `async` / coroutine with stack temporaries across `.await` polled to completion.
    let mut fut = pin!(async {
        let a = sum_with_refs(&[1, 2, 3, 4], &String::from("temp")).await;
        let b = sum_with_refs(&[10, 20], &String::from("second")).await;
        a + b
    });
    let mut cx = Context::from_waker(Waker::noop());
    let mut polls = 0u32;
    let res = loop {
        polls += 1;
        if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
            break v;
        }
    };
    println!("async {} {}", polls, res);
}
