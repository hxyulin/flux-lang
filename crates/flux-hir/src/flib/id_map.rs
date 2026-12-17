//! Reference mappings between metadata and process arenas.

use std::sync::{Arc, Mutex};

use rustc_hash::{FxHashMap, FxHashSet};

use super::identity::ITEM_KINDS;
use super::{Error, IdKind, ItemNames, Renumbering};

const DEFAULT_SLOT_SHIFT: u32 = 24;

#[derive(Debug, Clone)]
enum DecodeRow {
    Span { first: u32, len: u32 },
    Sparse(Box<[u32]>),
}

#[test]
fn builtin_identity_preserves_the_unowned_file_sentinel() {
    let identity = IdMap::builtin_identity(&[2; 11]);
    assert_eq!(identity.get(IdKind::Function, 1), Ok(1));
    assert!(identity.get(IdKind::Function, 2).is_err());
    assert!(identity.contains_owned(IdKind::Function, 1));
    assert_eq!(identity.get(IdKind::File, u32::MAX), Ok(u32::MAX));
    assert!(!identity.contains_owned(IdKind::File, u32::MAX));

    let mut expanded = identity.inverse().unwrap();
    expanded.insert(IdKind::Function, 1, 3);
    assert_eq!(expanded.get(IdKind::Function, 1), Ok(3));
    expanded.extend(&identity);
    assert_eq!(expanded.get(IdKind::Function, 1), Ok(1));
    assert!(!expanded.contains_owned(IdKind::File, u32::MAX));
}

impl DecodeRow {
    fn new(indices: std::borrow::Cow<'_, [u32]>) -> Self {
        let first = indices.first().copied().unwrap_or(0);
        let len = indices.len() as u32;
        if (indices.windows(2)).all(|pair| pair[1] == pair[0] + 1) {
            Self::Span { first, len }
        } else {
            Self::Sparse(indices.into())
        }
    }

    fn get(&self, local: u32) -> Option<u32> {
        match self {
            Self::Span { first, len } => (local < *len).then(|| first + local),
            Self::Sparse(indices) => indices.get(local as usize).copied(),
        }
    }

    /// Whether a row of the artifact's own crate, which are in order, has it.
    fn contains(&self, index: u32) -> bool {
        match self {
            Self::Span { first, len } => index.wrapping_sub(*first) < *len,
            Self::Sparse(indices) => indices.binary_search(&index).is_ok(),
        }
    }
}

#[derive(Debug, Clone)]
struct DecodeSlot {
    krate: u32,
    rows: [DecodeRow; 10],
}

impl DecodeSlot {
    fn items(&self) -> impl Iterator<Item = (IdKind, u32, u32)> + '_ {
        ITEM_KINDS
            .into_iter()
            .zip(&self.rows)
            .flat_map(|(kind, row)| {
                (0..).map_while(move |local| Some((kind, local, row.get(local)?)))
            })
    }
}

#[derive(Debug, Clone)]
enum CompactMappings {
    Slots(Vec<Option<DecodeSlot>>),
    BuiltinIdentity([u32; 11]),
    Renumbered(Renumbering),
}

/// By table, the positions of the hidden rows and the number of the others.
type HiddenRows = [(Vec<u32>, u32); 10];

/// Explicit mappings between process and artifact-local indices.
#[derive(Debug, Clone, Default)]
pub struct IdMap {
    // Encoders on several threads share one crate's mappings.
    entries: Arc<FxHashMap<(IdKind, u32), u32>>,
    // Independent section and MIR chunk readers share these immutable rows.
    compact: Option<Arc<CompactMappings>>,
    extra_slot_bits: u32,
    strict: bool,
    owned: Arc<FxHashSet<(IdKind, u32)>>,
    source_ranges: Vec<(u32, u32, u32)>,
    /// The artifact's own rows that a hash leaves out, if it is one of what
    /// dependents read.
    hidden: Option<Arc<HiddenRows>>,
    /// By dependency, the number of rows in each table that are not hidden,
    /// if it is an error to refer to the others.
    reachable: Option<Arc<[[u32; 10]]>>,
    /// What an encoder writes for an item instead of its mapping.
    names: Option<Arc<ItemNames>>,
    references: Option<References>,
}

/// The items that encoders with one map referred to. Large records have an
/// encoder of their own, with a copy of the map.
pub(super) type References = Arc<Mutex<Vec<(IdKind, u32)>>>;

impl IdMap {
    /// Creates a map that rejects references without an explicit mapping.
    pub fn strict() -> Self {
        Self {
            strict: true,
            ..Self::default()
        }
    }

