//! Binary metadata primitives and crate-local identity maps for Fluxlib.

mod allocations;
mod archive;
mod builtin_suite;
pub use builtin_suite::{
    BUILTIN_CRATE_NAMES, BuiltinRows, BuiltinSources, read_builtin_sources, read_builtin_suite,
    write_builtin_suite,
};
mod digest;
mod id_map;
mod identity;
mod items;
mod macros;
mod rows;
pub use archive::{
    DecodedItems, ItemArchiveLayout, PreparedItems, archived_source, hidden_rows, read_items,
    write_items, write_items_with_indices, write_items_with_omitted_ranges,
};
pub use digest::digest;
pub use id_map::IdMap;
pub use identity::CrateIndices;
pub use rows::{
    Comparison, CrateItems, CrateRows, HIDDEN, ItemNames, REMOVED, ROW_KINDS, Renumbering, Row,
    RowParts, compare,
};

use std::collections::BTreeMap;
use std::fmt;

use flux_arena::Idx;
use flux_intern::Symbol;

/// Maximum element count of one metadata collection.
pub const MAX_RECORD_LENGTH: usize = 1_000_000;

/// Maximum byte length of a string or an already encoded metadata stream.
pub const MAX_BYTE_LENGTH: usize = 64 * 1024 * 1024;

/// Maximum number of simultaneously nested metadata records.
// A single type argument adds several structural records. This accommodates
// 64-bit typenum aliases while retaining a bound on recursive decoding.
pub const MAX_NESTING_DEPTH: u32 = 512;

/// A malformed or unsupported Fluxlib metadata record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl Error {
    pub const fn new(message: &'static str) -> Self {
        Self(message)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Error {}

/// An independently indexed semantic arena.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IdKind {
    Crate,
    Module,
    Function,
    Struct,
    Trait,
    Impl,
    Const,
    TypeAlias,
    Macro,
    MacroScope,
    File,
}

/// How an [`Encoder`] writes source positions.
#[derive(Clone, Default)]
pub enum Positions {
    /// Byte ranges, which a decoder restores.
    #[default]
    Exact,
    /// Byte ranges without source text or syntax indices, for hashing declarations.
    Ranges,
    /// Nothing, for a hash that must not change when an edit moves code.
    Omitted,
    /// The file, line and column of each offset in the given file: what a
    /// panic location shows, without the offset that an edit above moves.
    Lines(std::sync::Arc<SourceLines>, crate::FileId),
}

/// A crate's files, for [`Positions::Lines`].
#[derive(Debug)]
pub struct SourceLines {
    files: rustc_hash::FxHashMap<crate::FileId, FileLines>,
    included: Vec<crate::FileId>,
    track_offsets: bool,
    missing_file: std::sync::atomic::AtomicBool,
}

#[derive(Debug)]
struct FileLines {
    /// The first half of a hash of its path. Edits to bodies change how many
    /// files the crate has, as macro expansions have their own.
    path: [u32; 4],
    source: std::sync::Arc<crate::SourceFile>,
    last_offset: std::sync::atomic::AtomicU32,
}

impl SourceLines {
    pub fn new(items: &crate::ItemTree, files: &[u32]) -> Self {
        let mut included = Vec::new();
        let files = files
            .iter()
            .filter_map(|&file| {
                let file = crate::FileId(file);
                let source = items.files.get(&file)?;
                if source.range_base != 0 {
                    included.push(file);
                }
                let path = digest::digest(source.path.as_os_str().as_encoded_bytes());
                let lines = FileLines {
                    path: std::array::from_fn(|word| {
                        u32::from_le_bytes(std::array::from_fn(|byte| path[4 * word + byte]))
                    }),
                    source: source.clone(),
                    last_offset: 0.into(),
                };
                Some((file, lines))
            })
            .collect();
        Self {
            files,
            included,
            track_offsets: false,
            missing_file: false.into(),
        }
    }

    /// Records the greatest offset encoded in each source file.
    pub fn track_offsets(&mut self) {
        self.track_offsets = self.included.is_empty();
    }

    /// Returns the bounds if every encoded offset belonged to a known file.
    pub fn encoded_offsets(&self) -> Option<Vec<(crate::FileId, u32)>> {
        use std::sync::atomic::Ordering::Relaxed;

        (self.track_offsets && !self.missing_file.load(Relaxed)).then(|| {
            self.files
                .iter()
                .map(|(&file, lines)| (file, lines.last_offset.load(Relaxed)))
                .collect()
        })
    }

    /// The file's path, one-based line and one-based column in characters of
    /// `offset` in `file`, as code generation computes a panic location.
    fn locate(&self, file: crate::FileId, offset: u32) -> ([u32; 4], [u32; 2]) {
        use std::sync::atomic::Ordering::Relaxed;

        // An included fragment has coordinates of its own above every file's.
        let included = self
            .included
            .iter()
            .map(|file| &self.files[file])
            .find(|lines| {
                let base = lines.source.range_base;
                (base..=base + lines.source.text().len() as u32).contains(&offset)
            });
        let (lines, offset) = match included {
            Some(lines) => (lines, offset - lines.source.range_base),
            None => match self.files.get(&file) {
                Some(lines) => {
                    if self.track_offsets {
                        lines.last_offset.fetch_max(offset, Relaxed);
                    }
                    (lines, offset)
                }
                None => {
                    if self.track_offsets {
                        self.missing_file.store(true, Relaxed);
                    }
                    return ([0; 4], [0, offset]);
                }
            },
        };
        let (line, column) = lines.source.text_position(offset);
        (lines.path, [line, column])
    }
}

