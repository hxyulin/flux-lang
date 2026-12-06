// Hash table storage: capacities while growing and shrinking, deleted slots
// reused and rehashed in place under a colliding hasher, the entry API,
// iteration counts, drops, retain, drain and extract_if, checked against a
// BTreeMap model. Output never depends on iteration order.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

thread_local!(static DROPS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) });

#[derive(Debug, PartialEq, Eq, Hash, Clone)]
struct Loud(u32);

impl Drop for Loud {
    fn drop(&mut self) {
        DROPS.with_borrow_mut(|d| d.push(self.0));
    }
}

/// The number and sum of the values dropped since the last call.
fn dropped() -> (usize, u32) {
    let drops = DROPS.take();
    (drops.len(), drops.iter().sum())
}

/// Every key hashes the same, so every lookup probes one long run.
#[derive(Default)]
struct Flat;

impl Hasher for Flat {
    fn write(&mut self, _: &[u8]) {}
    fn finish(&self) -> u64 {
        0x0123_4567_89ab_cdef
    }
}

type FlatMap<K, V> = HashMap<K, V, BuildHasherDefault<Flat>>;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn sorted<T: Ord>(items: impl Iterator<Item = T>) -> Vec<T> {
    let mut items: Vec<T> = items.collect();
    items.sort();
    items
}

fn growth() {
    let mut map = HashMap::new();
    let mut capacities = vec![map.capacity()];
    for key in 0..2000u32 {
        map.insert(key, key * 3);
        if capacities.last() != Some(&map.capacity()) {
            capacities.push(map.capacity());
        }
    }
    println!("{capacities:?}");
    let small: Vec<usize> = [0, 1, 3, 4, 7, 8, 14, 15, 29, 100]
        .iter()
        .map(|&n| HashSet::<u8>::with_capacity(n).capacity())
        .collect();
    let wide: Vec<usize> = [0, 1, 3, 4, 7, 8, 14, 15, 29, 100]
        .iter()
        .map(|&n| HashMap::<u64, [u8; 24]>::with_capacity(n).capacity())
        .collect();
    println!("{small:?} {wide:?}");
    for key in 0..1900 {
        map.remove(&key);
    }
    map.shrink_to(500);
    let after_shrink_to = map.capacity();
    map.shrink_to_fit();
    println!("{} {after_shrink_to} {}", map.len(), map.capacity());
    map.clear();
    map.shrink_to_fit();
    println!("{} {}", map.capacity(), map.get(&1).is_none());
    map.reserve(10);
    println!("{} {}", map.capacity(), map.try_reserve(usize::MAX).is_err());
}

fn deleted_slots() {
    let mut map: FlatMap<u32, Loud> = FlatMap::with_capacity_and_hasher(100, Default::default());
    let capacity = map.capacity();
    for key in 0..capacity as u32 {
        map.insert(key, Loud(key));
    }
    for key in 0..capacity as u32 - 10 {
        map.remove(&key);
    }
    println!("{capacity} {} {:?}", map.len(), dropped());
    // Inserting into a table full of deleted slots rehashes it in place.
    let mut next = 1000;
    while map.len() < capacity / 2 - 1 {
        map.insert(next, Loud(next));
        next += 1;
    }
    let found = (0..next).filter(|key| map.contains_key(key)).count();
    println!("{} {found} {} {:?}", map.len(), map.iter().count(), dropped());
    for key in 1000..next {
        assert_eq!(map.remove(&key), Some(Loud(key)));
    }
    let left = sorted(map.keys().copied());
    println!("{left:?} {:?}", dropped());
    drop(map);
    println!("{:?}", dropped());
}

fn entries() {
    let text = "the cat and the dog and the bird saw the cat";
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for word in text.split(' ') {
        *counts.entry(word).or_insert(0) += 1;
    }
    let mut lengths: HashMap<String, usize> = HashMap::new();
    for word in text.split(' ') {
        lengths
            .entry(word.to_uppercase())
            .and_modify(|n| *n += 100)
            .or_insert_with_key(|key| key.len());
    }
    println!("{:?}", sorted(counts.iter().map(|(k, v)| (*k, *v))));
    println!("{:?}", sorted(lengths.iter().map(|(k, v)| (k.clone(), *v))));
    match counts.entry("fish") {
        std::collections::hash_map::Entry::Vacant(entry) => println!("vacant {}", entry.into_key()),
        std::collections::hash_map::Entry::Occupied(_) => unreachable!(),
    }
    if let std::collections::hash_map::Entry::Occupied(entry) = counts.entry("dog") {
        println!("{:?}", entry.remove_entry());
    }
    let entry = counts.entry("eel").insert_entry(9);
    println!("{} {}", entry.key(), entry.get());
    *counts.entry("ant").or_default() += 2;
    println!("{} {:?} {:?}", counts.len(), counts.get("ant"), counts.get("dog"));
    let [the, cat, none] = counts.get_disjoint_mut(["the", "cat", "yak"]);
    std::mem::swap(the.unwrap(), cat.unwrap());
    println!("{}", none.is_none());
    println!("{:?} {:?}", counts["the"], counts["cat"]);
}

