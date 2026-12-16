//! Trusted compiler-library prefix. This entry point is separate from user crates.
//!
//! Resolved semantic tables survive loading. Source-only body expansion caches
//! and unresolved sized-dispatch declarations are omitted: this prefix must use
//! decoded checked MIR, and its HIR bodies cannot be lowered again.
use std::sync::Arc;

use super::{
    AllocationBudget, CrateIndices, Decode, Decoder, Encode, Encoder, Error, IdMap,
    ItemArchiveLayout, SymbolTable,
};
use crate::def_map::Scope;
use crate::item_tree::{
    AssocItem, Const, Function, Impl, ImplTarget, Module, Struct, Trait, TypeAlias, Uses,
};
use crate::macros::{MacroDef, MacroScope};
use crate::{FileId, ItemTree, SourceDb};
use flux_arena::LayeredArena;
use flux_intern::Symbol;
use rustc_hash::FxHashMap;
use std::ops::Range;

const MAGIC: &str = "FLUX-BUILTIN-HIR-10";

/// How many rows of one table a part holds at most. The loader decodes parts
/// on several threads, so a part should take a fraction of a millisecond.
const PART_ROWS: usize = 1024;

/// One piece of the suite's records, which decodes without the others.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Modules(Range<usize>),
    Functions(Range<usize>),
    Structs(Range<usize>),
    Traits(Range<usize>),
    Impls(Range<usize>),
    Consts(Range<usize>),
    TypeAliases(Range<usize>),
    Scopes(Range<usize>),
    /// Macros and their scopes share hygiene contexts.
    Macros,
    Uses,
    Assoc,
    /// Every other table.
    Tables,
}

impl Part {
    /// The parts of a suite with these item counts, in file order.
    fn all(counts: &[usize; 11]) -> Vec<Self> {
        let mut parts = vec![Self::Tables, Self::Macros, Self::Uses, Self::Assoc];
        let mut split = |rows: usize, part: fn(Range<usize>) -> Self| {
            let starts = (0..rows).step_by(PART_ROWS);
            parts.extend(starts.map(|start| part(start..rows.min(start + PART_ROWS))));
        };
        split(counts[1], Self::Modules);
        split(counts[1], Self::Scopes);
        split(counts[2], Self::Functions);
        split(counts[3], Self::Structs);
        split(counts[4], Self::Traits);
        split(counts[5], Self::Impls);
        split(counts[6], Self::Consts);
        split(counts[7], Self::TypeAliases);
        parts
    }
}

/// The decoded records of one part of the suite.
pub struct BuiltinRows(Rows);

enum Rows {
    Modules(Vec<Module>),
    Functions(Vec<Function>),
    Structs(Vec<Struct>),
    Traits(Vec<Trait>),
    Impls(Vec<Impl>),
    Consts(Vec<Const>),
    TypeAliases(Vec<TypeAlias>),
    Scopes(Vec<Arc<Scope>>),
    Macros(LayeredArena<MacroDef>, LayeredArena<MacroScope>),
    Uses(Uses),
    Assoc(FxHashMap<(ImplTarget, Symbol), Vec<AssocItem>>),
    Tables(Box<ItemTree>),
}

fn write_rows<'a, T: Encode + 'a>(
    rows: impl Iterator<Item = &'a T>,
    range: &Range<usize>,
    e: &mut Encoder,
) -> Result<(), Error> {
    for value in rows.skip(range.start).take(range.len()) {
        value.encode(e)?;
    }
    Ok(())
}
fn read_arena<T: Decode>(count: usize, d: &mut Decoder<'_>) -> Result<LayeredArena<T>, Error> {
    let mut arena = LayeredArena::new();
    for _ in 0..count {
        arena.alloc(T::decode(d)?);
    }
    Ok(arena)
}

