// End-to-end checks for layout, drop elaboration, and packed field fixes:
// - `#[repr(packed)]` / `#[repr(packed(2))]` struct field offsets, `size_of`, `align_of`
// - enums with `u128` variant and negative discriminants (`size_of`, `align_of`, matching)
// - fieldless non-Copy enum cast (`e as i32`)
// - overlapping array slice patterns verifying exact drop count (no double-free)
// - generic `[T; N]` partial and full drop behavior
// - `FnDef` field inside a `#[repr(packed)]` struct taking a reference (`&p.f`)

use core::cell::RefCell;
use core::mem::{align_of, size_of};
use core::ptr::addr_of;

#[repr(C, packed)]
struct CPacked1 {
    a: u8,
    b: u64,
    c: u16,
}

#[repr(C, packed(2))]
struct CPacked2 {
    a: u8,
    b: u64,
    c: u16,
}

#[repr(packed)]
struct RustPacked1 {
    a: u8,
    b: u64,
    c: u16,
}

#[repr(packed(2))]
struct RustPacked2 {
    a: u8,
    b: u64,
    c: u16,
}

#[repr(i8)]
enum BigNegI8 {
    NegBig(u128) = -1,
    Zero = 0,
    PosSmall(u16) = 5,
}

#[repr(isize)]
enum BigNegIsize {
    NegBig(u128) = -1,
    Zero = 0,
}

enum PlainBig {
    Big(u128),
    Empty,
}

// Non-Copy fieldless enum (not implementing Drop, since rustc forbids casting Drop enums).
enum NonCopyTag {
    Neg = -7,
    Zero = 0,
    Pos = 42,
}

struct Tracked<'a> {
    id: u32,
    log: &'a RefCell<Vec<u32>>,
}

impl<'a> Tracked<'a> {
    fn new(id: u32, log: &'a RefCell<Vec<u32>>) -> Self {
        Self { id, log }
    }
}

impl Drop for Tracked<'_> {
    fn drop(&mut self) {
        self.log.borrow_mut().push(self.id);
    }
}

fn match_overlapping_slices<'a>(arr: [Tracked<'a>; 3], take_first_arm: bool) -> u32 {
    match arr {
        [a, rest @ ..] if take_first_arm && a.id > 0 => {
            let sum = a.id + rest[0].id + rest[1].id;
            sum
        }
        [a, b, c] => a.id * 100 + b.id * 10 + c.id,
    }
}

fn partial_drop_generic<T>(arr: [T; 3]) -> T {
    let [first, ..] = arr;
    first
}

fn full_drop_generic<T, const N: usize>(arr: [T; N], keep: bool) -> Option<[T; N]> {
    if keep { Some(arr) } else { None }
}

fn sample_fn(x: i32) -> i32 {
    x * 2 + 1
}

#[repr(packed)]
struct PackedFn<F> {
    tag: u8,
    f: F,
}