impl std::fmt::Debug for Positions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Exact => "Exact",
            Self::Ranges => "Ranges",
            Self::Omitted => "Omitted",
            Self::Lines(..) => "Lines",
        })
    }
}

/// A binary metadata writer with explicit item identity mappings.
#[derive(Debug, Default)]
pub struct Encoder {
    pub(crate) trusted_builtin_suite: bool,
    /// Anything other than [`Positions::Exact`] writes bytes for hashing
    /// only, which no decoder reads.
    pub positions: Positions,
    bytes: Vec<u8>,
    omitted_ranges: Option<Vec<u8>>,
    depth: u32,
    pub ids: IdMap,
    symbols: Option<rustc_hash::FxHashMap<Symbol, u32>>,
    contexts: BTreeMap<u32, u32>,
    groups: BTreeMap<u32, u32>,
    types: BTreeMap<u32, (u32, Option<u32>)>,
    type_depths: BTreeMap<u32, u32>,
    allocations: BTreeMap<allocations::AllocationKey, allocations::AllocationMemo>,
    next_allocation: u32,
    expanded_allocation_bytes: [usize; 2],
    failed_item: Option<(IdKind, u32)>,
    references: Option<Vec<(IdKind, u32)>>,
}

/// Location and allocation charge of an independently encoded record group.
pub struct EncodedRecordGroup {
    bytes: std::ops::Range<usize>,
    expansion: [usize; 2],
}

impl Encoder {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_ids(ids: IdMap) -> Self {
        Self {
            trusted_builtin_suite: false,
            positions: Positions::Exact,
            bytes: Vec::new(),
            omitted_ranges: None,
            depth: 0,
            ids,
            symbols: None,
            contexts: BTreeMap::new(),
            groups: BTreeMap::new(),
            types: BTreeMap::new(),
            type_depths: BTreeMap::new(),
            allocations: BTreeMap::new(),
            next_allocation: 0,
            expanded_allocation_bytes: [0; 2],
            failed_item: None,
            references: None,
        }
    }

    /// The items that `encode` writes references to.
    pub fn references(
        ids: IdMap,
        encode: impl FnOnce(&mut Encoder) -> Result<(), Error>,
    ) -> Result<Vec<(IdKind, u32)>, Error> {
        let mut e = Self::with_ids(ids);
        e.positions = Positions::Omitted;
        e.references = Some(Vec::new());
        encode(&mut e)?;
        Ok(e.references.unwrap_or_default())
    }

    /// Writes a reference to an item.
    fn id(&mut self, kind: IdKind, raw: u32) -> Result<(), Error> {
        if let Some(references) = &mut self.references {
            references.push((kind, raw));
        }
        match self.ids.name(kind, raw)? {
            Some(name) => name.encode(self),
            None => self.ids.get(kind, raw)?.encode(self),
        }
    }

    /// Writes a length-prefixed group with fresh reference tables and the
    /// parent's cumulative allocation limit.
    pub fn independent_records(
        &mut self,
        encode: impl FnOnce(&mut Encoder) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.record_group(encode).map(drop)
    }

    /// Writes `count` groups with fresh reference tables, as
    /// [`Encoder::independent_records`] does for each, on up to `workers`
    /// threads and idle slots. `before` writes to this stream what precedes a
    /// group.
    pub fn independent_groups(
        &mut self,
        count: usize,
        workers: usize,
        mut before: impl FnMut(usize, &mut Encoder) -> Result<(), Error>,
        encode: impl Fn(usize, &mut Encoder) -> Result<(), Error> + Sync,
    ) -> Result<(), Error> {
        /// A thread starts in less time than a group of 32 bodies takes.
        const MIN_GROUPS_PER_WORKER: usize = 2;
        if count < 2 * MIN_GROUPS_PER_WORKER
            || self.omitted_ranges.is_some()
            || !crate::workers::can_share(workers)
        {
            for index in 0..count {
                before(index, self)?;
                self.independent_records(|record| encode(index, record))?;
            }
            return Ok(());
        }
        let (ids, positions) = (&self.ids, &self.positions);
        let trusted_builtin_suite = self.trusted_builtin_suite;
        let (own, helpers) =
            crate::workers::share(count, workers, MIN_GROUPS_PER_WORKER, |next, _| {
                let mut groups = Vec::new();
                while let Some(index) = next() {
                    let mut record = Self::with_ids(ids.clone());
                    record.trusted_builtin_suite = trusted_builtin_suite;
                    record.positions = positions.clone();
                    let result = encode(index, &mut record)
                        .map(|()| (record.bytes, record.expanded_allocation_bytes));
                    groups.push((index, result));
                }
                groups
            });
        let mut groups: Vec<_> = (0..count).map(|_| None).collect();
        let helpers = helpers
            .into_iter()
            .flat_map(|groups| groups.unwrap_or_else(|panic| std::panic::resume_unwind(panic)));
        for (index, group) in own.into_iter().chain(helpers) {
            groups[index] = Some(group);
        }
        for (index, group) in groups.into_iter().enumerate() {
            let (bytes, expansion) = group.expect("each group is encoded once")?;
            before(index, self)?;
            self.charge_allocation_expansion(expansion[0], 1)?;
            self.charge_integer_table_expansion(expansion[1], 1)?;
            let size = u32::try_from(bytes.len())
                .map_err(|_| Error("metadata record group is too large"))?;
            self.write(&size.to_le_bytes());
            self.write(&bytes);
        }
        Ok(())
    }

