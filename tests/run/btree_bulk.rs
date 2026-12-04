// Maps collected from iterators are built at once; they behave as maps that
// grew, except that the last of equal keys stays, as in std.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Included, Unbounded};

thread_local!(static DROPS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) });

/// Ordered by `rank` alone.
#[derive(Debug)]
struct Key {
    rank: u32,
    tag: u32,
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.rank == other.rank
    }
}
impl Eq for Key {}
impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        self.rank.cmp(&other.rank)
    }
}
impl Drop for Key {
    fn drop(&mut self) {
        DROPS.with_borrow_mut(|d| d.push(self.tag));
    }
}

fn keys(n: u32, ranks: u32) -> impl Iterator<Item = Key> {
    (0..n).map(move |tag| Key { rank: tag * 7 % ranks, tag })
}

fn main() {
    let map: BTreeMap<Key, u32> = keys(12, 5).zip(100..).collect();
    println!("{map:?}");
    println!("{:?}", DROPS.take());
    let mut grown = BTreeMap::new();
    grown.extend(keys(12, 5).zip(100..));
    println!("{grown:?} {}", grown == map);
    let set: BTreeSet<Key> = keys(9, 4).collect();
    println!("{set:?}");
    println!("{:?}", BTreeSet::from([Key { rank: 1, tag: 1 }, Key { rank: 1, tag: 2 }]));
    drop((map, grown, set));
    let mut dropped = DROPS.take();
    dropped.sort();
    println!("{dropped:?}");

    let mut digest = 0u64;
    let mut add = |text: String| {
        for byte in text.bytes() {
            digest = (digest ^ byte as u64).wrapping_mul(0x100_0000_01b3);
        }
    };
    for n in (0..40).chain([63, 64, 65, 1000]) {
        let mut map: BTreeMap<u32, u32> = (0..n).map(|i| (i * 2, i)).rev().collect();
        assert_eq!(map.len(), n as usize);
        // From both ends, until they meet.
        let mut iter = map.iter();
        while let (front, Some(back)) = (iter.next(), iter.next_back()) {
            add(format!("{front:?}{back:?}{}", iter.len()));
        }
        assert!(iter.next().is_none() && iter.next_back().is_none());
        for (key, value) in map.iter_mut().rev().step_by(3) {
            *value += key;
        }
        for (lower, upper) in [(0, 9), (3, 3), (5, 6), (7, 900), (2 * n, 2 * n + 3)] {
            let bounds = [
                (Included(lower), Included(upper)),
                (Excluded(lower), Included(upper)),
                (Included(lower), Excluded(upper)),
                (Unbounded, Excluded(upper)),
                (Excluded(lower), Unbounded),
            ];
            for bound in bounds {
                let mut range = map.range(bound);
                let ends = (range.next_back(), range.next());
                add(format!("{ends:?}{range:?}"));
                let mut range = map.range_mut(bound);
                if let (Some(a), Some(b)) = (range.next(), range.next_back()) {
                    std::mem::swap(a.1, b.1);
                }
                range.for_each(|(_, value)| *value += 1);
            }
        }
        // The map can change like any other.
        for i in 0..n {
            match i % 4 {
                0 => drop(map.remove(&(i * 2))),
                1 => drop(map.insert(i * 2 + 1, i)),
                2 => *map.entry(i * 3).or_default() += 5,
                _ => drop((map.pop_first(), map.pop_last())),
            }
        }
        let upper = map.split_off(&n);
        add(format!("{map:?}{upper:?}"));
        let mut owned = upper.into_iter();
        let ends = (owned.next(), owned.next_back(), owned.len());
        add(format!("{ends:?}{owned:?}"));
        add(format!("{:?}", owned.rev().collect::<Vec<_>>()));
    }
    println!("{digest:x}");
}
