// Ordering `BTreeSet`s, their set operators, and the strategies rustc picks
// for `intersection` and `difference` from the sets' sizes and ends.
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

thread_local!(static COMPARISONS: Cell<usize> = const { Cell::new(0) });

#[derive(Clone, Debug, PartialEq, Eq)]
struct Counted(u32);
impl PartialOrd for Counted {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Counted {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        COMPARISONS.set(COMPARISONS.get() + 1);
        self.0.cmp(&other.0)
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Group {
    members: BTreeSet<&'static str>,
    rank: u8,
}

fn main() {
    let mut sets = vec![
        BTreeSet::from([3, 4]),
        BTreeSet::from([1, 5, 9]),
        BTreeSet::new(),
        BTreeSet::from([1, 5]),
        BTreeSet::from([2]),
    ];
    sets.sort();
    println!("{sets:?}");
    let mut keyed = BTreeMap::new();
    for set in &sets {
        keyed.insert(set.clone(), set.len());
    }
    println!("{keyed:?}");
    let a = Group { members: BTreeSet::from(["x", "y"]), rank: 1 };
    let b = Group { members: BTreeSet::from(["x", "z"]), rank: 0 };
    println!("{:?} {}", a.cmp(&b), a < b);

    let ranges = [0..0, 0..1, 0..40, 10..20, 39..60, 40..60, 19..20, 0..400, 200..1000];
    for left in &ranges {
        for right in &ranges {
            let l: BTreeSet<i32> = left.clone().step_by(3).collect();
            let r: BTreeSet<i32> = right.clone().step_by(2).collect();
            println!(
                "{left:?} {right:?} {:?} {:?} {:?} {:?} {:?} {:?} {}{}{}",
                (&l & &r).iter().sum::<i32>(),
                (&l - &r).iter().sum::<i32>(),
                (&l | &r).iter().sum::<i32>(),
                (&l ^ &r).iter().sum::<i32>(),
                l.difference(&r).size_hint(),
                l.intersection(&r).size_hint(),
                l.is_disjoint(&r) as u8,
                l.is_subset(&r) as u8,
                l.is_superset(&r) as u8,
            );
            assert_eq!(l.difference(&r).clone().min(), l.difference(&r).next());
        }
    }

    let small = BTreeSet::from([2, 5]);
    let large: BTreeSet<i32> = (0..40).collect();
    println!("{:?}", small.difference(&BTreeSet::from([1, 5, 7])));
    println!("{:?}", BTreeSet::from([3]).difference(&BTreeSet::from([4])));
    println!("{:?}", small.intersection(&BTreeSet::from([1, 5, 7])));
    println!("{:?}", small.intersection(&BTreeSet::from([5, 6])));
    println!("{:?} {:?}", small.intersection(&large), small.difference(&large));
    println!("{:?}", BTreeSet::from([1, 2]).into_iter());

    // A small set is looked up in a large one instead of going through both.
    let large: BTreeSet<Counted> = (0..10_000).map(Counted).collect();
    let small: BTreeSet<Counted> = (5000..5010).map(Counted).collect();
    COMPARISONS.set(0);
    let found = large.intersection(&small).count() + small.difference(&large).count();
    println!("{found} {}", COMPARISONS.get() < 1000);
}
