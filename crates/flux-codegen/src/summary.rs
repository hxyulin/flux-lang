//! What unit planning reads of each definition of a program.
//!
//! Placement and unit keys need a definition's name, what it refers to, a
//! hash of its contents and a few flags, never its body. A build keeps these
//! in a [`Table`], and the next build of the program lowers only the
//! instances whose inputs changed: every other definition is a name in the
//! module with a [`Summaries`] entry in place of a body. The definitions of
//! the units that then have to compile are lowered before those units are
//! built.

use std::sync::Arc;

/// No entry, symbol or declaration.
pub(crate) const ABSENT: u32 = u32::MAX;

/// A data object, not a function.
pub(crate) const DATA: u8 = 1;
/// The definition is private to its module.
pub(crate) const LOCAL: u8 = 1 << 1;
/// An unoptimized unit copies the function wherever it is called.
pub(crate) const SMALL: u8 = 1 << 2;
/// A constructor, a destructor or a definition with a section.
pub(crate) const SPECIAL: u8 = 1 << 3;
/// Every unit that uses the constant gets a copy.
pub(crate) const COPIED: u8 = 1 << 4;
/// A data declaration.
pub(crate) const EXTERNAL: u8 = 1 << 5;

/// Strings stored end to end.
#[derive(Default)]
pub(crate) struct Strings {
    pub(crate) ends: Vec<u32>,
    pub(crate) bytes: Vec<u8>,
}

impl Strings {
    pub(crate) fn push(&mut self, text: &str) {
        self.bytes.extend_from_slice(text.as_bytes());
        self.ends.push(self.bytes.len() as u32);
    }

    pub(crate) fn len(&self) -> usize {
        self.ends.len()
    }

    pub(crate) fn get(&self, index: usize) -> &str {
        let start = match index {
            0 => 0,
            _ => self.ends[index - 1] as usize,
        };
        let bytes = &self.bytes[start..self.ends[index] as usize];
        // The bytes came from `push` or passed `Strings::is_valid`.
        std::str::from_utf8(bytes).unwrap_or_default()
    }

    /// Whether the offsets and the text of decoded strings are well formed.
    pub(crate) fn is_valid(&self) -> bool {
        let mut start = 0;
        self.ends.iter().all(|&end| {
            let ordered = start <= end && end as usize <= self.bytes.len();
            let text =
                ordered && std::str::from_utf8(&self.bytes[start as usize..end as usize]).is_ok();
            start = end;
            text
        })
    }
}

/// The definitions of one build of a program, numbered as its module's
/// symbols were: functions, then data. A reference names a definition by
/// that number, or a function declaration by its index after the last
/// definition.
#[derive(Default)]
pub(crate) struct Table {
    /// The names of the definitions, then of the function declarations.
    pub(crate) names: Strings,
    pub(crate) flags: Vec<u8>,
    /// What a function adds to the size of its unit.
    pub(crate) weights: Vec<u32>,
    /// Everything a unit that owns or copies the definition compiles.
    pub(crate) hashes: Vec<[u8; 32]>,
    /// Everything a unit that only refers to the definition compiles.
    pub(crate) declarations: Vec<[u8; 32]>,
    pub(crate) reference_ends: Vec<u32>,
    pub(crate) references: Vec<u32>,
}

impl Table {
    pub(crate) fn definitions(&self) -> usize {
        self.flags.len()
    }

    pub(crate) fn references(&self, entry: usize) -> &[u32] {
        let start = match entry {
            0 => 0,
            _ => self.reference_ends[entry - 1] as usize,
        };
        &self.references[start..self.reference_ends[entry] as usize]
    }

    pub(crate) fn has(&self, entry: usize, flag: u8) -> bool {
        self.flags[entry] & flag != 0
    }

    /// Whether every array covers every definition and every reference
    /// names a definition or a declaration.
    pub(crate) fn is_valid(&self) -> bool {
        let definitions = self.definitions();
        let mut start = 0;
        self.names.is_valid()
            && self.names.len() >= definitions
            && self.weights.len() == definitions
            && self.hashes.len() == definitions
            && self.declarations.len() == definitions
            && self.reference_ends.len() == definitions
            && self.reference_ends.iter().all(|&end| {
                let ordered = start <= end && end as usize <= self.references.len();
                start = end;
                ordered
            })
            && self
                .references
                .iter()
                .all(|&target| (target as usize) < self.names.len())
    }
}

/// The definitions of a module that have a [`Table`] entry in place of a
/// body, or beside one that nothing has read yet.
pub struct Summaries {
    pub(crate) table: Arc<Table>,
    /// Each module symbol's entry, or [`ABSENT`] for a definition that was
    /// lowered in this build.
    pub(crate) entries: Vec<u32>,
    /// The module symbol of each entry.
    pub(crate) symbols: Vec<u32>,
    /// The module's declaration for each of the table's.
    pub(crate) decls: Vec<u32>,
}

impl Summaries {
    /// The entry of a module symbol.
    pub(crate) fn entry(&self, symbol: usize) -> Option<usize> {
        match self.entries.get(symbol) {
            Some(&entry) if entry != ABSENT => Some(entry as usize),
            _ => None,
        }
    }
}