// Every table that has no part of its own.
macro_rules! tables {
    ($apply:ident) => {
        $apply!(
            sized_dispatch,
            native_libraries,
            trait_impls,
            trait_fns,
            block_modules,
            anon_consts,
            lang_traits,
            lang_enums,
            panic_fn,
            lang_fns,
            ctor_fns,
            default_variants,
            macro_names,
            exported_macros,
            macro_prelude
        );
    };
}
/// Identities of the compiler-owned libraries, in dependency order.
pub const BUILTIN_CRATE_NAMES: [&str; 4] = ["core", "alloc", "std", "proc_macro"];

fn roles(items: &ItemTree) -> Result<(), Error> {
    if items.crates.len() != BUILTIN_CRATE_NAMES.len()
        || items
            .crates
            .iter()
            .map(|c| (c.name.as_str(), c.is_core))
            .ne(BUILTIN_CRATE_NAMES
                .into_iter()
                .zip([true, true, false, false]))
    {
        return Err(Error("expected exact compiler library suite"));
    }
    if items.def_map.scopes.len() != items.modules.len() {
        return Err(Error("builtin scope count mismatch"));
    }
    for (index, data) in items.crates.iter().enumerate() {
        let roots = [
            FileId::CORE_ROOT,
            FileId::alloc_root(),
            FileId::std_root(),
            FileId::proc_macro_root(),
        ];
        if items
            .modules
            .get(data.root)
            .is_none_or(|module| module.krate.0 as usize != index || module.file != roots[index])
        {
            return Err(Error("invalid builtin crate root"));
        }
    }
    Ok(())
}

