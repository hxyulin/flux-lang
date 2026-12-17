//! The items of a crate by name, to compare them with another build's.
//!
//! Items are numbered as a build collects them, so one new function moves the
//! numbers of those behind it. [`CrateRows`] names each item by its path and
//! hashes what compiled code can read of it. [`compare`] finds how two builds
//! of a program number the items that both have, and which crates a changed
//! item can affect.

use std::ops::Range;
use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};

use super::{IdKind, IdMap};

/// The kinds of items that types and instances refer to.
pub const ROW_KINDS: [IdKind; 4] = [
    IdKind::Function,
    IdKind::Struct,
    IdKind::Trait,
    IdKind::Const,
];

/// The number of an item that the other build does not have.
pub const REMOVED: u32 = u32::MAX;

fn table_of(kind: IdKind) -> Option<usize> {
    ROW_KINDS.iter().position(|&other| other == kind)
}

/// The name of each item that does not depend on the other items' number, for
/// hashes that compare two builds. Encoding an item without a name fails.
#[derive(Debug, Default)]
pub struct ItemNames {
    /// By [`IdKind`], the first named item and the names from there on. The
    /// compiler numbers the items before it, of the built-in crates.
    tables: [(u32, Vec<u64>); 11],
}

impl ItemNames {
    /// Starts the table of `kind` after the built-in crates' items.
    pub fn start(&mut self, kind: IdKind, first: u32) {
        self.tables[kind as usize].0 = first;
    }

    pub fn insert(&mut self, kind: IdKind, raw: u32, name: u64) {
        let (first, names) = &mut self.tables[kind as usize];
        let row = (raw - *first) as usize;
        if names.len() <= row {
            names.resize(row + 1, 0);
        }
        names[row] = name;
    }

    pub(super) fn get(&self, kind: IdKind, raw: u32) -> Option<u64> {
        match kind {
            // Only name resolution and diagnostics read these.
            IdKind::Module
            | IdKind::TypeAlias
            | IdKind::Macro
            | IdKind::MacroScope
            | IdKind::File => Some(0),
            _ => {
                let (first, names) = &self.tables[kind as usize];
                match raw.checked_sub(*first) {
                    None => Some(u64::from(raw)),
                    Some(row) => (names.get(row as usize).copied()).filter(|&name| name != 0),
                }
            }
        }
    }
}

/// An item's name and a hash of what compiled code reads of it. See
/// [`HIDDEN`].
pub type Row = (u64, u64);

/// The bit of a row's hash that is set if no dependent can reach the item.
pub const HIDDEN: u64 = 1;

/// What [`CrateRows::new`] puts together.
#[derive(Debug, Default)]
pub struct RowParts {
    /// A hash of what belongs to no item and may not change.
    pub rest: [u8; 32],
    /// A hash of the crate's code and its sources.
    pub code: [u8; 32],
    /// The rows of each kind of [`ROW_KINDS`], in the order of their numbers.
    pub tables: [Vec<Row>; 4],
    /// Each `impl` of a trait, with the names of the crate's own types and
    /// traits that its header mentions.
    pub impls: Vec<(Row, Vec<u64>)>,
    /// The name of the crate, and then of all crates it was built with.
    pub crates: Vec<u64>,
}

/// The rows of one crate in the bytes that its artifact stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrateRows(Arc<[u8]>);

/// The two hashes and the length of each list.
const HEADER: usize = 32 + 32 + 4 * 7;

impl CrateRows {
    pub fn new(parts: &RowParts) -> Self {
        let mentions: usize = parts.impls.iter().map(|(_, mentions)| mentions.len()).sum();
        let lists = parts.tables.iter().map(Vec::len);
        let lists = lists.chain([parts.impls.len(), mentions, parts.crates.len()]);
        let mut out =
            Vec::with_capacity(HEADER + 16 * parts.tables.iter().map(Vec::len).sum::<usize>());
        out.extend_from_slice(&parts.rest);
        out.extend_from_slice(&parts.code);
        for length in lists {
            out.extend_from_slice(&(length as u32).to_le_bytes());
        }
        let mut write = |value: u64| out.extend_from_slice(&value.to_le_bytes());
        for &(name, digest) in parts.tables.iter().flatten() {
            write(name);
            write(digest);
        }
        let mut end = 0;
        for ((name, digest), mentions) in &parts.impls {
            end += mentions.len() as u64;
            [*name, *digest, end].into_iter().for_each(&mut write);
        }
        let mentions = parts.impls.iter().flat_map(|(_, mentions)| mentions);
        mentions.chain(&parts.crates).copied().for_each(write);
        Self(out.into())
    }