    /// Writes a fresh group and records the information needed to copy it.
    pub fn record_group(
        &mut self,
        encode: impl FnOnce(&mut Encoder) -> Result<(), Error>,
    ) -> Result<EncodedRecordGroup, Error> {
        let mut child = Self::with_ids(std::mem::take(&mut self.ids));
        child.trusted_builtin_suite = self.trusted_builtin_suite;
        child.positions = self.positions.clone();
        let before = self.expanded_allocation_bytes;
        child.expanded_allocation_bytes = before;
        child.bytes = std::mem::take(&mut self.bytes);
        child.omitted_ranges = self.omitted_ranges.take();
        let offset = child.bytes.len();
        child.write(&[0; 4]);
        let result = encode(&mut child);
        self.ids = std::mem::take(&mut child.ids);
        self.expanded_allocation_bytes = child.expanded_allocation_bytes;
        self.omitted_ranges = child.omitted_ranges.take();
        self.bytes = child.into_bytes();
        result?;
        let size = u32::try_from(self.bytes.len() - offset - 4)
            .map_err(|_| Error("metadata record group is too large"))?;
        self.bytes[offset..offset + 4].copy_from_slice(&size.to_le_bytes());
        Ok(EncodedRecordGroup {
            bytes: offset..self.bytes.len(),
            expansion: std::array::from_fn(|i| self.expanded_allocation_bytes[i] - before[i]),
        })
    }

    /// Records the final bytes and their allocation charge for a later encoding.
    pub fn record_tail(
        &mut self,
        encode: impl FnOnce(&mut Encoder) -> Result<(), Error>,
    ) -> Result<EncodedRecordGroup, Error> {
        let offset = self.bytes.len();
        let before = self.expanded_allocation_bytes;
        encode(self)?;
        Ok(EncodedRecordGroup {
            bytes: offset..self.bytes.len(),
            expansion: std::array::from_fn(|i| self.expanded_allocation_bytes[i] - before[i]),
        })
    }

    /// Copies retained bytes with the same item mappings and settings.
    /// Their expansion still counts towards this artifact's limit.
    pub fn copy_record_group(
        &mut self,
        source: &[u8],
        record: &EncodedRecordGroup,
    ) -> Result<EncodedRecordGroup, Error> {
        let bytes = source
            .get(record.bytes.clone())
            .ok_or(Error("invalid metadata record group bounds"))?;
        self.charge_allocation_expansion(record.expansion[0], 1)?;
        self.charge_integer_table_expansion(record.expansion[1], 1)?;
        let start = self.bytes.len();
        self.write(bytes);
        Ok(EncodedRecordGroup {
            bytes: start..self.bytes.len(),
            expansion: record.expansion,
        })
    }
    /// Returns a memoized semantic depth without requiring a wire definition.
    pub fn type_depth(&self, raw: u32) -> Option<u32> {
        self.type_depths.get(&raw).copied()
    }
    /// Memoizes type-DAG depth independently of preorder wire-slot reservation.
    pub fn set_type_depth(&mut self, raw: u32, depth: u32) -> Result<(), Error> {
        if depth == 0 || depth > MAX_NESTING_DEPTH {
            return Err(Error("type semantic nesting limit exceeded"));
        }
        if let Some(&old) = self.type_depths.get(&raw) {
            if old != depth {
                return Err(Error("inconsistent type semantic depth"));
            }
            return Ok(());
        }
        if self.type_depths.len() >= MAX_RECORD_LENGTH {
            return Err(Error("type table limit exceeded"));
        }
        self.type_depths.insert(raw, depth);
        Ok(())
    }
    /// Finds a completed artifact slot for one opaque process-local type key.
    pub fn type_reference(&self, raw: u32) -> Result<Option<(u32, u32)>, Error> {
        match self.types.get(&raw) {
            Some(&(wire, Some(depth))) => Ok(Some((wire, depth))),
            Some(_) => Err(Error("recursive type metadata")),
            None => Ok(None),
        }
    }
    /// Reserves a new preorder type-table slot before encoding its children.
    pub fn reserve_type(&mut self, raw: u32) -> Result<u32, Error> {
        if self.types.contains_key(&raw) {
            return Err(Error("duplicate type definition"));
        }
        if self.types.len() >= MAX_RECORD_LENGTH {
            return Err(Error("type table limit exceeded"));
        }
        let wire = self.types.len() as u32;
        self.types.insert(raw, (wire, None));
        Ok(wire)
    }
    /// Completes a type definition with its validated semantic graph depth.
    pub fn complete_type(&mut self, raw: u32, semantic_depth: u32) -> Result<(), Error> {
        self.set_type_depth(raw, semantic_depth)?;
        let entry = self
            .types
            .get_mut(&raw)
            .ok_or(Error("unreserved type definition"))?;
        if entry.1.is_some() {
            return Err(Error("duplicate type completion"));
        }
        entry.1 = Some(semantic_depth);
        Ok(())
    }
    /// Encodes one nested record using the decoder's matching depth budget.
    pub fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<T, Error> {
        if self.depth >= MAX_NESTING_DEPTH {
            return Err(Error("metadata nesting limit exceeded"));
        }
        self.depth += 1;
        let result = f(self);
        self.depth -= 1;
        result
    }
    /// Encodes the records of an item, which [`Self::describe`] names if
    /// that fails.
    pub fn item<T: FlibItem>(&mut self, id: Idx<T>, record: &impl Encode) -> Result<(), Error> {
        let result = record.encode(self);
        if result.is_err() {
            self.failed_item = Some((T::KIND, id.into_raw()));
        }
        result
    }
    /// `error`, with the name of the item that could not be written.
    pub fn describe(&self, error: &Error, items: &crate::ItemTree) -> String {
        let Some((kind, raw)) = self.failed_item else {
            return error.to_string();
        };
        let (kind, name) = match kind {
            IdKind::Module => ("module", Some(items.modules[Idx::from_raw(raw)].name)),
            IdKind::Function => ("function", Some(items.functions[Idx::from_raw(raw)].name)),
            IdKind::Struct => ("type", Some(items.structs[Idx::from_raw(raw)].name)),
            IdKind::Trait => ("trait", Some(items.traits[Idx::from_raw(raw)].name)),
            IdKind::Const => ("constant", items.consts[Idx::from_raw(raw)].name),
            IdKind::TypeAlias => ("type", Some(items.type_aliases[Idx::from_raw(raw)].name)),
            IdKind::Macro => ("macro", Some(items.macros[Idx::from_raw(raw)].name)),
            IdKind::Impl => {
                let trait_ = items.impls[Idx::from_raw(raw)].trait_;
                (
                    "an implementation of",
                    trait_.map(|id| items.traits[id].name),
                )
            }
            IdKind::Crate | IdKind::MacroScope | IdKind::File => return error.to_string(),
        };
        match name {
            Some(name) => format!("{error} in {kind} `{name}`"),
            None => format!("{error} in an unnamed item"),
        }
    }
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
    /// Returns the number of bytes already written.
    pub fn bytes_written(&self) -> usize {
        self.bytes.len()
    }
    /// Reserves output space for an encoding whose previous size is known.
    pub fn reserve_bytes(&mut self, additional: usize) {
        self.bytes.reserve(additional);
    }
    /// Writes one bounded byte stream without treating bytes as collection records.
    pub fn blob(&mut self, bytes: &[u8]) -> Result<(), Error> {
        if bytes.len() > MAX_BYTE_LENGTH {
            return Err(Error("metadata allocation limit exceeded"));
        }
        (bytes.len() as u32).encode(self)?;
        self.write(bytes);
        Ok(())
    }
    pub fn write(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }
}

