//! Ownership scans and reference-table construction.

use super::{Decode, Decoder, Encode, Encoder, Error, IdKind, IdMap};
use crate::{CrateId, ItemTree};

pub(super) const ITEM_KINDS: [IdKind; 10] = [
    IdKind::Module,
    IdKind::Function,
    IdKind::Struct,
    IdKind::Trait,
    IdKind::Impl,
    IdKind::Const,
    IdKind::TypeAlias,
    IdKind::Macro,
    IdKind::MacroScope,
    IdKind::File,
];

/// Process indices of one crate in deterministic per-arena order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CrateIndices {
    pub modules: Vec<u32>,
    pub functions: Vec<u32>,
    pub structs: Vec<u32>,
    pub traits: Vec<u32>,
    pub impls: Vec<u32>,
    pub consts: Vec<u32>,
    pub type_aliases: Vec<u32>,
    pub macros: Vec<u32>,
    pub macro_scopes: Vec<u32>,
    pub files: Vec<u32>,
    /// File IDs and half-open process coordinate intervals of included sources.
    pub source_ranges: Vec<(u32, u32, u32)>,
    /// The positions in each table, in the order of [`CrateIndices::tables`],
    /// of the rows that no dependent can reach. Dependents number the other
    /// rows first, so that a new hidden row moves nothing they refer to.
    pub hidden: [Vec<u32>; 10],
}
impl CrateIndices {
    /// The tables without their hidden rows.
    pub fn declared(&self) -> Self {
        let mut declared = Self {
            hidden: Default::default(),
            ..self.clone()
        };
        for (table, hidden) in declared.tables_mut().into_iter().zip(&self.hidden) {
            let mut position = 0;
            table.retain(|_| {
                position += 1;
                hidden.binary_search(&(position - 1)).is_err()
            });
        }
        declared
    }

