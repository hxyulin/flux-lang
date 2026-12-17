//! Export and append one crate's semantic item records.
use super::{CrateIndices, Decode, Decoder, Encode, Encoder, Error, IdKind};
use crate::{CrateId, FileId, ItemTree, SourceDb, SourceFile};
use flux_arena::Idx;
use rustc_hash::FxHashMap;
use std::sync::Arc;

fn read_counts(d: &mut Decoder<'_>) -> Result<[usize; 10], Error> {
    let mut counts = [0; 10];
    for count in &mut counts {
        *count = d.length()?;
    }
    Ok(counts)
}

/// Reads the positions of each table's hidden rows.
fn read_hidden(d: &mut Decoder<'_>, counts: &[usize; 10]) -> Result<[Vec<u32>; 10], Error> {
    let mut hidden: [Vec<u32>; 10] = Default::default();
    for (hidden, &count) in hidden.iter_mut().zip(counts) {
        *hidden = Decode::decode(d)?;
        let ascending = hidden.windows(2).all(|pair| pair[0] < pair[1]);
        if !ascending || hidden.last().is_some_and(|&last| last as usize >= count) {
            return Err(Error("invalid hidden item positions"));
        }
    }
    Ok(hidden)
}

/// The [`CrateIndices::hidden`] rows of an item section.
///
/// # Errors
/// Returns an error if the section does not start with valid tables.
pub fn hidden_rows(bytes: &[u8]) -> Result<[Vec<u32>; 10], Error> {
    let mut d = Decoder::new(bytes);
    let counts = read_counts(&mut d)?;
    read_hidden(&mut d, &counts)
}

/// A diagnostic source whose path and text still have to be checked and copied.
struct Source<'a> {
    path: &'a [u8],
    text: &'a [u8],
    edition: flux_syntax::Edition,
    included: bool,
    expansion: Option<u32>,
}

impl<'a> Source<'a> {
    fn read(d: &mut Decoder<'a>) -> Result<Self, Error> {
        Ok(Self {
            path: d.blob()?,
            text: d.blob()?,
            edition: Decode::decode(d)?,
            included: Decode::decode(d)?,
            expansion: Decode::decode(d)?,
        })
    }

    fn path(&self) -> Result<&'a std::path::Path, Error> {
        utf8(self.path).map(std::path::Path::new)
    }

    fn text(&self) -> Result<Arc<str>, Error> {
        utf8(self.text).map(Arc::from)
    }
}

fn utf8(bytes: &[u8]) -> Result<&str, Error> {
    std::str::from_utf8(bytes).map_err(|_| Error("invalid metadata utf-8"))
}

/// Reads a physical source from the diagnostic file table without decoding
/// declarations. The caller must authenticate the enclosing archive first.
pub fn archived_source(bytes: &[u8], path: &std::path::Path) -> Option<Arc<str>> {
    let mut d = Decoder::new(bytes);
    let counts = read_counts(&mut d).ok()?;
    read_hidden(&mut d, &counts).ok()?;
    for _ in 0..counts[9] {
        let source = Source::read(&mut d).ok()?;
        if source.path().ok()? == path && !source.included && source.expansion.is_none() {
            return source.text().ok();
        }
    }
    None
}

/// Writes one crate's names, items, scopes, macro tokens and diagnostic sources.
/// The encoder must map this crate at slot zero and its dependency references.
pub fn write_items(items: &ItemTree, krate: CrateId, e: &mut Encoder) -> Result<(), Error> {
    write_items_with_indices(items, krate, &CrateIndices::collect(items, krate), e)
}

/// Writes items using ownership already collected for this unchanged item tree.
pub fn write_items_with_indices(
    items: &ItemTree,
    krate: CrateId,
    indices: &CrateIndices,
    e: &mut Encoder,
) -> Result<(), Error> {
    e.symbols = Some(Default::default());
    let result = write_item_records(items, krate, indices, e);
    e.symbols = None;
    result
}

/// Writes the position-independent item records and returns their omitted
/// byte ranges in the same order. Only cache keys use this representation.
pub fn write_items_with_omitted_ranges(
    items: &ItemTree,
    krate: CrateId,
    indices: &CrateIndices,
    e: &mut Encoder,
) -> Result<Vec<u8>, Error> {
    let positions = std::mem::replace(&mut e.positions, super::Positions::Omitted);
    e.omitted_ranges = Some(Vec::new());
    let result = write_items_with_indices(items, krate, indices, e);
    let ranges = e.omitted_ranges.take().unwrap_or_default();
    e.positions = positions;
    result.map(|()| ranges)
}