fn main() {
    // 1. Packed struct layouts and offsets.
    let p1 = CPacked1 { a: 1, b: 2, c: 3 };
    let b1 = addr_of!(p1) as usize;
    println!(
        "cpacked1 {} {} {} {} {}",
        size_of::<CPacked1>(),
        align_of::<CPacked1>(),
        addr_of!(p1.a) as usize - b1,
        addr_of!(p1.b) as usize - b1,
        addr_of!(p1.c) as usize - b1
    );

    let p2 = CPacked2 { a: 1, b: 2, c: 3 };
    let b2 = addr_of!(p2) as usize;
    println!(
        "cpacked2 {} {} {} {} {}",
        size_of::<CPacked2>(),
        align_of::<CPacked2>(),
        addr_of!(p2.a) as usize - b2,
        addr_of!(p2.b) as usize - b2,
        addr_of!(p2.c) as usize - b2
    );

    let rp1 = RustPacked1 { a: 4, b: 5, c: 6 };
    let rp2 = RustPacked2 { a: 7, b: 8, c: 9 };
    println!(
        "rpacked {} {} {} {} {} {}",
        size_of::<RustPacked1>(),
        align_of::<RustPacked1>(),
        size_of::<RustPacked2>(),
        align_of::<RustPacked2>(),
        (rp1.a as u64) + rp1.b + (rp1.c as u64),
        (rp2.a as u64) + rp2.b + (rp2.c as u64),
    );

    // 2. Enums with `u128` variant and negative discriminants.
    println!(
        "bigneg_layout i8=({}, {}) isize=({}, {}) plain=({}, {})",
        size_of::<BigNegI8>(),
        align_of::<BigNegI8>(),
        size_of::<BigNegIsize>(),
        align_of::<BigNegIsize>(),
        size_of::<PlainBig>(),
        align_of::<PlainBig>(),
    );
    let variants = [
        BigNegI8::NegBig(0x0123_4567_89ab_cdef_fedc_ba98_7654_3210),
        BigNegI8::Zero,
        BigNegI8::PosSmall(9876),
    ];
    for v in &variants {
        match v {
            BigNegI8::NegBig(n) => println!("negbig {n:#x}"),
            BigNegI8::Zero => println!("zero"),
            BigNegI8::PosSmall(n) => println!("possmall {n}"),
        }
    }
    let isize_variants = [
        BigNegIsize::NegBig(0x1111_2222_3333_4444_5555_6666_7777_8888),
        BigNegIsize::Zero,
    ];
    for v in &isize_variants {
        match v {
            BigNegIsize::NegBig(n) => println!("isize_negbig {n:#x}"),
            BigNegIsize::Zero => println!("isize_zero"),
        }
    }
    for v in [PlainBig::Big(99), PlainBig::Empty] {
        match v {
            PlainBig::Big(n) => println!("plain_big {n}"),
            PlainBig::Empty => println!("plain_empty"),
        }
    }

    // 3. Fieldless non-Copy enum cast (`e as i32`).
    let c1 = NonCopyTag::Neg as i32;
    let c2 = {
        let t = NonCopyTag::Zero;
        t as i32
    };
    let c3 = {
        let t = NonCopyTag::Pos;
        t as i32
    };
    println!("enum_cast {} {} {}", c1, c2, c3);

    // 4. Overlapping array slice patterns: exact drop count, no double-free.
    let log1 = RefCell::new(Vec::new());
    let s1 = match_overlapping_slices(
        [
            Tracked::new(1, &log1),
            Tracked::new(2, &log1),
            Tracked::new(3, &log1),
        ],
        true,
    );
    println!("slice_arm1 {} {:?}", s1, log1.borrow());

    let log2 = RefCell::new(Vec::new());
    let s2 = match_overlapping_slices(
        [
            Tracked::new(4, &log2),
            Tracked::new(5, &log2),
            Tracked::new(6, &log2),
        ],
        false,
    );
    println!("slice_arm2 {} {:?}", s2, log2.borrow());

    // 5. Generic `[T; N]` partial and full drop behavior.
    let glog = RefCell::new(Vec::new());
    {
        let kept = partial_drop_generic([
            Tracked::new(10, &glog),
            Tracked::new(20, &glog),
            Tracked::new(30, &glog),
        ]);
        println!("partial_mid {} {:?}", kept.id, glog.borrow());
    }
    println!("partial_end {:?}", glog.borrow());

    let flog = RefCell::new(Vec::new());
    let dropped_none =
        full_drop_generic([Tracked::new(100, &flog), Tracked::new(200, &flog)], false);
    assert!(dropped_none.is_none());
    println!("full_dropped {:?}", flog.borrow());

    let kept_some = full_drop_generic([Tracked::new(300, &flog), Tracked::new(400, &flog)], true);
    println!("full_kept_before {:?}", flog.borrow());
    drop(kept_some);
    println!("full_kept_after {:?}", flog.borrow());

    // 6. `FnDef` field inside a `#[repr(packed)]` struct taking `&p.f`.
    let pf = PackedFn {
        tag: 9,
        f: sample_fn,
    };
    let f_ref = &pf.f;
    println!(
        "packed_fn {} {} {}",
        core::mem::size_of_val(&pf),
        pf.tag,
        f_ref(20)
    );
}
