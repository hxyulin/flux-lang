// `nth`, `nth_back`, `count` and `last` skip by arithmetic. What they give,
// what they leave and the order in which skipped items are dropped must be
// as if they went one by one.

use std::collections::VecDeque;
use std::fmt::Debug;
use std::num::NonZeroU8;

/// Every way of skipping `a` items at one end, then `b` at the other, and
/// then counting or taking what is left.
fn check<I>(name: &str, make: impl Fn() -> I)
where
    I: DoubleEndedIterator,
    I::Item: Debug + PartialEq,
{
    let mut digest = 0u64;
    for a in 0..9 {
        for b in 0..9 {
            let mut fast = make();
            let mut slow = make();
            let got = (fast.nth(a), fast.nth_back(b));
            let expected = (
                (0..=a).map(|_| slow.next()).last().unwrap(),
                (0..=b).map(|_| slow.next_back()).last().unwrap(),
            );
            assert_eq!(got, expected, "{name} {a} {b}");
            assert_eq!(fast.size_hint(), slow.size_hint(), "{name} {a} {b}");
            let left: Vec<_> = fast.collect();
            assert_eq!(left, slow.collect::<Vec<_>>(), "{name} {a} {b}");

            let mut counted = make();
            counted.nth_back(b);
            counted.nth(a);
            assert_eq!(counted.count(), left.len(), "{name} {a} {b}");
            let mut taken = make();
            taken.nth(a);
            taken.nth_back(b);
            assert_eq!(taken.last().as_ref(), left.last(), "{name} {a} {b}");
            for byte in format!("{got:?}{left:?}").bytes() {
                digest = (digest ^ byte as u64).wrapping_mul(0x100_0000_01b3);
            }
        }
    }
    println!("{name} {digest:x}");
}

struct Loud(u32);

impl Drop for Loud {
    fn drop(&mut self) {
        print!("{} ", self.0);
    }
}

fn drops<I: DoubleEndedIterator<Item = Loud>>(make: impl Fn() -> I) {
    for n in [0, 2, 9] {
        let mut it = make();
        let item = it.nth(n);
        print!("| ");
        drop(item);
        print!("| ");
        drop(it);
        println!();
        let mut it = make();
        let item = it.nth_back(n);
        print!("| ");
        drop(item);
        print!("| ");
        drop(it);
        println!();
    }
    println!("{}", make().count());
    let last = make().last();
    print!("| ");
    drop(last);
    println!();
}

fn main() {
    check("u8", || 250u8..255);
    check("i8", || -128i8..-120);
    check("i64", || -3i64..4);
    check("u128", || (u128::MAX - 6)..u128::MAX);
    check("u8=", || 250u8..=255);
    check("u8= low", || 0u8..=4);
    check("i128=", || i128::MIN..=i128::MIN + 5);
    check("char", || '\u{D7FD}'..'\u{E003}');
    check("char=", || '\u{D7FD}'..='\u{E003}');
    check("nonzero", || NonZeroU8::MIN..NonZeroU8::new(6).unwrap());
    check("empty", || 7..3);

    let mut array = [0u8; 11];
    for (i, x) in array.iter_mut().enumerate() {
        *x = i as u8;
    }
    let v = &array[..];
    check("iter", || v[..7].iter());
    check("copied", || v[..7].iter().copied());
    check("enumerate", || v[..7].iter().enumerate());
    check("rev", || v[..7].iter().rev());
    check("by_ref", || v[..7].iter().skip(1));
    check("unit", || [(); 7].into_iter());
    for size in [1, 2, 3, 5] {
        check("windows", || v.windows(size));
        check("chunks", || v.chunks(size));
        check("chunks_exact", || v.chunks_exact(size));
        check("rchunks", || v.rchunks(size));
        check("rchunks_exact", || v.rchunks_exact(size));
        let mut copies: Vec<[u8; 11]> = vec![array; 4 * 9 * 9 + 8];
        let copies = std::cell::RefCell::new(copies.drain(..).map(Box::new).collect::<Vec<_>>());
        let next = || &mut Box::leak(copies.borrow_mut().pop().unwrap())[..];
        check("chunks_mut", || next().chunks_mut(size));
        let refill = || copies.borrow_mut().extend((0..4 * 9 * 9 + 8).map(|_| Box::new(array)));
        refill();
        check("chunks_exact_mut", || next().chunks_exact_mut(size));
        refill();
        check("rchunks_mut", || next().rchunks_mut(size));
        refill();
        check("rchunks_exact_mut", || next().rchunks_exact_mut(size));
    }

    let mut deque: VecDeque<u8> = (3..8).collect();
    for x in [2, 1, 0] {
        deque.push_front(x);
    }
    check("deque", || deque.iter());
    check("deque owned", || deque.clone().into_iter());
    check("vec owned", || v[..7].to_vec().into_iter());
    check("step_by", || (0..20usize).step_by(3));

    drops(|| (0..6).map(Loud).collect::<Vec<_>>().into_iter());
    drops(|| {
        let mut deque: VecDeque<Loud> = (2..6).map(Loud).collect();
        deque.push_front(Loud(1));
        deque.push_front(Loud(0));
        deque.into_iter()
    });

    let mut open = 250u8..;
    println!("{:?} {open:?}", open.nth(3));
    let mut open = 'a'..;
    println!("{:?} {open:?}", open.nth(3));
    let mut wide = 0u128..=u128::MAX;
    println!("{:?} {wide:?}", wide.nth(usize::MAX));

    for n in [0, 1, 4, 6, 7, usize::MAX - 1, usize::MAX] {
        let mut steps = (0..20usize).step_by(3);
        let mut later = (0..20usize).step_by(3);
        later.next();
        println!("{:?} {:?} {:?}", steps.nth(n), later.nth(n), later.next());
    }
    println!("{:?}", (0..u128::MAX).step_by(usize::MAX).nth(5));
    println!("{:?}", (0..u128::MAX).step_by(3).nth(usize::MAX));
    println!("{}", (0..usize::MAX).step_by(1 << 60).count());
}