    /// `None` if `bytes` are not a crate's rows.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let rows = (bytes.len() >= HEADER).then(|| Self(bytes.into()))?;
        let (tables, [impls, mentions, crates]) = rows.lengths();
        let values = 2 * tables.iter().sum::<usize>() + 3 * impls + mentions + crates;
        let ordered = || {
            let mut start = 0;
            (0..impls).all(|row| {
                let end = rows.impl_row(row).2;
                let valid = start <= end && end <= mentions;
                start = end;
                valid
            })
        };
        (bytes.len() == HEADER + 8 * values && ordered()).then_some(rows)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The hash of the crate's code and its sources.
    pub fn code(&self) -> [u8; 32] {
        self.0[32..64].try_into().expect("the header has the hash")
    }

    fn rest(&self) -> &[u8] {
        &self.0[..32]
    }

    /// The lengths of the tables, and of the lists of `impl` blocks, mentions
    /// and crates.
    fn lengths(&self) -> ([usize; 4], [usize; 3]) {
        let length = |list: usize| {
            let at = 64 + 4 * list;
            u32::from_le_bytes(self.0[at..at + 4].try_into().expect("four bytes")) as usize
        };
        (
            std::array::from_fn(length),
            [length(4), length(5), length(6)],
        )
    }

    fn value(&self, at: usize) -> u64 {
        let at = HEADER + 8 * at;
        u64::from_le_bytes(self.0[at..at + 8].try_into().expect("eight bytes"))
    }

    /// The rows of one kind of [`ROW_KINDS`].
    fn table(&self, table: usize) -> impl ExactSizeIterator<Item = Row> {
        let (lengths, ..) = self.lengths();
        let first: usize = lengths[..table].iter().sum();
        (first..first + lengths[table]).map(|row| (self.value(2 * row), self.value(2 * row + 1)))
    }

    /// The names of the items of `kind`, in the order of their numbers.
    pub fn names(&self, kind: IdKind) -> impl Iterator<Item = u64> {
        let table = table_of(kind).expect("only some kinds have rows");
        self.table(table).map(|(name, _)| name)
    }

    /// The name, the hash and the end of the mentions of an `impl`.
    fn impl_row(&self, row: usize) -> (u64, u64, usize) {
        let (lengths, ..) = self.lengths();
        let at = 2 * lengths.iter().sum::<usize>() + 3 * row;
        (
            self.value(at),
            self.value(at + 1),
            self.value(at + 2) as usize,
        )
    }

    /// The names of the crate and of those it was built with.
    fn crates(&self) -> impl Iterator<Item = u64> {
        let (lengths, [impls, mentions, crates]) = self.lengths();
        let first = 2 * lengths.iter().sum::<usize>() + 3 * impls + mentions;
        (first..first + crates).map(|at| self.value(at))
    }