/// The names that a stream's symbol references resolve to.
#[derive(Debug)]
enum SymbolTable {
    /// The names that appeared inline so far.
    Seen(Vec<Symbol>),
    /// Every name of the stream, read before its records.
    Complete(std::sync::Arc<[Symbol]>),
}

impl SymbolTable {
    fn get(&self, index: u32) -> Option<Symbol> {
        let symbols = match self {
            Self::Seen(symbols) => symbols.as_slice(),
            Self::Complete(symbols) => symbols,
        };
        symbols.get(index as usize).copied()
    }
}

/// A bounded metadata reader. Lengths and nesting are checked before allocation.
#[derive(Debug)]
pub struct Decoder<'a> {
    pub(crate) trusted_builtin_suite: bool,
    staged_mir_typing: bool,
    proc_macro_resolver: Option<std::sync::Arc<dyn crate::ProcMacroResolver>>,
    proc_macro_error: Option<String>,
    bytes: &'a [u8],
    position: usize,
    depth: u32,
    pub ids: IdMap,
    symbols: Option<SymbolTable>,
    contexts: BTreeMap<u32, u32>,
    groups: BTreeMap<u32, u32>,
    types: Vec<Option<(u32, u32)>>,
    type_depths: BTreeMap<u32, u32>,
    allocations: Vec<allocations::DecodedAllocation>,
    allocation_memo: BTreeMap<allocations::AllocationKey, allocations::AllocationMemo>,
    expanded_allocation_bytes: [usize; 2],
    shared_allocation_budget: Option<AllocationBudget>,
}

/// A cumulative expansion limit shared by independently decoded records.
#[derive(Debug, Clone)]
pub struct AllocationBudget(std::sync::Arc<[std::sync::atomic::AtomicUsize; 2]>);

impl AllocationBudget {
    /// Copies the spent budget once per archive when forking an imported graph.
    /// Its lazy function and data readers still share one limit in each fork.
    pub fn forked_copies() -> impl FnMut(&Self) -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut copies = BTreeMap::<usize, Self>::new();
        move |budget| {
            copies
                .entry(std::sync::Arc::as_ptr(&budget.0).addr())
                .or_insert_with(|| {
                    Self(std::sync::Arc::new(budget.0.each_ref().map(|spent| {
                        AtomicUsize::new(spent.load(Ordering::Relaxed))
                    })))
                })
                .clone()
        }
    }
}

