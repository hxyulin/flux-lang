use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, LinkedList, VecDeque};
use std::collections::{
    binary_heap, btree_map, btree_set, hash_map, hash_set, linked_list, vec_deque,
};

fn empty<I: Iterator + Default>() -> bool {
    I::default().next().is_none()
}

fn main() {
    println!(
        "{} {} {} {} {} {}",
        empty::<btree_map::Iter<'_, i32, i32>>(),
        empty::<btree_map::IterMut<'_, i32, i32>>(),
        empty::<btree_map::Keys<'_, i32, i32>>(),
        empty::<btree_map::Values<'_, i32, i32>>(),
        empty::<btree_map::ValuesMut<'_, i32, i32>>(),
        empty::<btree_map::RangeMut<'_, i32, i32>>()
    );
    println!(
        "{} {} {} {} {} {}",
        empty::<hash_map::IntoIter<i32, i32>>(),
        empty::<hash_map::IntoKeys<i32, i32>>(),
        empty::<hash_map::IntoValues<i32, i32>>(),
        empty::<hash_map::IterMut<'_, i32, i32>>(),
        empty::<hash_set::Iter<'_, i32>>(),
        empty::<hash_set::IntoIter<i32>>()
    );
    println!(
        "{} {} {} {} {} {}",
        empty::<vec_deque::Iter<'_, i32>>(),
        empty::<vec_deque::IterMut<'_, i32>>(),
        empty::<binary_heap::IntoIter<i32>>(),
        empty::<linked_list::IntoIter<i32>>(),
        empty::<linked_list::IterMut<'_, i32>>(),
        empty::<btree_set::Iter<'_, i32>>()
    );

    let table = BTreeMap::from([(2, "two"), (1, "one")]);
    let mut pairs = table.iter();
    println!(
        "{:?} {:?} {:?}",
        pairs.next_back(),
        pairs.next(),
        pairs.next()
    );
    let a = BTreeSet::from([1, 3]);
    let b = BTreeSet::from([2, 3, 4]);
    let mut merged = a.union(&b);
    println!("{:?} {merged:?}", merged.next());
    println!("{:?} {:?}", a.symmetric_difference(&b), a.iter());
    println!("{:?}", merged.collect::<Vec<_>>());

    let mut values = HashMap::from([(1, 7)]);
    println!("{:?} {:?}", values.values(), HashSet::from([8]).iter());
    let mut entries = values.values_mut();
    println!("{entries:?}");
    *entries.next().unwrap() += 1;
    println!("{entries:?}");

    let mut list = LinkedList::from([4, 5]);
    let mut iterator = list.iter_mut();
    let first = iterator.next().unwrap();
    println!("{iterator:?}");
    *first += 10;
    println!("{:?}", list.iter());
    let mut deque = VecDeque::from([2, 3]);
    println!("{:?}", deque.iter());
    println!("{:?}", deque.iter_mut());
    println!(
        "{:?} {:?}",
        BinaryHeap::from([10]).iter(),
        binary_heap::Iter::<i32>::default()
    );
}
