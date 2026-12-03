use std::collections::{BinaryHeap, Bound, HashMap, HashSet, LinkedList, binary_heap};

fn linked_list() {
    let mut list = LinkedList::new();
    *list.push_back_mut(1) += 1;
    *list.push_front_mut(3) += 3;
    list.extend([8, 9]);
    assert!(list.contains(&6));
    let mut extract = list.extract_if(|value| {
        *value += 1;
        *value % 3 == 0
    });
    assert_eq!(extract.size_hint(), (0, Some(4)));
    assert_eq!(extract.next(), Some(3));
    assert_eq!(extract.size_hint(), (0, Some(2)));
    drop(extract);
    assert_eq!(list.into_iter().collect::<Vec<_>>(), [7, 8, 9]);
}

fn heap() {
    let mut heap = BinaryHeap::new();
    heap.reserve_exact(32);
    heap.try_reserve(64).unwrap();
    heap.try_reserve_exact(128).unwrap();
    assert!(heap.try_reserve(usize::MAX).is_err());
    heap.extend([8, 3, 7, 5, 2, 4]);
    heap.retain(|value| *value % 2 != 0);
    assert_eq!(heap.pop(), Some(7));
    assert_eq!(heap.peek(), Some(&5));
    heap.shrink_to(4);
    heap.shrink_to_fit();
    let mut drain: binary_heap::Drain<'_, i32> = heap.drain();
    assert_eq!(drain.len(), 2);
    assert_eq!(drain.next_back(), Some(3));
    drop(drain);
    assert!(heap.is_empty());
}

fn map() {
    let mut map = HashMap::new();
    map.insert(String::from("red"), 10);
    map.insert(String::from("green"), 20);
    map.insert(String::from("blue"), 30);
    let [Some(blue), None, Some(red)] = map.get_disjoint_mut(["blue", "absent", "red"]) else {
        panic!("unexpected entries");
    };
    *blue += 1;
    *red += 2;
    assert!(matches!(map.get_disjoint_mut(["absent", "absent"]), [None, None]));
    let [] = map.get_disjoint_mut::<str, 0>([]);
    // SAFETY: the two keys have distinct values.
    let [Some(red), Some(green)] = (unsafe { map.get_disjoint_unchecked_mut(["red", "green"]) }) else {
        panic!("unexpected entries");
    };
    *red += 1;
    *green += 1;
    let mut extract = map.extract_if(|_, value| {
        *value += 10;
        *value >= 30
    });
    assert_eq!(extract.size_hint(), (0, Some(3)));
    let mut removed = extract.by_ref().map(|(_, value)| value).collect::<Vec<_>>();
    assert_eq!(extract.next(), None);
    drop(extract);
    removed.sort();
    assert_eq!(removed, [31, 41]);
    assert_eq!(map.get("red"), Some(&23));
    assert_eq!(map.len(), 1);
}

fn set() {
    let mut left = HashSet::from([1, 2, 3, 4]);
    let right = HashSet::from([3, 4, 5]);
    let _ = left.hasher();
    left.try_reserve(20).unwrap();
    assert!(left.try_reserve(usize::MAX).is_err());
    assert!(!left.is_superset(&right));
    assert_eq!(left.replace(3), Some(3));
    let mut values = left.intersection(&right).cloned().collect::<Vec<_>>();
    values.sort();
    assert_eq!(values, [3, 4]);
    let union = left.union(&right);
    assert_eq!(union.size_hint(), (4, Some(7)));
    let mut values = union.clone().cloned().collect::<Vec<_>>();
    values.sort();
    assert_eq!(values, [1, 2, 3, 4, 5]);
    let mut values = left.symmetric_difference(&right).cloned().collect::<Vec<_>>();
    values.sort();
    assert_eq!(values, [1, 2, 5]);
    let mut extract = left.extract_if(|value| *value % 2 == 0);
    assert_eq!(format!("{extract:?}"), "ExtractIf { .. }");
    let removed = extract.next().unwrap();
    assert!(removed == 2 || removed == 4);
    drop(extract);
    assert_eq!(left.len(), 3);
    assert!(!left.contains(&removed));
    assert!(left.contains(&(6 - removed)));
}

#[cfg(panic = "unwind")]
fn unwind() {
    use std::panic::{AssertUnwindSafe, catch_unwind, set_hook, take_hook};

    let old_hook = take_hook();
    set_hook(Box::new(|_| {}));

    let mut heap = BinaryHeap::from([8, 3, 7, 5, 2, 4]);
    let first = *heap.peek().unwrap();
    let mut calls = 0;
    let result = catch_unwind(AssertUnwindSafe(|| {
        heap.retain(|_| {
            calls += 1;
            if calls == 2 {
                panic!("stop retaining");
            }
            false
        });
    }));
    assert!(result.is_err());
    assert_eq!(first, 8);
    assert_eq!(heap.pop(), Some(7));
    assert_eq!(heap.len(), 4);

    let mut list = LinkedList::from([1, 2, 3]);
    let mut extract = list.extract_if(|value| {
        if *value == 2 {
            *value = 20;
            panic!("stop extracting");
        }
        true
    });
    assert_eq!(extract.next(), Some(1));
    assert!(catch_unwind(AssertUnwindSafe(|| { extract.next(); })).is_err());
    assert_eq!(extract.next(), Some(3));
    drop(extract);
    assert_eq!(list.into_iter().collect::<Vec<_>>(), [20]);

    let mut map = HashMap::from([(1, 10), (2, 20)]);
    let mut extract = map.extract_if(|key, value| {
        *value += 1;
        if *key == 1 {
            panic!("stop extracting");
        }
        false
    });
    assert!(catch_unwind(AssertUnwindSafe(|| { extract.next(); })).is_err());
    assert_eq!(extract.next(), None);
    drop(extract);
    assert_eq!(map.get(&1), Some(&11));
    assert_eq!(map.get(&2), Some(&21));
    assert!(catch_unwind(AssertUnwindSafe(|| { map.get_disjoint_mut([&1, &1]); })).is_err());
    assert_eq!(map.len(), 2);

    set_hook(old_hook);
}

fn main() {
    assert!(matches!(Bound::Included(1), Bound::Included(1)));
    linked_list();
    heap();
    map();
    set();
    #[cfg(panic = "unwind")]
    unwind();
    println!("collection extraction and disjoint values");
}