impl<'a> Decoder<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self::with_ids(bytes, IdMap::default())
    }
    /// Skips type checking of decoded MIR bodies. Only for a built-in suite
    /// whose exact bytes this compiler type checked when it staged them.
    pub fn skip_staged_mir_typing(&mut self) {
        self.staged_mir_typing = true;
    }
    /// Whether decoded MIR bodies were type checked when the suite was staged.
    pub fn mir_typing_staged(&self) -> bool {
        self.staged_mir_typing
    }
    pub fn with_ids(bytes: &'a [u8], ids: IdMap) -> Self {
        Self {
            trusted_builtin_suite: false,
            staged_mir_typing: false,
            bytes,
            position: 0,
            depth: 0,
            proc_macro_resolver: None,
            proc_macro_error: None,
            ids,
            symbols: None,
            contexts: BTreeMap::new(),
            groups: BTreeMap::new(),
            types: Vec::new(),
            type_depths: BTreeMap::new(),
            allocations: Vec::new(),
            allocation_memo: BTreeMap::new(),
            expanded_allocation_bytes: [0; 2],
            shared_allocation_budget: None,
        }
    }
    /// Shares this stream's expansion limit with readers of its child records.
    pub fn share_allocation_budget(&mut self) -> AllocationBudget {
        self.shared_allocation_budget
            .get_or_insert_with(|| {
                AllocationBudget(std::sync::Arc::new(
                    self.expanded_allocation_bytes
                        .map(std::sync::atomic::AtomicUsize::new),
                ))
            })
            .clone()
    }
    /// Attaches the parent stream's limit before reading an independent record.
    pub fn with_allocation_budget(mut self, budget: AllocationBudget) -> Self {
        self.shared_allocation_budget = Some(budget);
        self
    }
    /// Installs the driver-owned host resolver shared by one compilation graph.
    pub fn set_proc_macro_resolver(
        &mut self,
        resolver: std::sync::Arc<dyn crate::ProcMacroResolver>,
    ) {
        self.proc_macro_resolver = Some(resolver);
    }
    /// The host's detailed failure, when procedural-macro restoration failed.
    pub fn proc_macro_error(&self) -> Option<&str> {
        self.proc_macro_error.as_deref()
    }
    pub(crate) fn resolve_proc_macro(
        &mut self,
        descriptor: &[u8],
    ) -> Result<std::sync::Arc<dyn crate::ProcMacroExpander>, Error> {
        let resolver = self
            .proc_macro_resolver
            .as_ref()
            .ok_or(Error("procedural macro metadata requires a host resolver"))?;
        match resolver.resolve(descriptor) {
            Ok(expander) => Ok(expander),
            Err(message) => {
                self.proc_macro_error = Some(message);
                Err(Error(
                    "cannot restore procedural macro host; rebuild artifact",
                ))
            }
        }
    }
    /// Returns the semantic depth of a validated interned type in this stream.
    pub fn type_depth(&self, raw: u32) -> Option<u32> {
        self.type_depths.get(&raw).copied()
    }
    /// Reserves the next sequential type slot, rejecting duplicate/forward definitions.
    pub fn reserve_type(&mut self, wire: u32) -> Result<(), Error> {
        if self.types.len() >= MAX_RECORD_LENGTH {
            return Err(Error("type table limit exceeded"));
        }
        if wire as usize != self.types.len() {
            return Err(Error("invalid type definition slot"));
        }
        self.types.push(None);
        Ok(())
    }
    /// Publishes the interned process key only after all children validate.
    pub fn complete_type(&mut self, wire: u32, raw: u32, semantic_depth: u32) -> Result<(), Error> {
        if semantic_depth == 0 || semantic_depth > MAX_NESTING_DEPTH {
            return Err(Error("type semantic nesting limit exceeded"));
        }
        let entry = self
            .types
            .get_mut(wire as usize)
            .ok_or(Error("unreserved type definition"))?;
        if entry.is_some() {
            return Err(Error("duplicate type completion"));
        }
        if self.type_depths.contains_key(&raw) {
            return Err(Error("duplicate semantic type definition"));
        }
        self.type_depths.insert(raw, semantic_depth);
        *entry = Some((raw, semantic_depth));
        Ok(())
    }
    /// Resolves a completed type slot; unresolved parents and forward references fail.
    pub fn type_reference(&self, wire: u32) -> Result<(u32, u32), Error> {
        self.types
            .get(wire as usize)
            .copied()
            .flatten()
            .ok_or(Error("unresolved type reference"))
    }
    pub fn read(&mut self, count: usize) -> Result<&'a [u8], Error> {
        let end = self
            .position
            .checked_add(count)
            .ok_or(Error("metadata length overflow"))?;
        let result = self
            .bytes
            .get(self.position..end)
            .ok_or(Error("truncated metadata"))?;
        self.position = end;
        Ok(result)
    }
    pub fn remaining(&self) -> usize {
        self.bytes.len() - self.position
    }
    pub fn finish(&self) -> Result<(), Error> {
        if self.remaining() == 0 {
            Ok(())
        } else {
            Err(Error("trailing metadata bytes"))
        }
    }
    pub fn enter(&mut self) -> Result<(), Error> {
        if self.depth >= MAX_NESTING_DEPTH {
            return Err(Error("metadata nesting limit exceeded"));
        }
        self.depth += 1;
        Ok(())
    }
    pub fn leave(&mut self) {
        self.depth -= 1;
    }
    pub fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<T, Error> {
        self.enter()?;
        let result = f(self);
        self.leave();
        result
    }
    /// Borrows a bounded byte stream without allocating its decoded contents.
    pub fn blob(&mut self) -> Result<&'a [u8], Error> {
        let length = self.bounded_length(MAX_BYTE_LENGTH)?;
        self.read(length)
    }
    pub fn length(&mut self) -> Result<usize, Error> {
        self.bounded_length(MAX_RECORD_LENGTH)
    }
    /// Reads `count` records. A wrong count reserves little before it fails.
    fn records<T: Decode>(&mut self, count: usize) -> Result<Vec<T>, Error> {
        let mut records = Vec::with_capacity(count.min(4096));
        for _ in 0..count {
            records.push(T::decode(self)?);
        }
        Ok(records)
    }
    /// How many bytes have been read, which locates an error.
    pub fn position(&self) -> usize {
        self.position
    }
    fn bounded_length(&mut self, limit: usize) -> Result<usize, Error> {
        let n = u32::decode(self)? as usize;
        if n > self.remaining() || n > limit {
            return Err(Error("metadata allocation limit exceeded"));
        }
        Ok(n)
    }
}