#[test]
fn omitted_ranges_record_moves_without_changing_item_identity() {
    let encode = |source: &str| {
        let (_, _, hir) = crate::lower_text_bare("example.rs", source);
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let krate = hir.items.main_crate();
        let indices = CrateIndices::collect(&hir.items, krate);
        let mut position_independent = Encoder::new();
        position_independent.positions = super::Positions::Omitted;
        write_items_with_indices(&hir.items, krate, &indices, &mut position_independent).unwrap();
        let mut combined = Encoder::new();
        let ranges =
            write_items_with_omitted_ranges(&hir.items, krate, &indices, &mut combined).unwrap();
        let bytes = combined.into_bytes();
        assert_eq!(bytes, position_independent.into_bytes());
        (bytes, ranges)
    };
    let (items, ranges) = encode("fn example() {}");
    let (moved_items, moved_ranges) = encode("\nfn example() {}");
    assert_eq!(items, moved_items);
    assert_ne!(ranges, moved_ranges);
}

fn write_item_records(
    items: &ItemTree,
    krate: CrateId,
    indices: &CrateIndices,
    e: &mut Encoder,
) -> Result<(), Error> {
    for (_, table) in indices.tables() {
        table.len().encode(e)?;
    }
    (indices.hidden.iter()).try_for_each(|hidden| hidden.encode(e))?;
    for &index in &indices.files {
        let file = items
            .files
            .get(&FileId(index))
            .ok_or(Error("missing artifact diagnostic source"))?;
        file.path.encode(e)?;
        if matches!(e.positions, super::Positions::Exact) {
            file.text().encode(e)?;
        }
        file.edition.encode(e)?;
        (file.range_base != 0).encode(e)?;
        file.expansion_of
            .map(|x| e.ids.get(IdKind::File, x.0))
            .transpose()?
            .encode(e)?;
    }
    items
        .crates
        .get(krate.0 as usize)
        .ok_or(Error("invalid crate reference"))?
        .encode(e)?;
    macro_rules! table {
        ($field:ident) => {
            for &index in &indices.$field {
                let id = Idx::from_raw(index);
                e.item(id, &items.$field[id])?;
            }
        };
    }
    table!(modules);
    table!(functions);
    table!(structs);
    table!(traits);
    for &index in &indices.impls {
        let id: crate::ImplId = Idx::from_raw(index);
        let block = &items.impls[id];
        let private = |block: &crate::Impl| {
            let functions = block
                .functions
                .iter()
                .map(|id| (IdKind::Function, id.into_raw()));
            let consts = block.consts.iter().map(|id| (IdKind::Const, id.into_raw()));
            (functions.chain(consts)).any(|(kind, raw)| !e.ids.contains_owned(kind, raw))
        };
        // Dependents do not see the private items of an inherent block.
        if e.ids.hides_private() && block.trait_ref.is_none() && private(block) {
            let mut block = block.clone();
            let ids = &e.ids;
            (block.functions).retain(|id| ids.contains_owned(IdKind::Function, id.into_raw()));
            (block.consts).retain(|id| ids.contains_owned(IdKind::Const, id.into_raw()));
            e.item(id, &block)?;
        } else {
            e.item(id, block)?;
        }
    }
    table!(consts);
    table!(type_aliases);
    table!(macros);
    table!(macro_scopes);
    for &index in &indices.modules {
        let scope = (items.def_map.scopes)
            .get(index as usize)
            .ok_or(Error("missing module scope"))?;
        match e.ids.hides_private() {
            true => visible_names(scope, &e.ids).encode(e)?,
            false => scope.encode(e)?,
        }
    }
    // Only their own crate reads them.
    if !e.ids.hides_private() {
        let uses: Vec<_> = (items.uses.iter())
            .filter(|x| (e.ids).contains_owned(IdKind::Module, x.module.into_raw()))
            .collect();
        uses.encode(e)?;
    }
    let sized: rustc_hash::FxHashMap<_, _> = items
        .sized_dispatch
        .iter()
        .filter(|(id, _)| e.ids.contains_owned(IdKind::Function, id.into_raw()))
        .map(|(&k, v)| (k, v))
        .collect();
    sized.encode(e)?;
    let assoc: rustc_hash::FxHashMap<_, _> = items
        .assoc
        .iter()
        .filter_map(|(&key, values)| {
            let values: Vec<_> = values
                .iter()
                .copied()
                .filter(|v| match v {
                    crate::AssocItem::Function(id) => {
                        e.ids.contains_owned(IdKind::Function, id.into_raw())
                    }
                    crate::AssocItem::Const(id) => {
                        e.ids.contains_owned(IdKind::Const, id.into_raw())
                    }
                })
                .collect();
            (!values.is_empty()).then_some((key, values))
        })
        .collect();
    assoc.encode(e)?;
    let impls: rustc_hash::FxHashMap<_, _> = items
        .trait_impls
        .iter()
        .filter_map(|(&key, values)| {
            let values: Vec<_> = values
                .iter()
                .copied()
                .filter(|id| e.ids.contains_owned(IdKind::Impl, id.into_raw()))
                .collect();
            (!values.is_empty()).then_some((key, values))
        })
        .collect();
    impls.encode(e)?;
    let ctors: rustc_hash::FxHashMap<_, _> = items
        .ctor_fns
        .iter()
        .filter(|(_, id)| e.ids.contains_owned(IdKind::Function, id.into_raw()))
        .map(|(&k, &v)| (k, v))
        .collect();
    ctors.encode(e)?;
    let defaults: rustc_hash::FxHashMap<_, _> = items
        .default_variants
        .iter()
        .filter(|(id, _)| e.ids.contains_owned(IdKind::Struct, id.into_raw()))
        .map(|(&k, &v)| (k, v))
        .collect();
    defaults.encode(e)?;
    let exported: rustc_hash::FxHashMap<_, _> = items
        .exported_macros
        .iter()
        .filter(|((owner, _), _)| *owner == krate)
        .map(|(&k, &v)| (k, v))
        .collect();
    exported.encode(e)?;
    let blocks: rustc_hash::FxHashMap<_, _> = items
        .block_modules
        .iter()
        .filter(|(_, id)| e.ids.contains_owned(IdKind::Module, id.into_raw()))
        .map(|(&k, &v)| (k, v))
        .collect();
    blocks.encode(e)?;
    let constants: rustc_hash::FxHashMap<_, _> = items
        .anon_consts
        .iter()
        .filter(|(_, id)| e.ids.contains_owned(IdKind::Const, id.into_raw()))
        .map(|(&k, &v)| (k, v))
        .collect();
    constants.encode(e)?;
    let native: Vec<crate::NativeLibrary> = items
        .crate_native_libraries
        .iter()
        .filter(|(owner, _)| *owner == krate)
        .map(|(_, library)| *library)
        .collect();
    native.encode(e)?;
    // A whole program lowers this crate again from its MIR, without the
    // object that holds its `global_asm!`.
    let assembly: Vec<&String> = items
        .global_assembly
        .iter()
        .filter(|(owner, _)| *owner == krate)
        .map(|(_, text)| text)
        .collect();
    assembly.encode(e)
}