fn iteration_and_drops() {
    let mut map: HashMap<u32, Loud> = (0..500).map(|key| (key, Loud(key))).collect();
    println!("{} {} {} {}", map.len(), map.iter().len(), map.keys().count(), map.values().len());
    for (key, value) in map.iter_mut() {
        value.0 = key + 10_000;
    }
    for value in map.values_mut() {
        value.0 -= 10_000;
    }
    let total: u32 = map.values().map(|value| value.0).sum();
    println!("{total} {:?}", dropped());
    // Overwriting drops the old value; the key stays.
    map.insert(7, Loud(70_000));
    println!("{:?} {:?}", dropped(), map.remove(&7).map(|value| value.0));
    println!("{:?}", dropped());
    map.retain(|key, _| key % 3 != 0);
    println!("{} {:?}", map.len(), dropped());
    let all_fives = map.extract_if(|key, _| key % 5 == 0).count();
    println!("{all_fives} {} {:?}", map.len(), dropped());
    // Which ten go first depends on the order, so only counts are printed
    // from here on.
    let extracted = map.extract_if(|key, _| key % 7 == 0).take(10).count();
    println!("{extracted} {} {}", map.len(), dropped().0);
    let copy = map.clone();
    println!("{} {}", copy == map, copy.len());
    let mut drain = map.drain();
    let first: Vec<u32> = drain.by_ref().take(25).map(|(key, _)| key).collect();
    drop(drain);
    println!("{} {} {}", first.len(), map.len(), dropped().0);
    map.insert(1, Loud(1));
    println!("{} {}", map.len(), map.capacity() >= 300);
    drop(map);
    let mut into = copy.into_iter();
    let taken = into.by_ref().take(40).count();
    println!("{taken} {}", into.len());
    drop(into);
    println!("{}", dropped().0);
    let values: HashMap<u32, u32> = (0..100).map(|key| (key, key * key)).collect();
    let keys: u32 = values.clone().into_keys().sum();
    let squares: u32 = values.into_values().sum();
    println!("{keys} {squares}");
}

fn sets() {
    let a: HashSet<u32> = (0..60).filter(|n| n % 2 == 0).collect();
    let b: HashSet<u32> = (0..60).filter(|n| n % 3 == 0).collect();
    println!("{:?}", sorted(a.intersection(&b).copied()));
    println!("{} {} {}", a.union(&b).count(), a.difference(&b).count(), a.symmetric_difference(&b).count());
    let mut c = a.clone();
    c.extend(&b);
    c.extend([100, 101]);
    println!("{} {} {}", c.len(), c.is_superset(&a), c.contains(&101));
    c.retain(|n| n % 4 == 0);
    println!("{:?} {:?}", c.take(&8), c.replace(12));
    let drained = sorted(c.drain());
    println!("{} {} {:?}", drained.len(), c.is_empty(), &drained[..5]);
    let mut unit: HashSet<()> = HashSet::new();
    println!("{} {} {}", unit.insert(()), unit.insert(()), unit.len());
    let mut bytes: HashSet<u8> = (0..=255).collect();
    bytes.retain(|b| b % 64 == 0);
    println!("{:?}", sorted(bytes.into_iter()));
}

fn model() {
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut map: HashMap<u64, u64> = HashMap::new();
    let mut flat: FlatMap<u64, u64> = FlatMap::default();
    let mut model = BTreeMap::new();
    for step in 0..60_000u64 {
        let key = rng.next() % 4096;
        match rng.next() % 4 {
            0 | 1 => {
                let old = model.insert(key, step);
                assert_eq!(map.insert(key, step), old);
                if key < 300 {
                    assert_eq!(flat.insert(key, step), old);
                }
            }
            2 => {
                let old = model.remove(&key);
                assert_eq!(map.remove(&key), old);
                if key < 300 {
                    assert_eq!(flat.remove(&key), old);
                }
            }
            _ => assert_eq!(map.get(&key), model.get(&key)),
        }
    }
    assert_eq!(map.len(), model.len());
    assert!(model.iter().all(|(key, value)| map[key] == *value));
    assert_eq!(flat.len(), model.range(..300).count());
    let sum: u64 = map.iter().map(|(key, value)| key ^ value).fold(0, u64::wrapping_add);
    println!("{} {} {sum}", map.len(), flat.len());
}

fn main() {
    growth();
    deleted_slots();
    entries();
    iteration_and_drops();
    sets();
    model();
}