/// An explicitly tagged, deterministic binary record.
pub trait Encode {
    fn encode(&self, encoder: &mut Encoder) -> Result<(), Error>;
}
/// A checked binary record reader.
pub trait Decode: Sized {
    fn decode(decoder: &mut Decoder<'_>) -> Result<Self, Error>;
}

macro_rules! integer { ($($ty:ty),*) => { $(
    impl Encode for $ty { fn encode(&self,e:&mut Encoder)->Result<(),Error>{e.write(&self.to_le_bytes());Ok(())} }
    impl Decode for $ty { fn decode(d:&mut Decoder<'_>)->Result<Self,Error>{let mut bytes=[0;std::mem::size_of::<Self>()];bytes.copy_from_slice(d.read(std::mem::size_of::<Self>())?);Ok(Self::from_le_bytes(bytes))} }
)* }; }
integer!(u8, u16, u32, u64, u128, i8, i16, i32, i64, i128);
impl Encode for usize {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        {
            if *self > MAX_RECORD_LENGTH {
                return Err(Error("metadata allocation limit exceeded"));
            }
            u32::try_from(*self)
                .map_err(|_| Error("metadata index overflow"))?
                .encode(e)
        }
    }
}
impl Decode for usize {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        let value = u32::decode(d)? as usize;
        if value > MAX_RECORD_LENGTH {
            return Err(Error("metadata index limit exceeded"));
        }
        Ok(value)
    }
}
impl Encode for bool {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        u8::from(*self).encode(e)
    }
}
impl Decode for bool {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        match u8::decode(d)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error("invalid boolean tag")),
        }
    }
}
impl Encode for char {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        (*self as u32).encode(e)
    }
}
impl Decode for char {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        char::from_u32(u32::decode(d)?).ok_or(Error("invalid character"))
    }
}
impl Encode for str {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        e.blob(self.as_bytes())
    }
}
impl Encode for String {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        self.as_str().encode(e)
    }
}
impl Decode for String {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        let text = std::str::from_utf8(d.blob()?).map_err(|_| Error("invalid metadata utf-8"))?;
        Ok(text.to_owned())
    }
}
impl Decode for std::sync::Arc<str> {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        let text = std::str::from_utf8(d.blob()?).map_err(|_| Error("invalid metadata utf-8"))?;
        Ok(text.into())
    }
}
impl<T: Encode + ?Sized> Encode for &T {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        (**self).encode(e)
    }
}
impl<T: Encode> Encode for Box<T> {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        e.nested(|e| (**self).encode(e))
    }
}
impl<T: Encode> Encode for Box<[T]> {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        self.as_ref().encode(e)
    }
}
impl Encode for Box<str> {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        self.as_ref().encode(e)
    }
}
impl<T: Decode> Decode for Box<T> {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        d.enter()?;
        let result = T::decode(d).map(Box::new);
        d.leave();
        result
    }
}
impl<T: Encode> Encode for [T] {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        e.nested(|e| {
            self.len().encode(e)?;
            for value in self {
                value.encode(e)?;
            }
            Ok(())
        })
    }
}
impl<T: Encode> Encode for Vec<T> {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        self.as_slice().encode(e)
    }
}
impl<T: Decode> Decode for Vec<T> {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        let n = d.length()?;
        d.nested(|d| d.records(n))
    }
}
impl<T: Decode> Decode for Box<[T]> {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        Ok(Vec::<T>::decode(d)?.into_boxed_slice())
    }
}
impl Decode for Box<str> {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        Ok(String::decode(d)?.into_boxed_str())
    }
}
impl<T: Encode> Encode for Option<T> {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        match self {
            None => 0u8.encode(e),
            Some(v) => {
                1u8.encode(e)?;
                v.encode(e)
            }
        }
    }
}
impl<T: Decode> Decode for Option<T> {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        match u8::decode(d)? {
            0 => Ok(None),
            1 => Ok(Some(T::decode(d)?)),
            _ => Err(Error("invalid option tag")),
        }
    }
}
macro_rules! tuple { ($($t:ident:$n:tt),*) => {
impl<$($t:Encode),*> Encode for ($($t,)*) {fn encode(&self,e:&mut Encoder)->Result<(),Error>{$((self.$n).encode(e)?;)*Ok(())}}
impl<$($t:Decode),*> Decode for ($($t,)*) {fn decode(d:&mut Decoder<'_>)->Result<Self,Error>{Ok(($($t::decode(d)?,)*))}}
}; }
tuple!(A:0,B:1);
tuple!(A:0,B:1,C:2);
tuple!(A:0,B:1,C:2,D:3);

impl Encode for Symbol {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        if let Some(symbols) = &mut e.symbols {
            if let Some(&index) = symbols.get(self) {
                return (SYMBOL_REFERENCE | index).encode(e);
            }
            if symbols.len() < MAX_RECORD_LENGTH {
                symbols.insert(*self, symbols.len() as u32);
            }
        }
        self.as_str().encode(e)
    }
}
// Inline symbol lengths fit below this bit. In a crate's HIR stream the other
// values refer to the order in which the inline names appeared.
const SYMBOL_REFERENCE: u32 = 1 << 31;

impl Decode for Symbol {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        let code = u32::decode(d)?;
        if code & SYMBOL_REFERENCE != 0
            && let Some(symbols) = &d.symbols
        {
            return symbols
                .get(code & !SYMBOL_REFERENCE)
                .ok_or(Error("invalid metadata symbol reference"));
        }
        let length = code as usize;
        if length > MAX_BYTE_LENGTH || length > d.remaining() {
            return Err(Error("metadata allocation limit exceeded"));
        }
        let text =
            std::str::from_utf8(d.read(length)?).map_err(|_| Error("invalid metadata utf-8"))?;
        let symbol = Symbol::intern(text);
        if let Some(SymbolTable::Seen(symbols)) = &mut d.symbols
            && symbols.len() < MAX_RECORD_LENGTH
        {
            symbols.push(symbol);
        }
        Ok(symbol)
    }
}