/// The names of a scope that other crates can use. A public name in a private
/// module can mean an item that nothing else makes visible.
fn visible_names(scope: &crate::def_map::Scope, ids: &super::IdMap) -> crate::def_map::Scope {
    use crate::def_map::{Binding, Def};
    let mut scope = scope.clone();
    let visible = |binding: &Binding| {
        let (kind, raw) = match binding.def {
            Def::Primitive(_) => return binding.vis == crate::Visibility::Public,
            Def::Module(id) => (IdKind::Module, id.into_raw()),
            Def::Struct(id) | Def::Variant(id, _) => (IdKind::Struct, id.into_raw()),
            Def::Trait(id) => (IdKind::Trait, id.into_raw()),
            Def::Function(id) => (IdKind::Function, id.into_raw()),
            Def::Const(id) | Def::Static(id) => (IdKind::Const, id.into_raw()),
            Def::TypeAlias(id) => (IdKind::TypeAlias, id.into_raw()),
            Def::Macro(id) => (IdKind::Macro, id.into_raw()),
        };
        binding.vis == crate::Visibility::Public && !ids.is_hidden(kind, raw)
    };
    for names in [&mut scope.types, &mut scope.values, &mut scope.macros] {
        names.retain(|_, binding| visible(binding));
    }
    scope.anonymous_traits.retain(visible);
    scope
}

