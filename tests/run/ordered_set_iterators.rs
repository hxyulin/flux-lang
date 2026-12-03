use std::alloc::Layout;
use std::collections::BTreeSet;
use std::iter::FusedIterator;

const PACKED: Layout = match Layout::from_size_align(3, 4) {
    Ok(layout) => match layout.repeat_packed(7) {
        Ok(packed) => packed,
        Err(_) => panic!("invalid repeated layout"),
    },
    Err(_) => panic!("invalid layout"),
};

fn values<'a, I: Iterator<Item = &'a u32> + FusedIterator + Clone>(mut iter: I) -> Vec<u32> {
    let mut copy = iter.clone();
    let values: Vec<_> = (&mut iter).copied().collect();
    assert_eq!(iter.next(), None);
    assert_eq!(iter.next(), None);
    let (min, max) = copy.size_hint();
    assert!(min <= values.len() && max.is_none_or(|n| n >= values.len()));
    assert_eq!(copy.next().copied(), values.first().copied());
    values
}

struct Sequence(std::array::IntoIter<u32, 3>);

impl Iterator for Sequence {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        self.0.next()
    }

    fn is_sorted_by_key<F, K>(self, key: F) -> bool
    where
        F: FnMut(u32) -> K,
        K: PartialOrd,
    {
        self.0.is_sorted_by_key(key)
    }
}

fn main() {
    let left = BTreeSet::from([1, 3, 4, 17]);
    let right = BTreeSet::from([2, 3, 4, 8, 23]);
    let empty = BTreeSet::new();
    println!(
        "{:?} {:?} {:?} {:?} {:?}",
        values(left.union(&right)),
        values(left.intersection(&right)),
        values(left.symmetric_difference(&right)),
        values(empty.union(&left)),
        values(left.intersection(&empty))
    );
    assert_eq!(PACKED.size(), 21);
    assert_eq!(PACKED.align(), 4);
    assert!(PACKED.repeat_packed(usize::MAX).is_err());
    assert_eq!(PACKED.repeat_packed(0).unwrap().align(), 4);
    assert!(Sequence([3, 2, 1].into_iter()).is_sorted_by_key::<_, i32>(|n| -(n as i32)));
    println!("{} {}", PACKED.size(), PACKED.align());
}
