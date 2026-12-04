// Appending to heaps, draining deques from either side and reusing hash
// tables: contents, capacities and the order of drops.

use std::cell::RefCell;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};

thread_local!(static DROPS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) });

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Loud(u32);

impl Drop for Loud {
    fn drop(&mut self) {
        DROPS.with_borrow_mut(|d| d.push(self.0));
    }
}

fn dropped() -> Vec<u32> {
    DROPS.take()
}

fn heaps() {
    for (a, b) in [(0, 0), (0, 5), (5, 0), (3, 100), (100, 3), (60, 50), (5000, 2), (4000, 3000)] {
        let mut x: BinaryHeap<u32> = (0..a).map(|i| i * 7919 % 1009).collect();
        let mut y: BinaryHeap<u32> = (0..b).map(|i| i * 6101 % 997).collect();
        x.append(&mut y);
        assert!(y.is_empty());
        let top = x.peek().copied();
        let sorted = x.into_sorted_vec();
        println!("{top:?} {} {}", sorted.len(), sorted.is_sorted());
    }
    let mut x: BinaryHeap<()> = vec![(); 3].into();
    x.append(&mut vec![(); 4].into());
    println!("{}", x.len());
}

/// A deque of `0..len` whose first element is at `head` in its buffer.
fn wrapped(len: u32, head: usize) -> VecDeque<Loud> {
    let mut deque = VecDeque::with_capacity(16);
    for _ in 0..head {
        deque.push_back(Loud(0));
        deque.pop_front();
    }
    deque.extend((0..len).map(Loud));
    dropped();
    deque
}

fn deques() {
    let mut digest = 0u64;
    for head in 0..16 {
        for len in [0, 1, 5, 11, 16] {
            for start in 0..=len as usize {
                for end in start..=len as usize {
                    let mut deque = wrapped(len, head);
                    let mut drain = deque.drain(start..end);
                    let taken = (drain.next(), drain.next_back());
                    drop(drain);
                    let order = dropped();
                    let left: Vec<u32> = deque.iter().map(|x| x.0).collect();
                    let expected: Vec<u32> =
                        (0..len).filter(|&x| !(start..end).contains(&(x as usize))).collect();
                    assert_eq!(left, expected, "{head} {len} {start} {end}");
                    deque.push_front(Loud(100));
                    deque.push_back(Loud(200));
                    assert_eq!(deque.len(), left.len() + 2);
                    assert_eq!((deque[0].0, deque[left.len() + 1].0), (100, 200));
                    for byte in format!("{order:?}{taken:?}").bytes() {
                        digest = (digest ^ byte as u64).wrapping_mul(0x100_0000_01b3);
                    }
                    drop((taken, deque));
                    dropped();
                }
            }
        }
    }
    println!("{digest:x}");

    let mut units: VecDeque<()> = vec![(); 9].into();
    println!("{} {}", units.drain(2..5).count(), units.len());

    // A leaked drain leaves the deque in some valid state.
    let mut deque = wrapped(10, 12);
    std::mem::forget(deque.drain(2..4));
    println!("{}", deque.len() <= 10);
    deque.clear();
    deque.push_back(Loud(1));
    println!("{deque:?}");
}

fn tables() {
    let mut map: HashMap<u32, Loud> = HashMap::with_capacity(100);
    let capacity = map.capacity();
    for round in 0..5 {
        for i in 0..40 {
            map.insert(i, Loud(i + round));
        }
        for i in 10..20 {
            map.remove(&i);
        }
        dropped();
        let mut drain = map.drain();
        println!("{} {:?}", drain.len(), drain.size_hint());
        let first = drain.next().unwrap();
        println!("{} {}", first.1.0 == first.0 + round, dropped().len());
        drop(drain);
        println!("{} {}", dropped().len(), map.capacity() == capacity);
        assert!(map.is_empty() && map.iter().next().is_none() && !map.contains_key(&3));
    }

    // Emptying a table that has only removed entries left.
    for i in 0..40 {
        map.insert(i, Loud(i));
    }
    for i in 0..40 {
        map.remove(&i);
    }
    map.clear();
    map.insert(7, Loud(7));
    println!("{map:?} {}", map.capacity() == capacity);
    map.clear();
    map.clear();
    println!("{map:?}");

    // A leaked drain leaks its entries; the map stays usable.
    map.extend((0..9).map(|i| (i, Loud(i))));
    dropped();
    std::mem::forget(map.drain());
    println!("{} {:?}", map.len(), dropped());
    map.insert(1, Loud(1));
    println!("{map:?}");

    let mut set: HashSet<()> = [()].into();
    println!("{:?} {}", set.drain().collect::<Vec<_>>(), set.len());
    let mut none: HashMap<u8, u8> = HashMap::new();
    println!("{} {}", none.drain().count(), none.capacity());
}

fn main() {
    heaps();
    deques();
    tables();
}