    fn impls(&self) -> impl Iterator<Item = (Row, impl Iterator<Item = u64>)> {
        let (lengths, [impls, ..]) = self.lengths();
        let mentions = 2 * lengths.iter().sum::<usize>() + 3 * impls;
        let mut start = 0;
        (0..impls).map(move |row| {
            let (name, digest, end) = self.impl_row(row);
            let range = std::mem::replace(&mut start, end)..end;
            (
                (name, digest),
                range.map(move |at| self.value(mentions + at)),
            )
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Change {
    /// Nothing that other code reads.
    None,
    /// An item that only its own crate can reach.
    Hidden,
    Visible,
}

impl Change {
    /// The change of an item with `digest` in some build.
    fn of(digest: u64) -> Self {
        match digest & HIDDEN {
            0 => Self::Visible,
            _ => Self::Hidden,
        }
    }
}

/// How an earlier build of a program numbered the items that this one has.
#[derive(Debug, Clone)]
pub struct Renumbering {
    /// The first number of each kind of [`ROW_KINDS`] after the built-in
    /// crates' items, which keep theirs.
    first: [u32; 4],
    /// This build's number of each item of the earlier one, or [`REMOVED`].
    numbers: [Vec<u32>; 4],
    removed: bool,
}

/// The numbers of all items of some crates.
#[derive(Debug, Clone, Default)]
pub struct CrateItems {
    ranges: [Vec<Range<u32>>; 4],
}

impl CrateItems {
    pub fn is_empty(&self) -> bool {
        self.ranges.iter().all(Vec::is_empty)
    }

    /// Whether an item of one of [`ROW_KINDS`] belongs to the crates.
    pub fn contains(&self, kind: IdKind, raw: u32) -> bool {
        let ranges = table_of(kind).map(|table| &self.ranges[table]);
        (ranges.into_iter().flatten()).any(|range| range.contains(&raw))
    }
}

/// What two builds of a program have in common.
#[derive(Debug, Clone)]
pub struct Comparison {
    /// How the earlier build numbered the items, if not as the later one.
    pub renumbering: Option<Renumbering>,
    /// The items, by their number in the later build, of the crates that an
    /// item with another hash can affect.
    pub affected: CrateItems,
}

/// Compares the crates of two builds of a program, in the same order. `first`
/// has the first number of each kind after the built-in crates' items. Returns
/// `None` if their items cannot be told apart, or if something differs that
/// belongs to no item.
///
/// Code reads an item only if its own crate can reach it, or the crate of a
/// type that it is compiled for. An item that dependents cannot reach affects
/// only code and types of its crate, and any other also those of dependents.
///
/// Code that neither build changed cannot use an item that only one of them
/// has. So such a function, type, trait or constant affects nothing. An `impl`
/// block does: it can decide whether a type is `Copy` or has a destructor.
/// But if its header names a type or a trait that only one build has, it
/// applies to nothing in the unchanged code.
pub fn compare(first: [u32; 4], old: &[CrateRows], new: &[CrateRows]) -> Option<Comparison> {
    if old.len() != new.len() {
        return None;
    }
    let mut renumbering = Renumbering {
        first,
        numbers: Default::default(),
        removed: false,
    };
    if old.iter().zip(new).all(|(old, new)| old == new) {
        return Some(Comparison {
            renumbering: None,
            affected: CrateItems::default(),
        });
    }
    let mut next = first;
    let mut changes = Vec::with_capacity(new.len());
    let mut ranges = Vec::with_capacity(new.len());
    for (old, new) in old.iter().zip(new) {
        changes.push(match old == new {
            true => Change::None,
            false => change(old, new)?,
        });
        let crate_first = next;
        for (table, numbers) in renumbering.numbers.iter_mut().enumerate() {
            let start = next[table];
            let length = new.table(table).len() as u32;
            let names = new.table(table).map(|(name, _)| name);
            if old == new || names.eq(old.table(table).map(|(name, _)| name)) {
                numbers.extend(start..start + length);
            } else {
                let names = new.table(table).map(|(name, _)| name);
                let named: FxHashMap<u64, u32> = names.zip(start..).collect();
                numbers.extend(old.table(table).map(|(name, _)| {
                    let number = named.get(&name).copied();
                    renumbering.removed |= number.is_none();
                    number.unwrap_or(REMOVED)
                }));
            }
            next[table] += length;
        }
        ranges.push(std::array::from_fn::<_, 4, _>(|table| {
            crate_first[table]..next[table]
        }));
    }
    let moved = (renumbering.numbers.iter().zip(first))
        .any(|(numbers, first)| !(numbers.iter().copied()).eq(first..first + numbers.len() as u32));
    let mut affected = CrateItems::default();
    for (index, rows) in new.iter().enumerate() {
        let visible = |other: usize| {
            let name = new[other].crates().next();
            changes[other] == Change::Visible
                && name.is_none_or(|name| rows.crates().any(|it| it == name))
        };
        if changes[index] != Change::None || (0..new.len()).any(visible) {
            for (all, range) in affected.ranges.iter_mut().zip(&ranges[index]) {
                all.push(range.clone());
            }
        }
    }
    Some(Comparison {
        renumbering: moved.then_some(renumbering),
        affected,
    })
}

/// The largest change that some item of a crate brings, or `None` if its
/// builds cannot be compared.
fn change(old: &CrateRows, new: &CrateRows) -> Option<Change> {
    if old.rest() != new.rest() {
        return None;
    }
    let mut largest = Change::None;
    // The types and traits that only one build has.
    let mut single = FxHashSet::default();
    for (table, kind) in ROW_KINDS.iter().enumerate() {
        let (only, change) = differences(old.table(table), new.table(table))?;
        largest = largest.max(change);
        if matches!(kind, IdKind::Struct | IdKind::Trait) {
            single.extend(only);
        }
    }
    let impls = |rows: &CrateRows| -> Vec<Row> { rows.impls().map(|(row, _)| row).collect() };
    let (only, change) = differences(impls(old).into_iter(), impls(new).into_iter())?;
    largest = largest.max(change);
    let only: FxHashSet<u64> = only.into_iter().collect();
    for ((name, digest), mut mentions) in old.impls().chain(new.impls()) {
        if only.contains(&name) && !mentions.any(|name| single.contains(&name)) {
            largest = largest.max(Change::of(digest));
        }
    }
    Some(largest)
}

/// The names that only one of two lists has, and the largest change of the
/// others. `None` if two items have one name.
fn differences(
    old: impl ExactSizeIterator<Item = Row>,
    new: impl ExactSizeIterator<Item = Row>,
) -> Option<(Vec<u64>, Change)> {
    let (olds, news) = (old.len(), new.len());
    let mut named: FxHashMap<u64, u64> = old.collect();
    let mut only = Vec::new();
    let mut largest = Change::None;
    let mut seen = FxHashSet::default();
    for (name, digest) in new {
        seen.insert(name);
        match named.remove(&name) {
            // An item can become hidden, or stop to be, without a change.
            Some(old) if (old ^ digest) & !HIDDEN != 0 => {
                largest = largest.max(Change::of(old)).max(Change::of(digest));
            }
            Some(_) => {}
            None => only.push(name),
        }
    }
    // Two items with one name cannot be told apart.
    if seen.len() != news || only.len() + (olds - named.len()) != news {
        return None;
    }
    only.extend(named.into_keys());
    Some((only, largest))
}

impl Renumbering {
    /// Maps the earlier build's numbers to this one's.
    pub fn ids(self) -> IdMap {
        IdMap::renumbered(self)
    }

    /// Whether some number maps to [`REMOVED`].
    pub fn removes_items(&self) -> bool {
        self.removed
    }

    pub(super) fn get(&self, kind: IdKind, raw: u32) -> Option<u32> {
        let Some(table) = table_of(kind) else {
            return Some(raw);
        };
        match raw.checked_sub(self.first[table]) {
            None => Some(raw),
            Some(row) => self.numbers[table].get(row as usize).copied(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::slice::from_ref;

    use super::*;

    fn rows(functions: &[Row], structs: &[Row], impls: &[(Row, Vec<u64>)]) -> CrateRows {
        CrateRows::new(&RowParts {
            rest: [1; 32],
            code: [functions.len() as u8; 32],
            tables: [functions.to_vec(), structs.to_vec(), vec![(7, 7)], vec![]],
            impls: impls.to_vec(),
            crates: vec![100],
        })
    }

    fn renumbered(old: &CrateRows, new: &CrateRows) -> Renumbering {
        let compared = compare([10, 20, 30, 40], from_ref(old), from_ref(new)).unwrap();
        assert!(compared.affected.is_empty());
        compared.renumbering.unwrap()
    }

    #[test]
    fn rows_read_back_from_their_bytes() {
        let rows = rows(&[(1, 2), (3, 4)], &[(5, 6)], &[((8, 9), vec![5, 7])]);
        let read = CrateRows::from_bytes(rows.as_bytes()).unwrap();
        assert_eq!(read, rows);
        assert_eq!(read.names(IdKind::Function).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(read.code(), [2; 32]);
        let (row, mentions) = read.impls().next().unwrap();
        assert_eq!((row, mentions.collect::<Vec<_>>()), ((8, 9), vec![5, 7]));
        assert_eq!(read.crates().collect::<Vec<_>>(), [100]);
        let bytes = rows.as_bytes();
        assert!(CrateRows::from_bytes(&bytes[..bytes.len() - 8]).is_none());
        assert!(CrateRows::from_bytes(&bytes[..20]).is_none());
    }

    #[test]
    fn items_that_one_build_has_move_the_numbers_of_the_others() {
        let old = rows(&[(1, 2), (3, 4)], &[(5, 6)], &[]);
        let new = rows(&[(1, 2), (9, 9), (3, 4)], &[(5, 6)], &[]);
        let added = renumbered(&old, &new);
        assert!(!added.removes_items());
        let ids = added.ids();
        let get = |raw| ids.get(IdKind::Function, raw).unwrap();
        assert_eq!([get(9), get(10), get(11)], [9, 10, 12]);
        assert_eq!(ids.get(IdKind::Struct, 20), Ok(20));
        let removed = renumbered(&new, &old);
        assert!(removed.removes_items());
        let ids = removed.ids();
        let get = |raw| ids.get(IdKind::Function, raw).unwrap();
        assert_eq!([get(10), get(11), get(12)], [10, REMOVED, 11]);
        // The number of every common item is the same behind the last one.
        let last = rows(&[(1, 2), (3, 4), (9, 9)], &[(5, 6)], &[]);
        let same = compare([0; 4], &[old], &[last]).unwrap();
        assert!(same.renumbering.is_none() && same.affected.is_empty());
    }

    #[test]
    fn changed_items_and_blocks_for_old_types_affect_their_crate() {
        let old = rows(&[(1, 2)], &[(5, 6)], &[((8, 8), vec![5])]);
        let affects = |new: &CrateRows| {
            let [forth, back] = [(&old, new), (new, &old)].map(|(old, new)| {
                let compared = compare([0; 4], from_ref(old), from_ref(new)).unwrap();
                !compared.affected.is_empty()
            });
            assert_eq!(forth, back);
            forth
        };
        assert!(affects(&rows(&[(1, 4)], &[(5, 6)], &[((8, 8), vec![5])])));
        assert!(affects(&rows(&[(1, 2)], &[(5, 6)], &[((8, 2), vec![5])])));
        let blocks = [((8, 8), vec![5]), ((4, 4), vec![5])];
        assert!(affects(&rows(&[(1, 2)], &[(5, 6)], &blocks)));
        // The same block for a type that only one build has.
        let blocks = [((8, 8), vec![5]), ((4, 4), vec![5, 6])];
        assert!(!affects(&rows(&[(1, 2)], &[(5, 6), (6, 6)], &blocks)));
        // A function that dependents no longer reach.
        assert!(!affects(&rows(
            &[(1, 2 | HIDDEN)],
            &[(5, 6)],
            &[((8, 8), vec![5])]
        )));
        // Two functions with one name.
        let twice = rows(&[(1, 2), (1, 2)], &[(5, 6)], &[((8, 8), vec![5])]);
        assert!(compare([0; 4], &[old], &[twice]).is_none());
    }

    #[test]
    fn only_a_visible_change_affects_dependents() {
        let program = |digest: u64| {
            [(1, vec![1]), (2, vec![2]), (3, vec![3, 1])].map(|(name, crates)| {
                CrateRows::new(&RowParts {
                    tables: [
                        vec![(1, if name == 1 { digest } else { 2 })],
                        vec![(5, 6)],
                        vec![],
                        vec![],
                    ],
                    crates,
                    ..RowParts::default()
                })
            })
        };
        let affected = |old: u64, new: u64| {
            let compared = compare([10, 20, 0, 0], &program(old), &program(new)).unwrap();
            let functions =
                [10, 11, 12].map(|raw| compared.affected.contains(IdKind::Function, raw));
            let structs = [20, 21, 22].map(|raw| compared.affected.contains(IdKind::Struct, raw));
            assert_eq!(functions, structs);
            assert!(!compared.affected.contains(IdKind::Function, 9));
            functions
        };
        assert_eq!(affected(2, 4), [true, false, true]);
        assert_eq!(affected(2 | HIDDEN, 4 | HIDDEN), [true, false, false]);
        assert_eq!(affected(2 | HIDDEN, 4), [true, false, true]);
        assert_eq!(affected(2, 4 | HIDDEN), [true, false, true]);
        assert_eq!(affected(2, 2 | HIDDEN), [false; 3]);
    }
}