    /// A table in the order in which dependents number it.
    fn for_dependents(&self, table: usize) -> std::borrow::Cow<'_, [u32]> {
        let rows = self.rows()[table];
        let hidden = &self.hidden[table];
        if hidden.is_empty() {
            return rows.into();
        }
        let mut ordered = Vec::with_capacity(rows.len());
        let mut start = 0;
        for &position in hidden {
            ordered.extend_from_slice(&rows[start..position as usize]);
            start = position as usize + 1;
        }
        ordered.extend_from_slice(&rows[start..]);
        ordered.extend(hidden.iter().map(|&position| rows[position as usize]));
        ordered.into()
    }

    /// Finds crate ownership without assuming contiguous process arena slices.
    pub fn collect(items: &ItemTree, krate: CrateId) -> Self {
        let first = krate.0 as usize;
        (Self::collect_range(items, first..first + 1).pop()).expect("one crate was asked for")
    }

    /// The indices of every crate, in crate order, from one pass over the tables.
    pub fn collect_all(items: &ItemTree) -> Vec<Self> {
        Self::collect_range(items, 0..items.crates.len())
    }

    fn collect_range(items: &ItemTree, crates: std::ops::Range<usize>) -> Vec<Self> {
        let mut all = vec![Self::default(); crates.len()];
        // Neighbouring rows mostly belong to one module.
        let mut last = None;
        let mut owner = |module: crate::ModuleId| match last {
            Some((known, krate)) if known == module => krate,
            _ => {
                let krate = items.modules[module].krate;
                last = Some((module, krate));
                krate
            }
        };
        let slot = |krate: CrateId| {
            let index = (krate.0 as usize).checked_sub(crates.start)?;
            (index < crates.len()).then_some(index)
        };
        macro_rules! rows {
            ($table:ident, $row:ident => $krate:expr) => {
                for (id, $row) in items.$table.iter() {
                    if let Some(index) = $krate.and_then(slot) {
                        all[index].$table.push(id.into_raw());
                    }
                }
            };
        }
        rows!(modules, row => Some(row.krate));
        rows!(functions, row => Some(owner(row.loc.module)));
        rows!(structs, row => Some(owner(row.loc.module)));
        rows!(traits, row => Some(owner(row.loc.module)));
        rows!(impls, row => Some(owner(row.module)));
        rows!(consts, row => Some(owner(row.loc.module)));
        rows!(type_aliases, row => Some(owner(row.loc.module)));
        rows!(macros, row => Some(row.krate));
        rows!(macro_scopes, row => row.def.map(|def| items.macros[def].krate));

        // Several item expansions can share one source file. The source
        // records retain every expansion, including ones with only imports.
        let parents: Vec<_> = (items.files.iter())
            .filter_map(|(&file, source)| Some((file.0, source.expansion_of?.0)))
            .collect();
        let mut expansions: Vec<_> = (items.body_expansions.iter())
            .map(|(&(from, _), expansion)| (from.0, expansion.file.0))
            .collect();
        expansions.sort_unstable();
        expansions.dedup();
        for (index, result) in all.iter_mut().enumerate() {
            let krate = CrateId((crates.start + index) as u32);
            result.collect_files(items, krate, &parents, &expansions);
        }
        all
    }

    fn collect_files(
        &mut self,
        items: &ItemTree,
        krate: CrateId,
        parents: &[(u32, u32)],
        expansions: &[(u32, u32)],
    ) {
        use flux_arena::Idx;
        let mut files = std::collections::BTreeSet::new();
        let mut last = None;
        let mut add = |file: crate::FileId| {
            if last != Some(file) {
                files.insert(file.0);
                last = Some(file);
            }
        };
        for &index in &self.modules {
            add(items.modules[Idx::from_raw(index)].file);
        }
        for &index in &self.functions {
            add(items.functions[Idx::from_raw(index)].loc.file);
        }
        for &index in &self.consts {
            add(items.consts[Idx::from_raw(index)].loc.file);
        }
        for &index in &self.macros {
            add(items.macros[Idx::from_raw(index)].file);
        }
        if let Some(retained) = items.artifact_files.get(&krate) {
            files.extend(retained.iter().map(|id| id.0));
        }
        loop {
            let old = files.len();
            for &(file, parent) in parents {
                if files.contains(&parent) {
                    files.insert(file);
                }
                if files.contains(&file) {
                    files.insert(parent);
                }
            }
            for &(from, file) in expansions {
                if files.contains(&from) {
                    files.insert(file);
                }
            }
            if files.len() == old {
                break;
            }
        }
        self.files = files.into_iter().collect();
        for &index in &self.files {
            if let Some(source) = items.files.get(&crate::FileId(index))
                && source.range_base != 0
            {
                self.source_ranges.push((
                    index,
                    source.range_base,
                    source.range_base + source.text().len() as u32,
                ));
            }
        }
    }

    /// Writes process indices as they are. Only the built-in suite, whose
    /// rows keep their indices, can be read back with them.
    pub(super) fn encode_runs(&self, e: &mut Encoder) -> Result<(), Error> {
        for rows in self.rows() {
            let mut runs: Vec<(u32, u32)> = Vec::new();
            for &row in rows {
                match runs.last_mut() {
                    Some((start, length)) if *start + *length == row => *length += 1,
                    _ => runs.push((row, 1)),
                }
            }
            runs.encode(e)?;
        }
        self.source_ranges.encode(e)
    }

    /// Reads indices into tables of these lengths.
    pub(super) fn decode_runs(counts: &[usize], d: &mut Decoder<'_>) -> Result<Self, Error> {
        let mut indices = Self::default();
        for (table, &count) in indices.tables_mut().into_iter().zip(counts) {
            for (start, length) in Vec::<(u32, u32)>::decode(d)? {
                let end = (start.checked_add(length))
                    .filter(|&end| end as usize <= count)
                    .ok_or(Error("invalid builtin crate index"))?;
                table.extend(start..end);
            }
        }
        indices.source_ranges = Decode::decode(d)?;
        Ok(indices)
    }

    /// Visits each independently indexed ownership table.
    pub fn tables(&self) -> [(IdKind, &[u32]); 10] {
        let rows = self.rows();
        std::array::from_fn(|index| (ITEM_KINDS[index], rows[index]))
    }

    fn rows(&self) -> [&[u32]; 10] {
        [
            &self.modules,
            &self.functions,
            &self.structs,
            &self.traits,
            &self.impls,
            &self.consts,
            &self.type_aliases,
            &self.macros,
            &self.macro_scopes,
            &self.files,
        ]
    }

    fn tables_mut(&mut self) -> [&mut Vec<u32>; 10] {
        [
            &mut self.modules,
            &mut self.functions,
            &mut self.structs,
            &mut self.traits,
            &mut self.impls,
            &mut self.consts,
            &mut self.type_aliases,
            &mut self.macros,
            &mut self.macro_scopes,
            &mut self.files,
        ]
    }

    /// Adds process-to-wire mappings. Slot zero is the artifact's own crate.
    pub fn add_mapping(&self, map: &mut IdMap, krate: CrateId, slot: u32) -> Result<(), Error> {
        self.add_mappings(map, krate, slot, ITEM_KINDS)
    }

    /// Maps only the crate and file references that token origins can encode.
    pub fn add_origin_mapping(
        &self,
        map: &mut IdMap,
        krate: CrateId,
        slot: u32,
    ) -> Result<(), Error> {
        self.add_mappings(map, krate, slot, [IdKind::File])
    }

    fn add_mappings(
        &self,
        map: &mut IdMap,
        krate: CrateId,
        slot: u32,
        kinds: impl IntoIterator<Item = IdKind>,
    ) -> Result<(), Error> {
        let shift = map.slot_shift();
        if slot > u32::MAX >> shift {
            return Err(Error("too many artifact dependencies"));
        }
        map.insert(IdKind::Crate, krate.0, slot);
        for kind in kinds {
            let table = kind as usize - 1;
            let indices = match slot {
                0 => self.rows()[table].into(),
                _ => self.for_dependents(table),
            };
            if indices.len() > 1usize << shift {
                return Err(Error("too many artifact items"));
            }
            map.insert_rows(kind, &indices, slot << shift, slot == 0);
        }
        for &(file, start, end) in &self.source_ranges {
            map.add_source_range(file, start, end);
        }
        Ok(())
    }
    /// Adds wire-to-process references for an already loaded dependency.
    pub fn add_decode_mapping(
        &self,
        map: &mut IdMap,
        krate: CrateId,
        slot: u32,
    ) -> Result<(), Error> {
        let shift = map.slot_shift();
        if slot > u32::MAX >> shift {
            return Err(Error("too many artifact dependencies"));
        }
        let rows = self.rows();
        if rows.iter().any(|indices| indices.len() > 1usize << shift) {
            return Err(Error("too many artifact items"));
        }
        // Collected and decoded ownership rows are in increasing process
        // order. Preserve inversion semantics for hand-built rows as well.
        if rows
            .iter()
            .any(|indices| indices.windows(2).any(|pair| pair[0] >= pair[1]))
            || !map.add_decode_slot(slot, krate.0, |table| match slot {
                0 => rows[table].into(),
                _ => self.for_dependents(table),
            })
        {
            let mut encoder = map.empty_strict();
            self.add_mapping(&mut encoder, krate, slot)?;
            map.extend(&encoder.inverse()?);
            return Ok(());
        }
        for &(file, start, end) in &self.source_ranges {
            map.add_source_range(file, start, end);
        }
        Ok(())
    }
}