/// Writes the complete trusted compiler-library prefix and its exact source database.
/// The caller must bind this section to the current compiler build identity.
/// This format cannot be loaded through the ordinary user-crate loader.
pub fn write_builtin_suite(items: &ItemTree, db: &SourceDb, e: &mut Encoder) -> Result<(), Error> {
    roles(items)?;
    if !items.diagnostics.is_empty() {
        return Err(Error("cannot write erroneous builtin suite"));
    }
    for (&id, file) in &items.files {
        let Some((_, source)) = db.files().find(|(found, _)| *found == id) else {
            return Err(Error("builtin item source is absent from database"));
        };
        if file.path != source.path
            || file.text() != source.text()
            || file.edition != source.edition
            || file.range_base != source.range_base
            || file.expansion_of != source.expansion_of
        {
            return Err(Error("builtin item source disagrees with database"));
        }
    }
    let counts = [
        items.crates.len(),
        items.modules.len(),
        items.functions.len(),
        items.structs.len(),
        items.traits.len(),
        items.impls.len(),
        items.consts.len(),
        items.type_aliases.len(),
        items.macros.len(),
        items.macro_scopes.len(),
        db.files().count(),
    ];
    MAGIC.encode(e)?;
    for count in counts {
        if count > super::MAX_RECORD_LENGTH {
            return Err(Error("builtin table is too large"));
        }
        count.encode(e)?;
    }
    e.ids = IdMap::builtin_identity(&counts);
    for (id, file) in db.files() {
        if file.range_base != 0 {
            e.ids.add_source_range(
                id.0,
                file.range_base,
                file.range_base + file.text().len() as u32,
            );
        }
    }
    for (_, file) in db.files() {
        file.path.encode(e)?;
        file.text().encode(e)?;
        file.edition.encode(e)?;
        file.range_base.encode(e)?;
        file.expansion_of.encode(e)?;
    }
    // Loaded items have no expansions of bodies, which can own files.
    let mut loaded = items.clone();
    loaded.body_expansions = Default::default();
    for indices in CrateIndices::collect_all(&loaded) {
        indices.encode_runs(e)?;
    }
    let parts = Part::all(&counts);
    // The first pass only finds the names, so that every part can refer to
    // one table.
    let mut names = Encoder::with_ids(e.ids.clone());
    names.trusted_builtin_suite = true;
    names.symbols = Some(Default::default());
    for part in &parts {
        write_part(items, part, &mut names)?;
    }
    let mut names = names.symbols.unwrap_or_default();
    let mut ordered = vec![Symbol::intern(""); names.len()];
    for (&name, &index) in &names {
        ordered[index as usize] = name;
    }
    ordered.encode(e)?;
    for part in &parts {
        e.independent_records(|e| {
            e.trusted_builtin_suite = true;
            e.symbols = Some(std::mem::take(&mut names));
            let result = write_part(items, part, e);
            names = e.symbols.take().unwrap_or_default();
            result
        })?;
    }
    if names.len() != ordered.len() {
        return Err(Error("builtin suite names changed while writing"));
    }
    Ok(())
}
fn write_part(items: &ItemTree, part: &Part, e: &mut Encoder) -> Result<(), Error> {
    match part {
        Part::Modules(rows) => write_rows(items.modules.values(), rows, e),
        Part::Functions(rows) => write_rows(items.functions.values(), rows, e),
        Part::Structs(rows) => write_rows(items.structs.values(), rows, e),
        Part::Traits(rows) => write_rows(items.traits.values(), rows, e),
        Part::Impls(rows) => write_rows(items.impls.values(), rows, e),
        Part::Consts(rows) => write_rows(items.consts.values(), rows, e),
        Part::TypeAliases(rows) => write_rows(items.type_aliases.values(), rows, e),
        Part::Scopes(rows) => write_rows(items.def_map.scopes.iter().map(Arc::as_ref), rows, e),
        Part::Macros => {
            write_rows(items.macros.values(), &(0..items.macros.len()), e)?;
            write_rows(
                items.macro_scopes.values(),
                &(0..items.macro_scopes.len()),
                e,
            )
        }
        Part::Uses => items.uses.encode(e),
        Part::Assoc => items.assoc.encode(e),
        Part::Tables => write_tables(items, e),
    }
}
fn write_tables(items: &ItemTree, e: &mut Encoder) -> Result<(), Error> {
    items.crates.encode(e)?;
    macro_rules! encode {($($field:ident),*)=>{$(items.$field.encode(e)?;)*};}
    tables!(encode);
    let mut files: Vec<_> = items.files.keys().copied().collect();
    files.sort_by_key(|id| id.0);
    files.encode(e)?;
    items.def_map.prelude.encode(e)?;
    items.def_map.std_prelude.encode(e)?;
    items.def_map.prelude_2018.encode(e)?;
    items.def_map.std_prelude_2018.encode(e)?;
    items.def_map.prelude_2021.encode(e)?;
    items.def_map.std_prelude_2021.encode(e)?;
    if !items.def_map.failed_imports.is_empty() {
        return Err(Error("builtin suite has failed imports"));
    }
    items.builtin_ordinals.is_some().encode(e)?;
    if let Some(ordinals) = &items.builtin_ordinals {
        for (count, repeated) in ordinals.counts.iter().zip(&ordinals.repeated) {
            count.encode(e)?;
            repeated.encode(e)?;
        }
    }
    Ok(())
}

/// Restores trusted compiler libraries into an empty database with exact prefix IDs.
/// Only call after the enclosing artifact's compiler identity has been verified.
pub fn read_builtin_suite(d: &mut Decoder<'_>) -> Result<(SourceDb, ItemTree), Error> {
    let sources = read_builtin_sources(d)?;
    let rows = (0..sources.parts())
        .map(|part| sources.read_part(part))
        .collect::<Result<_, _>>()?;
    sources.assemble(rows)
}

/// Source coordinates, names and item counts shared by the suite's readers,
/// with the records that each part still has to decode.
pub struct BuiltinSources<'a> {
    counts: [usize; 11],
    db: SourceDb,
    indices: Arc<[CrateIndices]>,
    ids: IdMap,
    budget: AllocationBudget,
    symbols: Arc<[Symbol]>,
    parts: Vec<(Part, &'a [u8])>,
}

