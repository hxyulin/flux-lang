// Enough inserts and removes, in random and sorted order, that nodes split,
// merge and take entries from their siblings; each map is checked against a
// sorted vector.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{self, Excluded, Included, Unbounded};

thread_local!(static DROPS: Cell<usize> = const { Cell::new(0) });

/// Counts its drops.
#[derive(Debug, PartialEq)]
struct Tracked(u32);

impl Drop for Tracked {
    fn drop(&mut self) {
        DROPS.with(|drops| drops.set(drops.get() + 1));
    }
}

fn drops() -> usize {
    DROPS.with(|drops| drops.get())
}

struct Rng(u64);

impl Rng {
    fn next(&mut self, bound: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound as u64) as u32
    }
}

fn model_insert(model: &mut Vec<(u32, u32)>, key: u32, value: u32) -> Option<u32> {
    match model.binary_search_by_key(&key, |entry| entry.0) {
        Ok(i) => Some(std::mem::replace(&mut model[i].1, value)),
        Err(i) => {
            model.insert(i, (key, value));
            None
        }
    }
}

fn model_remove(model: &mut Vec<(u32, u32)>, key: u32) -> Option<u32> {
    let i = model.binary_search_by_key(&key, |entry| entry.0).ok()?;
    Some(model.remove(i).1)
}

fn check(map: &BTreeMap<u32, u32>, model: &[(u32, u32)]) {
    assert_eq!(map.len(), model.len());
    assert!(map.iter().map(|(&k, &v)| (k, v)).eq(model.iter().copied()));
    assert!(map.iter().rev().map(|(&k, &v)| (k, v)).eq(model.iter().rev().copied()));
    assert_eq!(map.first_key_value().map(|(&k, &v)| (k, v)), model.first().copied());
    assert_eq!(map.last_key_value().map(|(&k, &v)| (k, v)), model.last().copied());
}

fn checksum(map: &BTreeMap<u32, u32>) -> u64 {
    map.iter().fold(0u64, |sum, (&k, &v)| sum.wrapping_mul(31).wrapping_add((k as u64) << 20 ^ v as u64))
}

fn random_operations() {
    let mut rng = Rng(0x9e3779b97f4a7c15);
    let mut map = BTreeMap::new();
    let mut model = Vec::new();
    for step in 0..30_000u32 {
        let key = rng.next(4000);
        match rng.next(8) {
            0..=3 => assert_eq!(map.insert(key, step), model_insert(&mut model, key, step)),
            4 | 5 => assert_eq!(map.remove(&key), model_remove(&mut model, key)),
            6 => {
                let value = *map.entry(key).and_modify(|value| *value += 1).or_insert(step);
                let expected = match model.binary_search_by_key(&key, |entry| entry.0) {
                    Ok(i) => {
                        model[i].1 += 1;
                        model[i].1
                    }
                    Err(i) => {
                        model.insert(i, (key, step));
                        step
                    }
                };
                assert_eq!(value, expected);
            }
            _ => assert_eq!(map.get(&key), model.binary_search_by_key(&key, |entry| entry.0).ok().map(|i| &model[i].1)),
        }
        if step % 1000 == 0 {
            check(&map, &model);
        }
    }
    check(&map, &model);
    println!("random: {} entries, checksum {}", map.len(), checksum(&map));
    // Empty it from a random order, which merges nodes up to the root.
    let mut keys: Vec<u32> = model.iter().map(|entry| entry.0).collect();
    for i in (1..keys.len()).rev() {
        keys.swap(i, rng.next(i as u32 + 1) as usize);
    }
    for (n, key) in keys.iter().enumerate() {
        assert_eq!(map.remove(key), model_remove(&mut model, *key));
        if n % 250 == 0 {
            check(&map, &model);
        }
    }
    assert!(map.is_empty() && map.iter().next().is_none() && map.range(..).next().is_none());
    map.insert(7, 7);
    println!("emptied and reused: {:?}", map);
}

fn sorted_operations() {
    for size in [1u32, 11, 12, 13, 67, 144, 145, 1000, 3001] {
        let mut ascending = BTreeMap::new();
        for key in 0..size {
            ascending.insert(key, key);
        }
        let mut descending = BTreeMap::new();
        for key in (0..size).rev() {
            descending.insert(key, key);
        }
        assert!(ascending == descending);
        let mut model: Vec<(u32, u32)> = (0..size).map(|key| (key, key)).collect();
        check(&ascending, &model);
        // Removing from the front takes from right siblings; from the back,
        // from left ones; from the middle, both.
        for key in 0..size / 3 {
            assert_eq!(ascending.pop_first(), Some((key, key)));
            assert_eq!(descending.remove(&(size - 1 - key)), Some(size - 1 - key));
        }
        model.drain(..(size / 3) as usize);
        check(&ascending, &model);
        let mut middle = size / 2;
        while ascending.len() > 1 {
            while !ascending.contains_key(&middle) {
                middle += 1;
                if middle >= size {
                    middle = size / 3;
                }
            }
            ascending.remove(&middle);
            model_remove(&mut model, middle);
        }
        check(&ascending, &model);
        while descending.pop_last().is_some() {}
        println!("sorted {size}: rest {:?}, descending empty {}", ascending, descending.is_empty());
    }
}