/// Appends decoded records. Dependency mappings must already be installed.
/// Returns the loaded crate and its process ownership map for downstream imports.
pub fn read_items(
    items: &mut ItemTree,
    db: &mut SourceDb,
    d: &mut Decoder<'_>,
) -> Result<(CrateId, CrateIndices), Error> {
    ItemArchiveLayout::new(items)
        .prepare(db, d)?
        .decode(d)?
        .append(items, db, &d.ids)
}

/// Coordinates of the next crate to append to a staging item tree.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ItemArchiveLayout {
    crates: usize,
    arenas: [usize; 9],
}

impl ItemArchiveLayout {
    /// `arenas` holds the table lengths in the order of [`super::CrateIndices`].
    pub(super) fn from_counts(crates: usize, arenas: [usize; 9]) -> Self {
        Self { crates, arenas }
    }

    pub fn new(items: &ItemTree) -> Self {
        Self {
            crates: items.crates.len(),
            arenas: [
                items.modules.len(),
                items.functions.len(),
                items.structs.len(),
                items.traits.len(),
                items.impls.len(),
                items.consts.len(),
                items.type_aliases.len(),
                items.macros.len(),
                items.macro_scopes.len(),
            ],
        }
    }

    /// Reserves item identifiers and diagnostic source slots in archive order.
    pub fn prepare<'a>(
        &mut self,
        db: &mut SourceDb,
        d: &mut Decoder<'a>,
    ) -> Result<PreparedItems<'a>, Error> {
        if !d.ids.is_strict() {
            return Err(Error("item loading requires checked reference mappings"));
        }
        let counts = read_counts(d)?;
        let starts = *self;
        let krate = CrateId(u32::try_from(self.crates).map_err(|_| Error("too many crates"))?);
        let next_crate = self.crates.checked_add(1).ok_or(Error("too many crates"))?;
        let mut indices = CrateIndices {
            hidden: read_hidden(d, &counts)?,
            ..CrateIndices::default()
        };
        for (n, table) in [
            &mut indices.modules,
            &mut indices.functions,
            &mut indices.structs,
            &mut indices.traits,
            &mut indices.impls,
            &mut indices.consts,
            &mut indices.type_aliases,
            &mut indices.macros,
            &mut indices.macro_scopes,
        ]
        .into_iter()
        .enumerate()
        {
            let start = self.arenas[n];
            let end = start
                .checked_add(counts[n])
                .filter(|&end| end <= u32::MAX as usize)
                .ok_or(Error("item index overflow"))?;
            *table = (start..end).map(|x| x as u32).collect();
            self.arenas[n] = end;
        }
        self.crates = next_crate;
        let mut sources = Vec::new();
        for _ in 0..counts[9] {
            sources.push(Source::read(d)?);
        }
        // File slots are reserved by appending diagnostic-only records. They cannot
        // become semantic inputs if a later record rejects the artifact.
        let mut bases = Vec::with_capacity(sources.len());
        for source in &sources {
            let file = db.reserve_metadata_source();
            let mut base = 0;
            if source.included {
                base = db.allocate_metadata_include(source.text.len())?;
                let end = base + source.text.len() as u32;
                indices.source_ranges.push((file.0, base, end));
            }
            bases.push(base);
            indices.files.push(file.0);
        }
        indices.add_decode_mapping(&mut d.ids, krate, 0)?;
        Ok(PreparedItems {
            starts,
            krate,
            indices,
            sources: sources.into_iter().zip(bases).collect(),
        })
    }
}

/// An archive with reserved identifiers and sources, ready for independent decoding.
pub struct PreparedItems<'a> {
    starts: ItemArchiveLayout,
    krate: CrateId,
    indices: CrateIndices,
    /// The sources and the coordinates they start at.
    sources: Vec<(Source<'a>, u32)>,
}

