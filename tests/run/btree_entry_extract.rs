use std::collections::{BTreeMap, BTreeSet, btree_map};

#[cfg(panic = "unwind")]
fn extract_cleanup() {
    use std::panic::{self, AssertUnwindSafe};

    let hook = panic::take_hook();
    panic::set_hook(Box::new(|_| {}));
    let mut map = BTreeMap::from([(1, 10), (2, 20), (3, 30), (4, 40)]);
    let mut iter = map.extract_if(.., |key, value| {
        *value *= 2;
        assert_ne!(*key, 2);
        true
    });
    assert_eq!(iter.next(), Some((1, 20)));
    assert!(panic::catch_unwind(AssertUnwindSafe(|| iter.next())).is_err());
    assert_eq!(iter.next(), None);
    drop(iter);
    assert_eq!(
        map.into_iter().collect::<Vec<_>>(),
        [(2, 40), (3, 30), (4, 40)]
    );
    panic::set_hook(hook);
}

fn main() {
    let mut map = BTreeMap::new();
    assert!(map.first_entry().is_none());
    assert!(map.last_entry().is_none());
    for key in (0..16).rev() {
        let entry = match map.entry(key) {
            btree_map::Entry::Vacant(entry) => entry.insert_entry(key * 10),
            btree_map::Entry::Occupied(_) => unreachable!(),
        };
        assert_eq!(*entry.key(), key);
    }
    let mut first = map.first_entry().unwrap();
    assert_eq!(first.insert(99), 0);
    assert_eq!(first.remove_entry(), (0, 99));
    let last = map.last_entry().unwrap();
    assert_eq!(last.remove_entry(), (15, 150));
    assert_eq!(*map.entry(9).insert_entry(90).get(), 90);

    let mut visits = Vec::new();
    let mut removed = map.extract_if(3..=11, |key, value| {
        visits.push(*key);
        *value += 1;
        key % 2 == 0
    });
    assert_eq!(removed.size_hint(), (0, Some(14)));
    assert_eq!(
        format!("{removed:?}"),
        "ExtractIf { peek: Some((3, 30)), .. }"
    );
    assert_eq!(removed.next(), Some((4, 41)));
    assert_eq!(removed.size_hint(), (0, Some(13)));
    drop(removed);
    assert_eq!(visits, [3, 4]);
    assert_eq!(map.get(&3), Some(&31));
    assert_eq!(map.get(&5), Some(&50));
    assert!(map.extract_if(12..4, |_, _| true).next().is_none());
    let evens: Vec<_> = map.extract_if(3..=11, |key, _| key % 2 == 0).collect();
    assert_eq!(evens, [(6, 60), (8, 80), (10, 100)]);
    let rest: Vec<_> = map.into_keys().collect();
    assert_eq!(rest, [1, 2, 3, 5, 7, 9, 11, 12, 13, 14]);

    let mut set = BTreeSet::from([String::from("be"), String::from("rust")]);
    let mut replacement = String::with_capacity(100);
    replacement.push_str("rust");
    let ptr = replacement.as_ptr();
    let old = set.replace(replacement).unwrap();
    assert_eq!(old, "rust");
    assert_eq!(set.get("rust").unwrap().as_ptr(), ptr);
    assert!(set.is_superset(&BTreeSet::from([String::from("rust")])));
    assert!(!set.is_subset(&BTreeSet::from([String::from("be")])));
    let mut high = set.split_off("go");
    let taken = high.take("rust").unwrap();
    assert_eq!(taken.as_ptr(), ptr);
    assert_eq!(set.pop_last().as_deref(), Some("be"));

    let mut numbers = BTreeSet::from([1, 2, 3, 4, 5, 6]);
    let mut removed = numbers.extract_if(2..5, |key| key % 2 == 0);
    assert_eq!(format!("{removed:?}"), "ExtractIf { peek: Some(2), .. }");
    assert_eq!(removed.next(), Some(2));
    assert_eq!(removed.next(), Some(4));
    assert_eq!(removed.next(), None);
    assert_eq!(removed.next(), None);
    assert_eq!(removed.size_hint(), (0, Some(4)));
    drop(removed);
    assert_eq!(numbers.into_iter().collect::<Vec<_>>(), [1, 3, 5, 6]);
    #[cfg(panic = "unwind")]
    extract_cleanup();
    println!("ordered map entries and set extraction");
}