    /// Creates a strict map for an artifact's ordered dependency list.
    ///
    /// Slot zero belongs to the artifact. The first eight slot bits preserve the encoding
    /// of smaller artifacts. Larger lists use the additional bits they need.
    pub fn for_dependencies(dependencies: usize) -> Result<Self, Error> {
        let last =
            u32::try_from(dependencies).map_err(|_| Error("too many artifact dependencies"))?;
        let bits = u32::BITS - last.leading_zeros();
        Ok(Self {
            extra_slot_bits: bits.saturating_sub(u32::BITS - DEFAULT_SLOT_SHIFT),
            ..Self::strict()
        })
    }

    pub(super) fn slot_shift(&self) -> u32 {
        DEFAULT_SLOT_SHIFT - self.extra_slot_bits
    }

    pub(super) fn empty_strict(&self) -> Self {
        Self {
            extra_slot_bits: self.extra_slot_bits,
            ..Self::strict()
        }
    }

    pub(super) fn builtin_identity(counts: &[usize; 11]) -> Self {
        Self {
            compact: Some(Arc::new(CompactMappings::BuiltinIdentity(
                counts.map(|count| count as u32),
            ))),
            ..Self::strict()
        }
    }

    pub(super) fn renumbered(renumbering: Renumbering) -> Self {
        Self {
            compact: Some(Arc::new(CompactMappings::Renumbered(renumbering))),
            ..Self::strict()
        }
    }

    /// Makes an encoder write these names for items. Only for hashing.
    pub fn use_names(&mut self, names: Arc<ItemNames>) {
        self.names = Some(names);
    }

    /// Makes encoders with this map list what they refer to.
    pub(super) fn record(&mut self) -> References {
        self.references.insert(References::default()).clone()
    }

    pub(super) fn refer(&self, kind: IdKind, raw: u32) {
        if let Some(references) = &self.references {
            let mut references = references.lock().unwrap_or_else(|e| e.into_inner());
            references.push((kind, raw));
        }
    }

    /// The name to write for an item, if items go by names.
    pub(super) fn name(&self, kind: IdKind, raw: u32) -> Result<Option<u64>, Error> {
        let Some(names) = &self.names else {
            return Ok(None);
        };
        (names.get(kind, raw).map(Some)).ok_or(Error("item without a name"))
    }

    /// The name that [`IdMap::use_names`] gave an item.
    pub fn item_name(&self, kind: IdKind, raw: u32) -> Result<u64, Error> {
        (self.name(kind, raw)?).ok_or(Error("items go by number"))
    }

    /// Leaves out the artifact's own rows of `kinds` that
    /// [`CrateIndices::hidden`](super::CrateIndices::hidden) lists, and
    /// numbers the others as dependents do. Hidden modules and files count as
    /// one unowned row behind the others. A reference to any other hidden row
    /// is an error. Only for hashing.
    pub fn hide(&mut self, indices: &super::CrateIndices, kinds: &[IdKind]) {
        let tables = indices.tables();
        self.hidden = Some(Arc::new(std::array::from_fn(|table| {
            let (kind, rows) = tables[table];
            let hidden = match kinds.contains(&kind) {
                true => indices.hidden[table].clone(),
                false => Vec::new(),
            };
            let others = (rows.len() - hidden.len()) as u32;
            (hidden, others)
        })));
    }