impl PreparedItems<'_> {
    pub fn identity(&self) -> (CrateId, &CrateIndices) {
        (self.krate, &self.indices)
    }

    /// Decodes the item records without accessing the staging item tree.
    pub fn decode(self, d: &mut Decoder<'_>) -> Result<DecodedItems, Error> {
        d.symbols = Some(super::SymbolTable::Seen(Vec::new()));
        let result: Result<_, Error> = (|| {
            let file = |(source, base): &(Source<'_>, u32)| {
                let expansion = (source.expansion)
                    .map(|wire| Ok(FileId(d.ids.get(IdKind::File, wire)?)))
                    .transpose()?;
                let path = source.path()?.to_owned();
                let file = SourceFile::from_metadata(
                    path,
                    source.text()?,
                    source.edition,
                    *base,
                    expansion,
                );
                Ok(Arc::new(file))
            };
            let files = self
                .sources
                .iter()
                .map(file)
                .collect::<Result<_, Error>>()?;
            Ok(DecodedItems {
                files,
                data: Decode::decode(d)?,
                modules: d.records(self.indices.modules.len())?,
                functions: d.records(self.indices.functions.len())?,
                structs: d.records(self.indices.structs.len())?,
                traits: d.records(self.indices.traits.len())?,
                impls: d.records(self.indices.impls.len())?,
                consts: d.records(self.indices.consts.len())?,
                aliases: d.records(self.indices.type_aliases.len())?,
                macros: d.records(self.indices.macros.len())?,
                scopes: d.records(self.indices.macro_scopes.len())?,
                def_scopes: d.records(self.indices.modules.len())?,
                uses: Decode::decode(d)?,
                sized: Decode::decode(d)?,
                associated: Decode::decode(d)?,
                trait_impls: Decode::decode(d)?,
                constructors: Decode::decode(d)?,
                defaults: Decode::decode(d)?,
                exported: Decode::decode(d)?,
                blocks: Decode::decode(d)?,
                anonymous: Decode::decode(d)?,
                native: Decode::decode(d)?,
                assembly: Decode::decode(d)?,
                starts: self.starts,
                krate: self.krate,
                indices: self.indices,
            })
        })();
        d.symbols = None;
        result
    }
}