/// Reads everything in front of the suite's item records, and where each part
/// of those records is.
pub fn read_builtin_sources<'a>(d: &mut Decoder<'a>) -> Result<BuiltinSources<'a>, Error> {
    if String::decode(d)? != MAGIC {
        return Err(Error("invalid builtin HIR suite magic"));
    }
    let mut counts = [0; 11];
    for count in &mut counts {
        *count = d.length()?;
    }
    if counts[0] != 4 {
        return Err(Error("invalid builtin crate count"));
    }
    d.ids = IdMap::builtin_identity(&counts);
    let mut db = SourceDb::empty();
    for raw in 0..counts[10] {
        let path = Decode::decode(d)?;
        let text: std::sync::Arc<str> = Decode::decode(d)?;
        let edition = Decode::decode(d)?;
        let base = u32::decode(d)?;
        let origin = Option::<FileId>::decode(d)?;
        if origin.is_some_and(|id| id.0 as usize >= counts[10]) {
            return Err(Error("invalid builtin source origin"));
        }
        let end = base
            .checked_add(
                u32::try_from(text.len()).map_err(|_| Error("builtin source is too large"))?,
            )
            .ok_or(Error("builtin source coordinate overflow"))?;
        let id = db.add_metadata_source(path, text, edition);
        if id.0 as usize != raw {
            return Err(Error("builtin file order mismatch"));
        }
        db.set_metadata_origin(id, base, origin);
        if base != 0 {
            d.ids.add_source_range(id.0, base, end);
        }
    }
    let indices = (0..counts[0])
        .map(|_| CrateIndices::decode_runs(&counts[1..], d))
        .collect::<Result<_, _>>()?;
    let symbols = Vec::<Symbol>::decode(d)?.into();
    let parts = Part::all(&counts)
        .into_iter()
        .map(|part| Ok((part, d.blob()?)))
        .collect::<Result<_, Error>>()?;
    Ok(BuiltinSources {
        counts,
        db: SourceDb::with_files(db.all_files()),
        indices,
        ids: d.ids.clone(),
        budget: d.share_allocation_budget(),
        symbols,
        parts,
    })
}