#[test]
fn archive_symbols_reuse_only_preceding_names() {
    let name = Symbol::intern("État");
    let mut encoder = Encoder::new();
    encoder.symbols = Some(Default::default());
    name.encode(&mut encoder).unwrap();
    name.encode(&mut encoder).unwrap();
    let bytes = encoder.into_bytes();
    let inline_length = 4 + name.as_str().len();
    assert_eq!(&bytes[inline_length..], &SYMBOL_REFERENCE.to_le_bytes());

    let mut decoder = Decoder::new(&bytes);
    decoder.symbols = Some(SymbolTable::Seen(Vec::new()));
    assert_eq!(Symbol::decode(&mut decoder), Ok(name));
    assert_eq!(Symbol::decode(&mut decoder), Ok(name));
    decoder.finish().unwrap();

    let mut decoder = Decoder::new(&bytes[inline_length..]);
    decoder.symbols = Some(SymbolTable::Seen(Vec::new()));
    assert_eq!(
        Symbol::decode(&mut decoder),
        Err(Error("invalid metadata symbol reference"))
    );
}

impl Encode for flux_syntax::TextRange {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        match &e.positions {
            Positions::Exact | Positions::Ranges => {}
            Positions::Omitted => {
                if let Some(ranges) = &mut e.omitted_ranges {
                    ranges.extend_from_slice(&self.start().to_le_bytes());
                    ranges.extend_from_slice(&self.end().to_le_bytes());
                }
                return 2u8.encode(e);
            }
            Positions::Lines(lines, file) => {
                let (start, end) = (
                    lines.locate(*file, self.start()),
                    lines.locate(*file, self.end()),
                );
                3u8.encode(e)?;
                for (path, place) in [start, end] {
                    (path.into_iter().chain(place)).try_for_each(|value| value.encode(e))?;
                }
                return Ok(());
            }
        }
        if let Some((file, base)) = e.ids.source_range(*self) {
            1u8.encode(e)?;
            crate::FileId(file).encode(e)?;
            (self.start() - base).encode(e)?;
            (self.end() - base).encode(e)
        } else {
            0u8.encode(e)?;
            self.start().encode(e)?;
            self.end().encode(e)
        }
    }
}
impl Decode for flux_syntax::TextRange {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        let (base, limit) = match u8::decode(d)? {
            0 => (0, u32::MAX),
            1 => {
                let file = crate::FileId::decode(d)?;
                d.ids
                    .source_bounds(file.0)
                    .ok_or(Error("missing included source coordinates"))?
            }
            _ => return Err(Error("invalid source range tag")),
        };
        let start = u32::decode(d)?;
        let end = u32::decode(d)?;
        if start > end {
            return Err(Error("invalid source range"));
        }
        let start = base
            .checked_add(start)
            .ok_or(Error("source range overflow"))?;
        let end = base
            .checked_add(end)
            .ok_or(Error("source range overflow"))?;
        if end > limit {
            return Err(Error("source range exceeds included source"));
        }
        Ok(Self::new(start, end))
    }
}
impl Encode for flux_syntax::NodeId {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        // Syntax indices shift when an edit adds nodes above; no other
        // crate reads them.
        if !matches!(e.positions, Positions::Exact) {
            return 0u32.encode(e);
        }
        // A syntax index is a u32 and does not size a metadata allocation.
        (self.index() as u32).encode(e)
    }
}
impl Decode for flux_syntax::NodeId {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        Ok(Self::from_raw(u32::decode(d)?))
    }
}
impl Encode for std::path::PathBuf {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        self.to_str()
            .ok_or(Error("non-utf-8 metadata path"))?
            .encode(e)
    }
}
impl Decode for std::path::PathBuf {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        Ok(String::decode(d)?.into())
    }
}

/// The arena kind associated with a typed semantic index.
pub trait FlibItem {
    const KIND: IdKind;
    const REMAP: bool = true;
}
impl FlibItem for crate::Expr {
    const KIND: IdKind = IdKind::Function;
    const REMAP: bool = false;
}
macro_rules! item { ($($t:ty=>$kind:ident),*) => {$(impl FlibItem for $t {const KIND:IdKind=IdKind::$kind;})*}; }
item!(crate::Module=>Module,crate::Function=>Function,crate::Struct=>Struct,crate::Trait=>Trait,crate::Impl=>Impl,crate::Const=>Const,crate::TypeAlias=>TypeAlias,crate::MacroDef=>Macro,crate::MacroScope=>MacroScope);
impl<T: FlibItem> Encode for Idx<T> {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        match T::REMAP {
            true => e.id(T::KIND, self.into_raw()),
            false => self.into_raw().encode(e),
        }
    }
}
impl<T: FlibItem> Decode for Idx<T> {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        let raw = u32::decode(d)?;
        Ok(Self::from_raw(if T::REMAP {
            d.ids.get(T::KIND, raw)?
        } else {
            raw
        }))
    }
}
macro_rules! index {
    ($t:ty,$kind:ident) => {
        impl Encode for $t {
            fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
                e.id(IdKind::$kind, self.0)
            }
        }
        impl Decode for $t {
            fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
                let raw = u32::decode(d)?;
                Ok(Self(d.ids.get(IdKind::$kind, raw)?))
            }
        }
    };
}
impl Encode for crate::FileId {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        if *self == Self::UNKNOWN {
            u32::MAX.encode(e)
        } else {
            e.id(IdKind::File, self.0)
        }
    }
}
impl Decode for crate::FileId {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        let raw = u32::decode(d)?;
        if raw == u32::MAX {
            Ok(Self::UNKNOWN)
        } else {
            Ok(Self(d.ids.get(IdKind::File, raw)?))
        }
    }
}
index!(crate::CrateId, Crate);