impl DecodedItems {
    /// Checks and appends these records to the staging state that reserved them.
    pub fn append(
        self,
        items: &mut ItemTree,
        db: &mut SourceDb,
        ids: &super::IdMap,
    ) -> Result<(CrateId, CrateIndices), Error> {
        if self.starts != ItemArchiveLayout::new(items) {
            return Err(Error("artifact item allocation order changed"));
        }
        let DecodedItems {
            starts: _,
            krate,
            indices,
            files,
            data,
            modules,
            functions,
            structs,
            traits,
            impls,
            consts,
            aliases,
            macros,
            scopes,
            def_scopes,
            uses,
            sized,
            associated,
            trait_impls,
            constructors,
            defaults,
            exported,
            blocks,
            anonymous,
            native,
            assembly,
        } = self;
        let own_module = |id: crate::ModuleId| ids.contains_owned(IdKind::Module, id.into_raw());
        if !own_module(data.root) {
            return Err(Error("crate root is not owned by artifact"));
        }
        let root_index = indices
            .modules
            .iter()
            .position(|&id| id == data.root.into_raw())
            .ok_or(Error("missing artifact root module"))?;
        let root_module = &modules[root_index];
        if root_index != 0
            || root_module.parent.is_some()
            || root_module.name != data.name
            || !ids.contains_owned(IdKind::File, root_module.file.0)
        {
            return Err(Error("invalid artifact root ownership"));
        }
        for (&index, module) in indices.modules.iter().zip(&modules) {
            if module.krate != krate
                || module
                    .parent
                    .is_some_and(|p| !own_module(p) || p.into_raw() >= index)
            {
                return Err(Error("invalid artifact module ownership"));
            }
        }
        if functions.iter().any(|x| !own_module(x.loc.module))
            || structs.iter().any(|x| !own_module(x.loc.module))
            || traits.iter().any(|x| !own_module(x.loc.module))
            || impls.iter().any(|x| !own_module(x.module))
            || consts.iter().any(|x| !own_module(x.loc.module))
            || aliases.iter().any(|x| !own_module(x.loc.module))
            || macros.iter().any(|x| x.krate != krate)
            || uses.iter().any(|x| !own_module(x.module))
        {
            return Err(Error("item is not owned by artifact"));
        }
        if functions.iter().any(|x| {
            x.intrinsic.is_some()
                || x.inherits_overflow_checks
                || x.do_not_const_check
                || x.const_unstable
                || x.precise_live_drops
        }) || traits.iter().any(|x| x.lang.is_some())
            || consts.iter().any(|x| x.specialization)
        {
            return Err(Error("untrusted artifact contains privileged declarations"));
        }
        let own_function =
            |id: crate::FunctionId| ids.contains_owned(IdKind::Function, id.into_raw());
        let own_const = |id: crate::ConstId| ids.contains_owned(IdKind::Const, id.into_raw());
        let own_struct = |id: crate::StructId| ids.contains_owned(IdKind::Struct, id.into_raw());
        if !sized.is_empty()
            || constructors
                .iter()
                .any(|(&(id, _), &function)| !own_struct(id) || !own_function(function))
            || defaults.keys().any(|&id| !own_struct(id))
            || exported.iter().any(|(&(owner, _), &id)| {
                owner != krate || !ids.contains_owned(IdKind::Macro, id.into_raw())
            })
            || blocks.iter().any(|(&(file, _), &id)| {
                !ids.contains_owned(IdKind::File, file.0) || !own_module(id)
            })
            || anonymous.iter().any(|(&(file, _), &id)| {
                !ids.contains_owned(IdKind::File, file.0) || !own_const(id)
            })
            || associated.iter().any(|((target, _), values)| {
                matches!(target, crate::ImplTarget::Primitive(_))
                    || values.iter().any(|value| match value {
                        crate::AssocItem::Function(id) => !own_function(*id),
                        crate::AssocItem::Const(id) => !own_const(*id),
                    })
            })
            || trait_impls
                .values()
                .flatten()
                .any(|id| !ids.contains_owned(IdKind::Impl, id.into_raw()))
        {
            return Err(Error("artifact index contains nonowned declarations"));
        }
        // Reject all fallible invariants before appending semantic records.
        for (&index, scope) in indices.macro_scopes.iter().zip(&scopes) {
            if scope.parent.is_some_and(|p| p.into_raw() >= index)
                || scope.jump.is_some_and(|p| p.into_raw() >= index)
            {
                return Err(Error("invalid macro scope ancestry"));
            }
        }
        let valid_file =
            |id: FileId| items.files.contains_key(&id) || ids.contains_owned(IdKind::File, id.0);
        if modules.iter().any(|x| !valid_file(x.file)) {
            return Err(Error("invalid module diagnostic file"));
        }
        if functions.iter().any(|x| !valid_file(x.loc.file)) {
            return Err(Error("invalid function diagnostic file"));
        }
        if structs.iter().any(|x| !valid_file(x.loc.file)) {
            return Err(Error("invalid struct diagnostic file"));
        }
        if traits.iter().any(|x| !valid_file(x.loc.file)) {
            return Err(Error("invalid trait diagnostic file"));
        }
        if impls.iter().any(|x| !valid_file(x.file)) {
            return Err(Error("invalid impl diagnostic file"));
        }
        if consts.iter().any(|x| !valid_file(x.loc.file)) {
            return Err(Error("invalid constant diagnostic file"));
        }
        if aliases.iter().any(|x| !valid_file(x.loc.file)) {
            return Err(Error("invalid alias diagnostic file"));
        }
        if macros.iter().any(|x| !valid_file(x.file)) {
            return Err(Error("invalid macro diagnostic file"));
        }
        let mut expansions = rustc_hash::FxHashMap::default();
        for (&index, source) in indices.files.iter().zip(&files) {
            if let Some(origin) = source.expansion_of {
                expansions.insert(FileId(index), origin);
            }
        }
        for &index in &indices.files {
            let mut file = FileId(index);
            let mut seen = std::collections::BTreeSet::new();
            while let Some(parent) = expansions.get(&file).copied().or_else(|| {
                items
                    .files
                    .get(&file)
                    .and_then(|source| source.expansion_of)
            }) {
                if !valid_file(parent) || !seen.insert(file) {
                    return Err(Error("invalid expansion source ancestry"));
                }
                file = parent;
            }
        }
        items.crates.push(data);
        for module in modules {
            items.alloc_module(module);
        }
        items.functions.append(functions);
        items.structs.append(structs);
        items.traits.append(traits);
        items.impls.append(impls);
        items.consts.append(consts);
        items.type_aliases.append(aliases);
        items.macros.append(macros);
        items.macro_scopes.append(scopes);
        items
            .def_map
            .scopes
            .extend(def_scopes.into_iter().map(Arc::new));
        items.uses.extend(uses);
        items.sized_dispatch.extend(sized);
        for (key, values) in associated {
            items.assoc.entry(key).or_default().extend(values);
        }
        for (key, values) in trait_impls {
            items.trait_impls.entry(key).or_default().extend(values);
        }
        items.ctor_fns.extend(constructors);
        items.default_variants.extend(defaults);
        items.exported_macros.extend(exported);
        items.block_modules.extend(blocks);
        items.anon_consts.extend(anonymous);
        items
            .global_assembly
            .extend(assembly.into_iter().map(|text| (krate, text)));
        // Archives include each crate's link requirements; the same library
        // can arrive through several dependencies. Keep the first link order.
        if !native.is_empty() {
            let mut seen: rustc_hash::FxHashSet<_> =
                items.native_libraries.iter().copied().collect();
            for library in native {
                let owned = (krate, library);
                if !items.crate_native_libraries.contains(&owned) {
                    items.crate_native_libraries.push(owned);
                }
                if seen.insert(library) {
                    items.native_libraries.push(library);
                }
            }
        }
        for &index in &indices.traits {
            let id = Idx::from_raw(index);
            for &function in &items.traits[id].functions {
                items
                    .trait_fns
                    .entry(items.functions[function].name)
                    .or_default()
                    .push(id);
            }
            for &constant in &items.traits[id].consts {
                if let Some(name) = items.consts[constant].name {
                    items.trait_fns.entry(name).or_default().push(id);
                }
            }
        }
        for &index in &indices.macro_scopes {
            let id = Idx::from_raw(index);
            items
                .macro_names
                .entry(items.macro_scopes[id].name)
                .or_default()
                .push(id);
        }
        for (&index, source) in indices.files.iter().zip(files) {
            db.set_metadata_source(FileId(index), source.clone());
            items.insert_file(FileId(index), source);
        }
        items
            .artifact_files
            .insert(krate, indices.files.iter().copied().map(FileId).collect());
        if indices.macros.iter().any(|&id| {
            matches!(
                items.macros[Idx::from_raw(id)].kind,
                crate::MacroKind::ProcMacro(_)
            )
        }) {
            db.note_metadata_proc_macros();
        }
        Ok((krate, indices))
    }
}