impl BuiltinSources<'_> {
    /// The database that [`Self::assemble`] returns.
    pub fn db(&self) -> &SourceDb {
        &self.db
    }

    /// Where the rows of another crate start once these are assembled.
    pub fn layout(&self) -> ItemArchiveLayout {
        ItemArchiveLayout::from_counts(self.counts[0], std::array::from_fn(|i| self.counts[i + 1]))
    }

    /// The rows that each crate owns, in crate order.
    pub fn indices(&self) -> &Arc<[CrateIndices]> {
        &self.indices
    }

    /// How many parts the item records have. They decode in any order.
    pub fn parts(&self) -> usize {
        self.parts.len()
    }

    /// Decodes one part of the item records.
    pub fn read_part(&self, part: usize) -> Result<BuiltinRows, Error> {
        let (part, bytes) = &self.parts[part];
        let mut d =
            Decoder::with_ids(bytes, self.ids.clone()).with_allocation_budget(self.budget.clone());
        d.trusted_builtin_suite = true;
        d.symbols = Some(SymbolTable::Complete(self.symbols.clone()));
        let rows = match part {
            Part::Modules(rows) => Rows::Modules(d.records(rows.len())?),
            Part::Functions(rows) => Rows::Functions(d.records(rows.len())?),
            Part::Structs(rows) => Rows::Structs(d.records(rows.len())?),
            Part::Traits(rows) => Rows::Traits(d.records(rows.len())?),
            Part::Impls(rows) => Rows::Impls(d.records(rows.len())?),
            Part::Consts(rows) => Rows::Consts(d.records(rows.len())?),
            Part::TypeAliases(rows) => Rows::TypeAliases(d.records(rows.len())?),
            Part::Scopes(rows) => {
                let scopes = d.records::<Scope>(rows.len())?;
                Rows::Scopes(scopes.into_iter().map(Arc::new).collect())
            }
            Part::Macros => Rows::Macros(
                read_arena(self.counts[8], &mut d)?,
                read_arena(self.counts[9], &mut d)?,
            ),
            Part::Uses => Rows::Uses(Decode::decode(&mut d)?),
            Part::Assoc => Rows::Assoc(Decode::decode(&mut d)?),
            Part::Tables => Rows::Tables(Box::new(read_tables(&self.counts, &self.db, &mut d)?)),
        };
        d.finish()?;
        Ok(BuiltinRows(rows))
    }

    /// Joins the rows of every part, given in part order.
    pub fn assemble(self, rows: Vec<BuiltinRows>) -> Result<(SourceDb, ItemTree), Error> {
        if rows.len() != self.parts.len() {
            return Err(Error("incomplete builtin suite"));
        }
        let mut items = ItemTree::default();
        for BuiltinRows(rows) in rows {
            match rows {
                // The first part, which the others then fill.
                Rows::Tables(tables) => items = *tables,
                Rows::Macros(macros, scopes) => {
                    items.macros = macros;
                    items.macro_scopes = scopes;
                }
                Rows::Uses(uses) => items.uses = uses,
                Rows::Assoc(assoc) => items.assoc = assoc,
                Rows::Modules(rows) => items.modules.append(rows),
                Rows::Functions(rows) => items.functions.append(rows),
                Rows::Structs(rows) => items.structs.append(rows),
                Rows::Traits(rows) => items.traits.append(rows),
                Rows::Impls(rows) => items.impls.append(rows),
                Rows::Consts(rows) => items.consts.append(rows),
                Rows::TypeAliases(rows) => items.type_aliases.append(rows),
                Rows::Scopes(rows) => items.def_map.scopes.extend(rows),
            }
        }
        items.module_children = items
            .modules
            .values()
            .filter_map(|module| Some((module.parent?, module.name)))
            .collect();
        items.uses.freeze();
        roles(&items)?;
        items.core = items.counts();
        items.artifact_builtins = true;
        crate::library::note_library(&items);
        macro_rules! freeze {($($field:ident),*)=>{$(items.$field.freeze();)*};}
        freeze!(
            modules,
            functions,
            structs,
            traits,
            impls,
            consts,
            type_aliases,
            macros,
            macro_scopes
        );
        Ok((self.db, items))
    }
}
fn read_tables(
    counts: &[usize; 11],
    db: &SourceDb,
    d: &mut Decoder<'_>,
) -> Result<ItemTree, Error> {
    let mut items = ItemTree::default();
    items.crates = Decode::decode(d)?;
    if items.crates.len() != counts[0] {
        return Err(Error("builtin crate count mismatch"));
    }
    macro_rules! decode {($($field:ident),*)=>{$(items.$field=Decode::decode(d)?;)*};}
    tables!(decode);
    let files = Vec::<FileId>::decode(d)?;
    for id in files {
        if id.0 as usize >= db.files().count() {
            return Err(Error("invalid builtin source file"));
        }
        if items.insert_file(id, db.shared(id)).is_some() {
            return Err(Error("duplicate builtin source"));
        }
    }
    items.def_map.prelude = Decode::decode(d)?;
    items.def_map.std_prelude = Decode::decode(d)?;
    items.def_map.prelude_2018 = Decode::decode(d)?;
    items.def_map.std_prelude_2018 = Decode::decode(d)?;
    items.def_map.prelude_2021 = Decode::decode(d)?;
    items.def_map.std_prelude_2021 = Decode::decode(d)?;
    if bool::decode(d)? {
        let mut ordinals = crate::BuiltinOrdinals::default();
        for (count, repeated) in ordinals.counts.iter_mut().zip(&mut ordinals.repeated) {
            *count = Decode::decode(d)?;
            *repeated = Decode::decode(d)?;
        }
        if ordinals.counts != [counts[3], counts[4], counts[2], counts[6]].map(|n| n as u32) {
            return Err(Error("builtin ordinal count mismatch"));
        }
        items.builtin_ordinals = Some(Arc::new(ordinals));
    }
    Ok(items)
}