impl<K: Encode + Eq + std::hash::Hash, V: Encode, S: std::hash::BuildHasher> Encode
    for std::collections::HashMap<K, V, S>
{
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        fn encoded(record: &impl Encode, e: &mut Encoder) -> Result<Vec<u8>, Error> {
            // Lend the map to the scratch encoder: cloning it per entry made
            // encoding quadratic in the number of mapped items.
            let mut wire = Encoder::with_ids(std::mem::take(&mut e.ids));
            wire.positions = e.positions.clone();
            wire.depth = e.depth;
            let result = record.encode(&mut wire);
            e.ids = std::mem::take(&mut wire.ids);
            result.map(|()| wire.into_bytes())
        }
        let mut entries = Vec::new();
        for (key, value) in self {
            entries.push((encoded(key, e)?, key, value));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        // Keys that differ only in positions are equal when those are left
        // out. Their values decide the order then, not the map's.
        for run in entries.chunk_by_mut(|a, b| a.0 == b.0) {
            if run.len() > 1 {
                let mut values = Vec::with_capacity(run.len());
                for entry in run.iter() {
                    values.push(encoded(entry.2, e)?);
                }
                let mut order: Vec<_> = values
                    .into_iter()
                    .zip(run.iter().map(|x| (x.1, x.2)))
                    .collect();
                order.sort_by(|a, b| a.0.cmp(&b.0));
                for (entry, (_, (key, value))) in run.iter_mut().zip(order) {
                    (entry.1, entry.2) = (key, value);
                }
            }
        }
        entries.len().encode(e)?;
        for (_, key, value) in entries {
            key.encode(e)?;
            value.encode(e)?;
        }
        Ok(())
    }
}
impl<K: Decode + Eq + std::hash::Hash, V: Decode, S: std::hash::BuildHasher + Default> Decode
    for std::collections::HashMap<K, V, S>
{
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        let n = d.length()?;
        let mut result = Self::default();
        for _ in 0..n {
            if result.insert(K::decode(d)?, V::decode(d)?).is_some() {
                return Err(Error("duplicate metadata map key"));
            }
        }
        Ok(result)
    }
}
impl Encode for flux_syntax::Edition {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        let value = match self {
            Self::E2015 => 0u8,
            Self::E2018 => 1,
            Self::E2021 => 2,
            Self::E2024 => 3,
        };
        value.encode(e)
    }
}
impl Decode for flux_syntax::Edition {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        match u8::decode(d)? {
            0 => Ok(Self::E2015),
            1 => Ok(Self::E2018),
            2 => Ok(Self::E2021),
            3 => Ok(Self::E2024),
            _ => Err(Error("unsupported metadata edition")),
        }
    }
}
impl Encode for crate::Intrinsic {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        self.name().encode(e)
    }
}
impl Decode for crate::Intrinsic {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        Self::from_name(&String::decode(d)?).ok_or(Error("unsupported intrinsic identity"))
    }
}

impl<T: Encode> Encode for std::sync::Arc<T> {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        (**self).encode(e)
    }
}
impl<T: Decode> Decode for std::sync::Arc<T> {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        Ok(Self::new(T::decode(d)?))
    }
}
impl<K: Encode + Ord, V: Encode> Encode for BTreeMap<K, V> {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        self.len().encode(e)?;
        for (k, v) in self {
            k.encode(e)?;
            v.encode(e)?;
        }
        Ok(())
    }
}
impl<K: Decode + Ord, V: Decode> Decode for BTreeMap<K, V> {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        let n = d.length()?;
        let mut map = Self::new();
        for _ in 0..n {
            if map.insert(K::decode(d)?, V::decode(d)?).is_some() {
                return Err(Error("duplicate metadata map key"));
            }
        }
        Ok(map)
    }
}
impl Encode for flux_syntax::CfgOptions {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        self.names.encode(e)?;
        self.values.encode(e)?;
        // Abort retains the old boolean bytes. Bit one adds unwind without
        // changing existing default syntax metadata.
        (u8::from(self.debug_assertions)
            | (u8::from(self.panic_strategy == flux_syntax::PanicStrategy::Unwind) << 1))
            .encode(e)
    }
}
impl Decode for flux_syntax::CfgOptions {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        let names = Decode::decode(d)?;
        let values = Decode::decode(d)?;
        let flags = u8::decode(d)?;
        if flags & !3 != 0 {
            return Err(Error::new("invalid syntax configuration flags"));
        }
        Ok(Self {
            names,
            values,
            debug_assertions: flags & 1 != 0,
            panic_strategy: if flags & 2 == 0 {
                flux_syntax::PanicStrategy::Abort
            } else {
                flux_syntax::PanicStrategy::Unwind
            },
        })
    }
}
impl Encode for flux_syntax::PanicStrategy {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        match self {
            Self::Abort => 0u8,
            Self::Unwind => 1u8,
        }
        .encode(e)
    }
}
impl Decode for flux_syntax::PanicStrategy {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        match u8::decode(d)? {
            0 => Ok(Self::Abort),
            1 => Ok(Self::Unwind),
            _ => Err(Error::new("invalid panic strategy")),
        }
    }
}

impl Encode for crate::TrackedInputs {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        self.files.len().encode(e)?;
        for (path, digest) in &self.files {
            path.encode(e)?;
            digest.as_slice().encode(e)?;
        }
        self.environment.encode(e)?;
        self.macro_outputs.encode(e)
    }
}
impl Decode for crate::TrackedInputs {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        let count = d.length()?;
        let mut files = BTreeMap::new();
        for _ in 0..count {
            let path = Decode::decode(d)?;
            let bytes = Vec::<u8>::decode(d)?;
            let digest = bytes
                .try_into()
                .map_err(|_| Error("invalid tracked file digest"))?;
            if files.insert(path, digest).is_some() {
                return Err(Error("duplicate tracked input path"));
            }
        }
        Ok(Self {
            files,
            environment: Decode::decode(d)?,
            macro_outputs: Decode::decode(d)?,
        })
    }
}