    /// Makes a reference to a hidden row of a dependency an error. `indices`
    /// are those of all dependencies, in the order of their slots.
    pub fn refuse_hidden<'a>(&mut self, indices: impl Iterator<Item = &'a super::CrateIndices>) {
        let reachable = indices.map(|indices| {
            let tables = indices.tables();
            std::array::from_fn(|table| {
                (tables[table].1.len() - indices.hidden[table].len()) as u32
            })
        });
        self.reachable = Some(reachable.collect());
    }

    /// Whether [`IdMap::hide`] applies: the bytes stand for what dependents
    /// read.
    pub(crate) fn hides_private(&self) -> bool {
        self.hidden.is_some()
    }

    /// How dependents number the artifact's own row at `position`, or the
    /// number of rows they do if it is hidden.
    fn place(hidden: &HiddenRows, kind: IdKind, position: u32) -> Result<u32, u32> {
        let (hidden, others) = &hidden[kind as usize - 1];
        match hidden.binary_search(&position) {
            Ok(_) => Err(*others),
            Err(before) => Ok(position - before as u32),
        }
    }

    /// Records one reference mapping.
    pub fn insert(&mut self, kind: IdKind, from: u32, to: u32) {
        self.expand_compact();
        Arc::make_mut(&mut self.entries).insert((kind, from), to);
    }

    /// Maps each of `sources` to its position counted from `first`, and marks
    /// it as this artifact's own item if `owned`.
    pub(super) fn insert_rows(&mut self, kind: IdKind, sources: &[u32], first: u32, owned: bool) {
        self.expand_compact();
        Arc::make_mut(&mut self.entries).extend(
            (sources.iter().enumerate()).map(|(local, &from)| ((kind, from), first | local as u32)),
        );
        if owned {
            Arc::make_mut(&mut self.owned).extend(sources.iter().map(|&from| (kind, from)));
        }
    }

    /// Installs a vacant wire slot. The rows of slot zero are in order.
    pub(super) fn add_decode_slot<'a>(
        &mut self,
        slot: u32,
        krate: u32,
        rows: impl Fn(usize) -> std::borrow::Cow<'a, [u32]>,
    ) -> bool {
        let slot = slot as usize;
        if !self.entries.is_empty()
            || self.identity_limits().is_some()
            || self.decode_slot(slot).is_some()
        {
            return false;
        }
        let compact = self
            .compact
            .get_or_insert_with(|| Arc::new(CompactMappings::Slots(Vec::new())));
        let CompactMappings::Slots(slots) = Arc::make_mut(compact) else {
            unreachable!("vacant artifact slot requires an artifact map");
        };
        if slots.len() <= slot {
            slots.resize_with(slot + 1, || None);
        }
        slots[slot] = Some(DecodeSlot {
            krate,
            rows: std::array::from_fn(|table| DecodeRow::new(rows(table))),
        });
        true
    }

    fn decode_slot(&self, slot: usize) -> Option<&DecodeSlot> {
        self.slots().get(slot)?.as_ref()
    }

    fn slots(&self) -> &[Option<DecodeSlot>] {
        match self.compact.as_deref() {
            Some(CompactMappings::Slots(slots)) => slots,
            _ => &[],
        }
    }

    fn identity_limits(&self) -> Option<&[u32; 11]> {
        match self.compact.as_deref() {
            Some(CompactMappings::BuiltinIdentity(limits)) => Some(limits),
            _ => None,
        }
    }

    fn decode_get(&self, kind: IdKind, wire: u32) -> Option<u32> {
        if kind == IdKind::Crate {
            return Some(self.decode_slot(wire as usize)?.krate);
        }
        let shift = self.slot_shift();
        let slot = self.decode_slot((wire >> shift) as usize)?;
        slot.rows[kind as usize - 1].get(wire & ((1 << shift) - 1))
    }

    fn decode_entries(
        slots: &[Option<DecodeSlot>],
        shift: u32,
    ) -> impl Iterator<Item = ((IdKind, u32), u32)> + '_ {
        slots.iter().enumerate().flat_map(move |(index, slot)| {
            let index = index as u32;
            slot.iter().flat_map(move |slot| {
                std::iter::once(((IdKind::Crate, index), slot.krate)).chain(
                    slot.items()
                        .map(move |(kind, local, value)| ((kind, (index << shift) | local), value)),
                )
            })
        })
    }

    fn decode_owned(slots: &[Option<DecodeSlot>]) -> impl Iterator<Item = (IdKind, u32)> + '_ {
        slots
            .first()
            .and_then(Option::as_ref)
            .into_iter()
            .flat_map(|slot| slot.items().map(|(kind, _, value)| (kind, value)))
    }

    fn identity_owned(&self) -> impl Iterator<Item = (IdKind, u32)> + '_ {
        self.identity_limits().into_iter().flat_map(|limits| {
            std::iter::once(IdKind::Crate)
                .chain(ITEM_KINDS)
                .zip(limits)
                .flat_map(|(kind, &limit)| (0..limit).map(move |raw| (kind, raw)))
        })
    }

    fn owned_entries(&self) -> impl Iterator<Item = (IdKind, u32)> + '_ {
        self.owned
            .iter()
            .copied()
            .chain(Self::decode_owned(self.slots()))
            .chain(self.identity_owned())
    }

    // Explicit insertion can overwrite a packed mapping. Keep the same merge
    // and inversion semantics for callers that use the general-purpose API.
    fn expand_compact(&mut self) {
        if let Some(compact) = self.compact.take() {
            let old = Self {
                compact: Some(compact),
                extra_slot_bits: self.extra_slot_bits,
                ..Self::default()
            };
            Arc::make_mut(&mut self.entries).extend(old.mappings());
            Arc::make_mut(&mut self.owned).extend(old.owned_entries());
        }
    }
    /// Registers the process coordinates of an included diagnostic source.
    pub fn add_source_range(&mut self, file: u32, start: u32, end: u32) {
        self.source_ranges.push((file, start, end));
    }
    pub(super) fn source_range(&self, range: flux_syntax::TextRange) -> Option<(u32, u32)> {
        self.source_ranges.iter().find_map(|&(file, start, end)| {
            (range.start() >= start && range.end() <= end).then_some((file, start))
        })
    }
    pub(super) fn source_bounds(&self, file: u32) -> Option<(u32, u32)> {
        self.source_ranges
            .iter()
            .find_map(|&(found, start, end)| (found == file).then_some((start, end)))
    }
    pub fn is_strict(&self) -> bool {
        self.strict
    }
    pub fn mark_owned(&mut self, kind: IdKind, index: u32) {
        Arc::make_mut(&mut self.owned).insert((kind, index));
    }
    /// Whether [`IdMap::hide`] leaves out this row.
    pub fn is_hidden(&self, kind: IdKind, index: u32) -> bool {
        let Some(hidden) = self.hidden.as_ref().filter(|_| kind != IdKind::Crate) else {
            return false;
        };
        (self.find(kind, index)).is_some_and(|wire| {
            wire >> self.slot_shift() == 0 && Self::place(hidden, kind, wire).is_err()
        })
    }
    pub fn contains_owned(&self, kind: IdKind, index: u32) -> bool {
        if self.is_hidden(kind, index) {
            return false;
        }
        self.owned.contains(&(kind, index))
            || self
                .identity_limits()
                .is_some_and(|limits| index < limits[kind as usize])
            || kind != IdKind::Crate
                && self
                    .decode_slot(0)
                    .is_some_and(|slot| slot.rows[kind as usize - 1].contains(index))
    }
    pub fn extend(&mut self, other: &Self) {
        self.expand_compact();
        Arc::make_mut(&mut self.entries).extend(other.mappings());
        Arc::make_mut(&mut self.owned).extend(other.owned_entries());
        self.source_ranges
            .extend(other.source_ranges.iter().copied());
    }
    fn find(&self, kind: IdKind, from: u32) -> Option<u32> {
        match self.compact.as_deref() {
            Some(CompactMappings::Slots(_)) => self.decode_get(kind, from),
            Some(CompactMappings::BuiltinIdentity(limits)) => (from < limits[kind as usize]
                || (kind == IdKind::File && from == u32::MAX))
                .then_some(from),
            Some(CompactMappings::Renumbered(renumbering)) => renumbering.get(kind, from),
            None => self.entries.get(&(kind, from)).copied(),
        }
    }
    /// Resolves a reference, rejecting missing mappings in a strict map.
    pub fn get(&self, kind: IdKind, from: u32) -> Result<u32, Error> {
        let Some(to) = self.find(kind, from) else {
            return match self.strict {
                true => Err(Error("unmapped item reference")),
                false => Ok(from),
            };
        };
        if kind == IdKind::Crate {
            return Ok(to);
        }
        let slot = to >> self.slot_shift();
        if slot == 0 {
            let place = (self.hidden.as_ref()).map(|hidden| Self::place(hidden, kind, to));
            return match place {
                Some(Err(_)) if !matches!(kind, IdKind::Module | IdKind::File) => {
                    Err(Error("reference to a hidden item"))
                }
                Some(Ok(place) | Err(place)) => Ok(place),
                None => Ok(to),
            };
        }
        let reachable = (self.reachable.as_ref()).and_then(|slots| slots.get(slot as usize - 1));
        if reachable.is_some_and(|rows| to - (slot << self.slot_shift()) >= rows[kind as usize - 1])
        {
            return Err(Error("reference to a hidden item of a dependency"));
        }
        Ok(to)
    }
    /// Returns the inverse mapping, rejecting ambiguous destination indices.
    pub fn inverse(&self) -> Result<Self, Error> {
        let mut result = self.empty_strict();
        let entries = Arc::make_mut(&mut result.entries);
        for ((kind, from), to) in self.mappings() {
            if entries.insert((kind, to), from).is_some() {
                return Err(Error("duplicate item reference"));
            }
        }
        Arc::make_mut(&mut result.owned).extend(self.owned_entries());
        result.source_ranges = self.source_ranges.clone();
        Ok(result)
    }

    fn mappings(&self) -> impl Iterator<Item = ((IdKind, u32), u32)> + '_ {
        self.entries
            .iter()
            .map(|(&key, &value)| (key, value))
            .chain(Self::decode_entries(self.slots(), self.slot_shift()))
            .chain(self.identity_owned().map(|(kind, raw)| ((kind, raw), raw)))
            .chain(
                self.identity_limits()
                    .map(|_| ((IdKind::File, u32::MAX), u32::MAX)),
            )
    }
}