/// Independently decoded semantic records, awaiting ordered validation and insertion.
pub struct DecodedItems {
    starts: ItemArchiveLayout,
    krate: CrateId,
    indices: CrateIndices,
    files: Vec<Arc<SourceFile>>,
    data: crate::item_tree::CrateData,
    modules: Vec<crate::Module>,
    functions: Vec<crate::Function>,
    structs: Vec<crate::Struct>,
    traits: Vec<crate::Trait>,
    impls: Vec<crate::Impl>,
    consts: Vec<crate::Const>,
    aliases: Vec<crate::TypeAlias>,
    macros: Vec<crate::MacroDef>,
    scopes: Vec<crate::MacroScope>,
    def_scopes: Vec<crate::def_map::Scope>,
    uses: Vec<crate::item_tree::Use>,
    sized: FxHashMap<crate::FunctionId, crate::SizedDispatch>,
    associated: FxHashMap<(crate::ImplTarget, flux_intern::Symbol), Vec<crate::AssocItem>>,
    trait_impls: FxHashMap<crate::TraitId, Vec<crate::ImplId>>,
    constructors: FxHashMap<(crate::StructId, u32), crate::FunctionId>,
    defaults: FxHashMap<crate::StructId, u32>,
    exported: FxHashMap<(CrateId, flux_intern::Symbol), crate::MacroId>,
    blocks: FxHashMap<(FileId, flux_syntax::NodeId), crate::ModuleId>,
    anonymous: FxHashMap<(FileId, flux_syntax::NodeId), crate::ConstId>,
    native: Vec<crate::NativeLibrary>,
    assembly: Vec<String>,
}
