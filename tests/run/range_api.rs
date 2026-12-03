use std::net::Ipv4Addr;
use std::ops::{Bound, RangeBounds};
use std::range::{Range, RangeFrom, RangeInclusive, RangeToInclusive, legacy};

fn main() {
    let range = Range::from(2u8..5);
    let mut iter = range.iter();
    assert!(range.contains(&2));
    assert!(!range.contains(&5));
    assert_eq!(iter.len(), 3);
    assert_eq!(iter.next_back(), Some(4));
    assert_eq!(iter.collect::<Vec<_>>(), [2, 3]);
    let old: legacy::Range<u8> = range.into();
    assert_eq!(old.start, 2);
    assert!(!range.is_empty());

    let inclusive = RangeInclusive::from('a'..='c');
    assert!(inclusive.contains(&'c'));
    assert_eq!(inclusive.into_iter().rev().collect::<String>(), "cba");
    assert_eq!(inclusive.start, 'a');
    assert!(RangeInclusive { start: 2, last: 1 }.is_empty());

    let from = RangeFrom::from(1usize..);
    assert_eq!(from.iter().nth(15), Some(16));
    let mut wrapping = RangeFrom::from(u8::MAX..).into_iter();
    assert_eq!(wrapping.next(), Some(255));
    assert_eq!(wrapping.next(), Some(0));
    let to = RangeToInclusive::from(..=2usize);
    let mut buffer = [12, 42, 64];
    assert_eq!(buffer.as_slice().get(from).unwrap(), &[42, 64]);
    buffer.as_mut_slice()[Range { start: 1, end: 2 }][0] = 41;
    assert_eq!(&buffer.as_slice()[to], &[12, 41, 64]);
    assert_eq!(&"rust"[RangeInclusive { start: 1, last: 2 }], "us");
    let borrowed = Range { start: &1, end: &2 };
    assert_eq!(
        RangeBounds::<i32>::end_bound(&borrowed),
        Bound::Excluded(&2)
    );

    let first = Ipv4Addr::new(192, 0, 2, 4);
    let last = Ipv4Addr::new(192, 0, 2, 6);
    assert_eq!(RangeInclusive { start: first, last }.iter().count(), 3);
    println!("{range:?} {inclusive:?} {from:?} {to:?}");
}
