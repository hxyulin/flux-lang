// A map allocates each node by itself and frees it once: after its last entry
// is gone, or when an iterator leaves it, from either end. Entries drop in key
// order, the key before its value.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Included, Unbounded};
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};

struct Counting;
static BLOCKS: AtomicIsize = AtomicIsize::new(0);
static BYTES: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        BLOCKS.fetch_add(1, Relaxed);
        BYTES.fetch_add(layout.size() as isize, Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        BLOCKS.fetch_sub(1, Relaxed);
        BYTES.fetch_sub(layout.size() as isize, Relaxed);
        unsafe { System.dealloc(block, layout) }
    }
    unsafe fn realloc(&self, block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        BYTES.fetch_add(size as isize - layout.size() as isize, Relaxed);
        unsafe { System.realloc(block, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Runs `f`, and checks that it frees what it allocates.
fn balanced<R>(name: &str, f: impl FnOnce() -> R) {
    let before = (BLOCKS.load(Relaxed), BYTES.load(Relaxed));
    drop(f());
    let after = (BLOCKS.load(Relaxed), BYTES.load(Relaxed));
    assert_eq!(after, before, "{name}");
}

thread_local!(static DROPS: RefCell<Vec<(char, u32)>> = const { RefCell::new(Vec::new()) });

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key(u32);
#[derive(Clone)]
struct Value(u32);
impl Drop for Key {
    fn drop(&mut self) {
        DROPS.with_borrow_mut(|d| d.push(('k', self.0)));
    }
}
impl Drop for Value {
    fn drop(&mut self) {
        DROPS.with_borrow_mut(|d| d.push(('v', self.0)));
    }
}

fn logged(n: u32) -> BTreeMap<Key, Value> {
    let mut map = BTreeMap::new();
    for i in 0..n {
        let i = i * 7919 % n;
        map.insert(Key(i), Value(i));
    }
    map
}

fn drops() -> Vec<(char, u32)> {
    DROPS.with_borrow_mut(std::mem::take)
}

/// A key that wants more than the alignment of a node's links.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(align(64))]
struct Wide(u8);

const SIZES: [u32; 9] = [0, 1, 5, 11, 12, 23, 100, 1009, 5003];

fn main() {
    DROPS.with_borrow_mut(|d| d.reserve(40_000));
    for n in SIZES {
        // Built by insertion, dropped whole.
        let map = logged(n);
        assert_eq!(map.len(), n as usize);
        drops();
        drop(map);
        let expected: Vec<_> = (0..n).flat_map(|i| [('k', i), ('v', i)]).collect();
        assert_eq!(drops(), expected);

        // Taken apart from both ends, the rest dropped.
        for (front, back) in [(0, 0), (n, 0), (0, n), (n / 3, n / 2), (1, 1), (12, 0), (0, 12)] {
            let mut iter = logged(n).into_iter();
            drops();
            let mut taken = 0;
            for i in 0..front.min(n) {
                let (key, value) = iter.next().unwrap();
                assert_eq!((key.0, value.0), (i, i));
                taken += 1;
            }
            for i in 0..back.min(n - taken) {
                let (key, value) = iter.next_back().unwrap();
                assert_eq!((key.0, value.0), (n - 1 - i, n - 1 - i));
            }
            let left = iter.len() as u32;
            drops();
            drop(iter);
            let expected: Vec<_> = (taken..taken + left).flat_map(|i| [('k', i), ('v', i)]).collect();
            assert_eq!(drops(), expected, "{n} {front} {back}");
        }
    }
    DROPS.with_borrow_mut(|d| *d = Vec::with_capacity(40_000));

    for n in SIZES {
        let text = |i: u32| format!("key number {i:08}");
        let build = || (0..n).map(|i| (i * 7919 % n, text(i))).fold(BTreeMap::new(), |mut m, (i, t)| { m.insert(i, t); m });
        balanced("drop", build);
        balanced("collect", || (0..n).map(|i| (i, text(i))).collect::<BTreeMap<_, _>>());
        balanced("numbers", || (0..n).map(|i| (i, i)).collect::<BTreeMap<_, _>>());
        balanced("clone", || { let map = build(); let copy = map.clone(); assert!(copy == map); drop(map); copy });
        balanced("into_iter", || build().into_iter().map(|(_, t)| t.len()).sum::<usize>());
        balanced("into_iter back", || build().into_iter().rev().map(|(_, t)| t.len()).sum::<usize>());
        balanced("into_iter part", || { let mut iter = build().into_iter(); iter.next(); iter.next_back(); iter.nth(20); iter });
        balanced("into_keys", || build().into_keys().take(3).count());
        balanced("remove", || { let mut map = build(); for i in 0..n { assert!(map.remove(&(i * 31 % n.max(1))).is_some() || n % 31 == 0); } map });
        balanced("pop", || { let mut map = build(); while map.pop_first().is_some() { map.pop_last(); } map });
        balanced("refill", || { let mut map = build(); map.retain(|k, _| k % 3 == 0); for i in 0..n { map.insert(i, text(i)); } assert_eq!(map.len(), n as usize); map });
        balanced("split", || { let mut map = build(); let upper = map.split_off(&(n / 3)); (map, upper) });
        balanced("append", || { let mut map = build(); let mut other = build(); map.append(&mut other); (map, other) });
        balanced("clear", || { let mut map = build(); map.clear(); map.insert(1, text(1)); map });
        balanced("entries", || { let mut map = BTreeMap::new(); for i in 0..n { map.entry(i % 37).or_insert_with(|| text(i)).push('x'); } map });
        balanced("wide", || { let mut map = BTreeMap::new(); for i in 0..n { map.insert(Wide(i as u8), i); } assert!(map.keys().all(|k| k as *const Wide as usize % 64 == 0)); map });
        balanced("set", || (0..n).map(|i| text(i)).collect::<BTreeSet<_>>());
        balanced("units", || { let set: BTreeSet<()> = (0..n).map(|_| ()).collect(); assert_eq!(set.len(), n.min(1) as usize); set });

        // Steps from both ends meet once, at every place they can.
        let map: BTreeMap<u32, u32> = (0..n).map(|i| (i, i + 1)).collect();
        for front in (0..=n).step_by(1 + n as usize / 50) {
            let mut iter = map.iter();
            let head: u64 = iter.by_ref().take(front as usize).map(|(&k, _)| k as u64).sum();
            let tail: u64 = iter.rev().map(|(&k, _)| k as u64).sum();
            assert_eq!(head + tail, n as u64 * (n as u64).saturating_sub(1) / 2);
            let mut range = map.range(front / 2..front);
            let mut seen = 0;
            while let Some((&k, &v)) = if seen % 3 == 0 { range.next_back() } else { range.next() } {
                assert_eq!(k + 1, v);
                seen += 1;
            }
            assert_eq!(seen, front - front / 2);
            assert!(range.next().is_none() && range.next_back().is_none());
        }
    }

    let mut map: BTreeMap<u32, u32> = (0..200).map(|i| (i * 2, i)).collect();
    for (low, high) in [(0, 0), (0, 1), (1, 1), (21, 22), (22, 23), (23, 23), (300, 399), (398, 398), (399, 500)] {
        let bounds = [(Included(low), Included(high)), (Included(low), Excluded(high)), (Excluded(low), Included(high)), (Unbounded, Excluded(high)), (Excluded(low), Unbounded)];
        for range in bounds {
            let forward: Vec<u32> = map.range(range).map(|(&k, _)| k).collect();
            let mut backward: Vec<u32> = map.range_mut(range).rev().map(|(&k, v)| { *v += 1; k }).collect();
            backward.reverse();
            assert_eq!(forward, backward);
            print!("{} ", forward.len());
        }
    }
    println!("{}", map.values().sum::<u32>());
    println!("{:?}", map.range(95..105));
}