fn ranges() {
    let map: BTreeMap<u32, u32> = (0..2000).map(|key| (key * 3, key)).collect();
    let bounds = [0, 1, 2, 3, 299, 300, 301, 2997, 5997, 5998, 6000];
    let mut total = 0u64;
    let mut count = 0usize;
    for &low in &bounds {
        for &high in &bounds {
            let starts = [Included(low), Excluded(low), Unbounded];
            let ends = [Included(high), Excluded(high), Unbounded];
            for start in starts {
                for end in ends {
                    let valid = match (start, end) {
                        (Included(a) | Excluded(a), Included(b) | Excluded(b)) => a < b || (a == b && !matches!((start, end), (Excluded(_), Excluded(_)))),
                        _ => true,
                    };
                    if !valid {
                        continue;
                    }
                    let inside = |key: u32| {
                        (match start { Included(a) => key >= a, Excluded(a) => key > a, Unbounded => true })
                            && (match end { Included(b) => key <= b, Excluded(b) => key < b, Unbounded => true })
                    };
                    let expected: Vec<u32> = (0..2000).map(|key| key * 3).filter(|&key| inside(key)).collect();
                    let range: (Bound<u32>, Bound<u32>) = (start, end);
                    assert!(map.range(range).map(|(&k, _)| k).eq(expected.iter().copied()));
                    assert!(map.range(range).rev().map(|(&k, _)| k).eq(expected.iter().rev().copied()));
                    // Alternate ends until they meet.
                    let mut iter = map.range(range);
                    let (mut front, mut back) = (0, expected.len());
                    while front < back {
                        assert_eq!(iter.next().map(|(&k, _)| k), Some(expected[front]));
                        front += 1;
                        if front < back {
                            back -= 1;
                            assert_eq!(iter.next_back().map(|(&k, _)| k), Some(expected[back]));
                        }
                    }
                    assert!(iter.next().is_none() && iter.next_back().is_none());
                    total += expected.iter().map(|&key| key as u64).sum::<u64>();
                    count += 1;
                }
            }
        }
    }
    println!("ranges: {count} checked, sum {total}");
    let mut map = map;
    for (_, value) in map.range_mut(300..=600) {
        *value += 100_000;
    }
    for (_, value) in map.range_mut((Excluded(5000), Unbounded)).rev() {
        *value *= 2;
    }
    println!("range_mut: {} {} {:?} {:?}", map[&300], map[&600], map.get(&603), map.last_key_value());
    println!("syntax: {:?} {:?} {:?}", map.range(..=6).collect::<Vec<_>>(), map.range(5990..).collect::<Vec<_>>(), map.range(9..12).collect::<Vec<_>>());
}

fn bulk_and_structure() {
    let mut rng = Rng(12345);
    let entries: Vec<(u32, u32)> = (0..5000).map(|i| (rng.next(3000), i)).collect();
    let map: BTreeMap<u32, u32> = entries.iter().copied().collect();
    let mut grown = BTreeMap::new();
    for &(key, value) in &entries {
        grown.insert(key, value);
    }
    assert!(map == grown);
    let copy = map.clone();
    assert!(copy == map);
    println!("collected: {} entries, checksum {}", map.len(), checksum(&map));
    for split in [0u32, 1, 1500, 2999, 3000] {
        let mut lower = map.clone();
        let upper = lower.split_off(&split);
        assert!(lower.keys().all(|&key| key < split) && upper.keys().all(|&key| key >= split));
        let (lower_len, upper_len) = (lower.len(), upper.len());
        let mut joined = upper;
        joined.append(&mut lower);
        assert!(lower.is_empty() && joined == map);
        println!("split at {split}: {lower_len} + {upper_len}");
    }
    let mut odd = map.clone();
    odd.retain(|&key, value| {
        *value += 1;
        key % 2 == 1
    });
    let mut taken: Vec<u32> = odd.extract_if(1000..2000, |&key, _| key % 3 == 0).map(|(key, _)| key).collect();
    taken.truncate(5);
    println!("retained {}, taken {:?}, checksum {}", odd.len(), taken, checksum(&odd));
    let mut entry_map = map.clone();
    if let Some(mut first) = entry_map.first_entry() {
        *first.get_mut() = 1;
        first.insert(2);
    }
    if let Some(last) = entry_map.last_entry() {
        println!("last entry removed: {:?}", last.remove_entry());
    }
    let mut vacant = 0;
    for key in 2990..3010 {
        if let std::collections::btree_map::Entry::Vacant(entry) = entry_map.entry(key) {
            let occupied = entry.insert_entry(key * 10);
            vacant += *occupied.get();
        }
    }
    println!("entries: first {:?}, vacant sum {vacant}, len {}", entry_map.first_key_value(), entry_map.len());
}

fn drop_counts() {
    let before = drops();
    let mut map = BTreeMap::new();
    for key in 0..3000u32 {
        map.insert(key * 7 % 3001, Tracked(key));
    }
    let replaced = map.insert(5, Tracked(9999));
    assert!(replaced.is_some());
    drop(replaced);
    for key in (0..3001).step_by(3) {
        map.remove(&key);
    }
    println!("after removes: {} dropped, {} left", drops() - before, map.len());
    let mut iter = map.into_iter();
    let first = iter.next();
    let last = iter.next_back();
    println!("ends: {:?} {:?}", first.as_ref().map(|e| e.0), last.as_ref().map(|e| e.0));
    drop(iter);
    drop((first, last));
    println!("all dropped: {}", drops() - before);
    let set: BTreeSet<u32> = (0..2500).map(|i| i * 13 % 2503).collect();
    let other: BTreeSet<u32> = (0..2500).step_by(4).collect();
    println!(
        "sets: {} {} {} {}",
        set.len(),
        set.intersection(&other).count(),
        set.difference(&other).count(),
        set.range(100..200).rev().take(3).map(|v| v.to_string()).collect::<Vec<_>>().join(",")
    );
}

fn main() {
    random_operations();
    sorted_operations();
    ranges();
    bulk_and_structure();
    drop_counts();
}
