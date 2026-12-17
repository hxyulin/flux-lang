//! Names and hashes the items of a checked crate, for an executable to compare
//! them with those of its last build. See [`flux_hir::flib::CrateRows`].

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use flux_hir::flib::{
    CrateIndices, CrateRows, Encode, Encoder, Error, HIDDEN, IdKind, IdMap, ItemNames, Positions,
    ROW_KINDS, Row, RowParts, SourceLines,
};
use flux_hir::{CrateId, ItemTree};
use flux_ty::{ClosureOwner, Ty, TyKind};

use crate::flib::digest;
use crate::semantic::{CheckedCrate, evaluates_location};

/// How many rows a thread takes at once.
const CHUNK: usize = 128;

fn short(digest: [u8; 32]) -> u64 {
    // Zero stands for no name.
    u64::from_le_bytes(digest[..8].try_into().expect("a digest has 32 bytes")).max(1)
}

/// Runs `work` for every index below `count` on the threads this job may use,
/// and returns the results in order.
pub(crate) fn parallel<T: Send>(count: usize, work: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let workers = flux_hir::workers::limit().get();
    let jobs = count.div_ceil(CHUNK);
    let (own, helpers) = flux_hir::workers::share(jobs, workers, 2, |next, _| {
        let mut made = Vec::new();
        while let Some(job) = next() {
            let rows = job * CHUNK..count.min((job + 1) * CHUNK);
            made.push((job, rows.map(&work).collect::<Vec<T>>()));
        }
        made
    });
    let helpers = (helpers.into_iter())
        .flat_map(|made| made.unwrap_or_else(|panic| std::panic::resume_unwind(panic)));
    let mut made: Vec<_> = own.into_iter().chain(helpers).collect();
    made.sort_unstable_by_key(|(job, _)| *job);
    made.into_iter().flat_map(|(_, rows)| rows).collect()
}

fn rows_of(indices: &CrateIndices, kind: IdKind) -> &[u32] {
    match kind {
        IdKind::Function => &indices.functions,
        IdKind::Struct => &indices.structs,
        IdKind::Trait => &indices.traits,
        IdKind::Impl => &indices.impls,
        IdKind::Const => &indices.consts,
        _ => unreachable!("only items that code refers to have rows"),
    }
}

/// The first number of each kind of item after the built-in crates'.
pub(crate) fn first_rows(items: &ItemTree) -> [u32; 4] {
    ROW_KINDS.map(|kind| first_row(items, kind))
}

fn first_row(items: &ItemTree, kind: IdKind) -> u32 {
    match kind {
        IdKind::Function => items.core.functions,
        IdKind::Struct => items.core.structs,
        IdKind::Trait => items.core.traits,
        IdKind::Impl => items.core.impls,
        IdKind::Const => items.core.consts,
        _ => unreachable!("only items that code refers to have rows"),
    }
}

/// Names the crate's own items by `identity`, their path, and their order
/// among those with the same path.
fn own_names(
    items: &ItemTree,
    kind: IdKind,
    rows: &[u32],
    identity: &[u8; 32],
) -> Result<Vec<u64>, String> {
    let paths = parallel(rows.len(), |row| {
        let path = flux_ty::definition_path(items, kind, rows[row])?;
        let mut key = Vec::with_capacity(33 + path.len());
        key.extend_from_slice(identity);
        key.push(kind as u8);
        key.extend_from_slice(path.as_bytes());
        Ok::<_, &'static str>(short(digest(&key)))
    });
    let mut seen = HashMap::<u64, u32>::new();
    (rows.iter().zip(paths))
        .map(|(&raw, path)| {
            let path = path.map_err(str::to_owned)?;
            // Inherent blocks with one header are parts of the same thing.
            // Their functions have names and rows of their own.
            if kind == IdKind::Impl
                && items.impls[flux_hir::ImplId::from_raw(raw)]
                    .trait_ref
                    .is_none()
            {
                return Ok(path);
            }
            let count = seen.entry(path).or_default();
            *count += 1;
            Ok(match *count {
                1 => path,
                count => {
                    let mut key = path.to_le_bytes().to_vec();
                    key.extend_from_slice(&count.to_le_bytes());
                    short(digest(&key))
                }
            })
        })
        .collect()
}

/// Names and hashes the items of `checked`. `identities` names the crates it
/// was built with in a way that edits keep.
///
/// # Errors
/// Returns a message if the crate refers to a crate without rows or identity.
/// Executables that use such a library cannot compare it.
pub(crate) fn collect(
    checked: &CheckedCrate<'_>,
    indices: &CrateIndices,
    mut ids: IdMap,
    identities: &[(CrateId, [u8; 32])],
) -> Result<CrateRows, String> {
    let CheckedCrate {
        items,
        krate,
        dependencies,
        ..
    } = *checked;
    let identity = |krate: CrateId| identities.iter().find(|(id, _)| *id == krate);
    let (_, own) = identity(krate).ok_or("crate without a stable identity")?;
    let mut names = ItemNames::default();
    let built_in = built_in_crates(items);
    names.start(IdKind::Crate, built_in);
    for (id, identity) in identities {
        if id.0 >= built_in {
            names.insert(IdKind::Crate, id.0, short(*identity));
        }
    }
    let mut own_rows = Vec::new();
    for kind in ROW_KINDS.into_iter().chain([IdKind::Impl]) {
        names.start(kind, first_row(items, kind));
        for dependency in dependencies {
            let Some(rows) = (dependency.rows.as_ref()).filter(|_| kind != IdKind::Impl) else {
                continue;
            };
            for (&raw, name) in rows_of(&dependency.indices, kind)
                .iter()
                .zip(rows.names(kind))
            {
                names.insert(kind, raw, name);
            }
        }
        let rows = rows_of(indices, kind);
        let named = own_names(items, kind, rows, own)?;
        for (&raw, &name) in rows.iter().zip(&named) {
            names.insert(kind, raw, name);
        }
        own_rows.push(named);
    }
    ids.use_names(Arc::new(names));
    // Lowering reads no modules or files, nor all of the crate's data.
    ids.hide(indices, &[IdKind::Module, IdKind::File]);
    let hashes = Hashes::new(checked, indices, ids);
    let impl_names = own_rows.pop().expect("the last names are the blocks'");
    let mut special = Vec::new();
    let mut tables: [Vec<Row>; 4] = Default::default();
    for ((table, kind), names) in tables.iter_mut().zip(ROW_KINDS).zip(own_rows) {
        let rows = rows_of(indices, kind);
        let digests = parallel(rows.len(), |row| hashes.item(kind, rows[row]));
        for (((row, &raw), name), digest) in rows.iter().enumerate().zip(names).zip(digests) {
            let digest = digest.map_err(|e| e.to_string())?;
            if is_special(items, kind, raw) {
                special.push((name, digest));
            }
            table.push((name, marked(indices, kind, row, digest)));
        }
    }
    let impls = parallel(indices.impls.len(), |row| {
        let raw = indices.impls[row];
        let block = &items.impls[flux_hir::ImplId::from_raw(raw)];
        (block.trait_ref.is_some()).then(|| {
            let digest = marked(indices, IdKind::Impl, row, hashes.trait_impl(raw)?);
            Ok::<_, Error>((digest, hashes.mentions(raw)?))
        })
    });
    let impls = (impls.into_iter().zip(impl_names))
        .filter_map(|(row, name)| {
            let row = row?.map(|(digest, mentions)| ((name, digest), mentions));
            Some(row.map_err(|e| e.to_string()))
        })
        .collect::<Result<_, String>>()?;
    let bodies = parallel(indices.functions.len(), |row| {
        hashes.code(indices.functions[row])
    });
    let bodies = (bodies.into_iter())
        .collect::<Result<Vec<u64>, Error>>()
        .map_err(|e| e.to_string())?;
    let rest = hashes.rest(&special).map_err(|e| e.to_string())?;
    let code = hashes.sources(bodies).map_err(|e| e.to_string())?;
    let others = identities.iter().filter(|(id, _)| *id != krate);
    let crates = std::iter::once(own).chain(others.map(|(_, identity)| identity));
    Ok(CrateRows::new(&RowParts {
        rest,
        code,
        tables,
        impls,
        crates: crates.map(|identity| short(*identity)).collect(),
    }))
}

/// The hash of the crate's item at `row`, marked if no dependent can reach it.
fn marked(indices: &CrateIndices, kind: IdKind, row: usize, digest: u64) -> u64 {
    let hidden = &indices.hidden[kind as usize - 1];
    (digest & !HIDDEN) | u64::from(hidden.binary_search(&(row as u32)).is_ok())
}

/// The rows of each crate of a whole program after the built-in ones, in crate
/// order. `own_indices` and `ids` are those of the executable's crate.
///
/// # Errors
/// Returns a message if some crate has no rows, or the items of the crates do
/// not follow each other in crate order.
pub(crate) fn of_program(
    checked: &CheckedCrate<'_>,
    own_indices: &CrateIndices,
    ids: IdMap,
    identities: &[(CrateId, [u8; 32])],
) -> Result<Vec<CrateRows>, String> {
    let items = checked.items;
    let mut next = first_rows(items);
    let mut follows = |indices: &CrateIndices| {
        (ROW_KINDS.into_iter().zip(&mut next)).all(|(kind, next)| {
            let rows = rows_of(indices, kind);
            let start = std::mem::replace(next, *next + rows.len() as u32);
            rows.iter().copied().eq(start..*next)
        })
    };
    let mut all = Vec::new();
    for dependency in checked.dependencies {
        let root = items.crates[dependency.krate.0 as usize].root;
        if root.into_raw() < items.core.modules {
            continue;
        }
        // The crate that stands for a procedural macro has no items.
        let empty = || {
            let kinds = ROW_KINDS.into_iter().chain([IdKind::Impl]);
            let mut lists = kinds.map(|kind| rows_of(&dependency.indices, kind));
            (lists.all(<[u32]>::is_empty)).then(|| {
                CrateRows::new(&RowParts {
                    rest: dependency.hash,
                    code: dependency.content,
                    ..RowParts::default()
                })
            })
        };
        let rows = (dependency.rows.clone().or_else(empty)).ok_or_else(|| {
            let name = items.crates[dependency.krate.0 as usize].name;
            format!("{name} has none")
        })?;
        if !follows(&dependency.indices) {
            return Err("crates out of order".into());
        }
        all.push(rows);
    }
    if all.len() + 1 != items.crates.len() - built_in_crates(items) as usize
        || !follows(own_indices)
    {
        return Err("crate that is no dependency".into());
    }
    all.push(collect(checked, own_indices, ids, identities)?);
    Ok(all)
}

fn built_in_crates(items: &ItemTree) -> u32 {
    (items.crates.iter())
        .take_while(|data| data.root.into_raw() < items.core.modules)
        .count() as u32
}

/// Whether the linker or the compiler can find an item that no code names.
fn is_special(items: &ItemTree, kind: IdKind, raw: u32) -> bool {
    match kind {
        IdKind::Function => {
            let function = &items.functions[flux_hir::FunctionId::from_raw(raw)];
            function.is_extern || function.link_name.is_some() || function.link_section.is_some()
        }
        IdKind::Const => {
            let konst = &items.consts[flux_hir::ConstId::from_raw(raw)];
            konst.used
                || konst.extern_symbol.is_some()
                || konst.export_symbol.is_some()
                || konst.link_section.is_some()
        }
        IdKind::Trait => items.traits[flux_hir::TraitId::from_raw(raw)]
            .lang
            .is_some(),
        _ => false,
    }
}

pub(crate) struct Hashes<'a> {
    checked: &'a CheckedCrate<'a>,
    indices: &'a CrateIndices,
    ids: IdMap,
    inferred: flux_ty::InferredTypes,
    closures: flux_mir::flib::OwnedClosures<'a>,
    coroutines: HashSet<ClosureOwner>,
    lines: Arc<SourceLines>,
}

impl<'a> Hashes<'a> {
    pub(crate) fn new(
        checked: &'a CheckedCrate<'a>,
        indices: &'a CrateIndices,
        ids: IdMap,
    ) -> Self {
        let encoder = Encoder::with_ids(ids);
        let coroutines = flux_mir::coroutine_owners(checked.items, checked.mir, |owner| {
            let (kind, raw) = match owner {
                ClosureOwner::Function(f) => (IdKind::Function, f.into_raw()),
                ClosureOwner::Const(c) => (IdKind::Const, c.into_raw()),
            };
            encoder.ids.contains_owned(kind, raw)
        });
        Self {
            checked,
            indices,
            inferred: checked.sigs.inferred_types(&encoder),
            closures: checked.mir.owned_closures(&encoder),
            coroutines: coroutines.into_iter().collect(),
            lines: Arc::new(SourceLines::new(checked.items, &indices.files)),
            ids: encoder.ids,
        }
    }

    fn hash(
        &self,
        encode: impl FnOnce(&mut Encoder) -> Result<(), Error>,
    ) -> Result<[u8; 32], Error> {
        let mut e = Encoder::with_ids(self.ids.clone());
        e.positions = Positions::Omitted;
        encode(&mut e)?;
        Ok(digest(&e.into_bytes()))
    }

    /// Writes what compiled code that uses an item reads of it. This includes
    /// the code that constant evaluation and the layout of a coroutine need.
    fn write_item(&self, kind: IdKind, raw: u32, e: &mut Encoder) -> Result<(), Error> {
        let CheckedCrate {
            items, sigs, mir, ..
        } = *self.checked;
        let positions = |file| {
            move |body: &flux_mir::Body| match evaluates_location(items, body) {
                true => Positions::Lines(self.lines.clone(), file),
                false => Positions::Omitted,
            }
        };
        sigs.encode_item(kind, raw, &self.inferred, e)?;
        match kind {
            IdKind::Function => {
                let id = flux_hir::FunctionId::from_raw(raw);
                let function = &items.functions[id];
                function.encode(e)?;
                self.owner(function.owner, e)?;
                let owner = ClosureOwner::Function(id);
                let evaluated = function.is_const || self.coroutines.contains(&owner);
                let file = function.loc.file;
                if evaluated {
                    mir.encode_function(id, positions(file), e)?;
                }
                if evaluated || function.is_async || !function.opaques.is_empty() {
                    mir.encode_closures(owner, &self.closures, positions(file), e)?;
                }
                // A call through a pointer gives the definition as its
                // location.
                if function.track_caller && function.is_const {
                    e.positions = Positions::Lines(self.lines.clone(), file);
                    function.def_range.encode(e)?;
                }
                Ok(())
            }
            IdKind::Const => {
                let id = flux_hir::ConstId::from_raw(raw);
                let konst = &items.consts[id];
                konst.encode(e)?;
                self.owner(konst.owner, e)?;
                let file = konst.loc.file;
                mir.encode_constant((items, sigs), id, positions(file), e)?;
                let owner = ClosureOwner::Const(id);
                mir.encode_closures(owner, &self.closures, positions(file), e)
            }
            IdKind::Struct => {
                let id = flux_hir::StructId::from_raw(raw);
                items.structs[id].encode(e)?;
                mir.discriminants.get(id).encode(e)
            }
            _ => items.traits[flux_hir::TraitId::from_raw(raw)].encode(e),
        }
    }

    fn item(&self, kind: IdKind, raw: u32) -> Result<u64, Error> {
        Ok(short(self.hash(|e| self.write_item(kind, raw, e))?))
    }

    /// The items that a row names, without the private items of an inherent
    /// block.
    pub(crate) fn references(&self, kind: IdKind, raw: u32) -> Result<Vec<(IdKind, u32)>, Error> {
        let items = self.checked.items;
        Encoder::references(self.ids.clone(), |e| match kind {
            IdKind::Module => items.modules[flux_hir::ModuleId::from_raw(raw)].encode(e),
            IdKind::TypeAlias => items.type_aliases[flux_hir::TypeAliasId::from_raw(raw)].encode(e),
            IdKind::Macro => items.macros[flux_hir::MacroId::from_raw(raw)].encode(e),
            IdKind::MacroScope => {
                items.macro_scopes[flux_hir::MacroScopeId::from_raw(raw)].encode(e)
            }
            IdKind::Impl => {
                let block = &items.impls[flux_hir::ImplId::from_raw(raw)];
                (self.checked.sigs).encode_item(kind, raw, &self.inferred, e)?;
                match block.trait_ref {
                    Some(_) => block.encode(e),
                    None => flux_hir::Impl {
                        functions: Vec::new(),
                        consts: Vec::new(),
                        ..block.clone()
                    }
                    .encode(e),
                }
            }
            _ => self.write_item(kind, raw, e),
        })
    }

    /// Writes the inherent block that an item is in. It has no row of its own,
    /// because an item that joins it does not change the others.
    fn owner(&self, owner: Option<flux_hir::Owner>, e: &mut Encoder) -> Result<(), Error> {
        let Some(id) = owner.and_then(flux_hir::Owner::as_impl) else {
            return Ok(());
        };
        let block = &self.checked.items.impls[id];
        if block.trait_ref.is_some() {
            return Ok(());
        }
        (&block.generics, &block.self_ty).encode(e)?;
        let raw = id.into_raw();
        (self.checked.sigs).encode_item(IdKind::Impl, raw, &self.inferred, e)
    }

    fn trait_impl(&self, raw: u32) -> Result<u64, Error> {
        let digest = self.hash(|e| {
            self.checked.items.impls[flux_hir::ImplId::from_raw(raw)].encode(e)?;
            (self.checked.sigs).encode_item(IdKind::Impl, raw, &self.inferred, e)
        })?;
        Ok(short(digest))
    }

    /// The names of the crate's own types and traits that the trait and the
    /// type of an `impl` block are made from. A type that a projection names
    /// does not count: the block is for the type that the projection gives.
    fn mentions(&self, raw: u32) -> Result<Vec<u64>, Error> {
        let sigs = self.checked.sigs;
        let id = flux_hir::ImplId::from_raw(raw);
        let mut found = std::collections::BTreeSet::new();
        let mut pending: Vec<Ty> = sigs.impls.get(id).copied().into_iter().collect();
        if let Some(bound) = sigs.impl_traits.get(id) {
            found.insert((IdKind::Trait, bound.trait_.into_raw()));
            pending.extend(bound.args);
        }
        while let Some(ty) = pending.pop() {
            match ty.kind() {
                TyKind::Alias(_) | TyKind::Opaque(_) => continue,
                TyKind::Adt(adt, _) => {
                    found.insert((IdKind::Struct, adt.strukt.into_raw()));
                }
                TyKind::Dynamic(object) => {
                    found.insert((IdKind::Trait, object.trait_.into_raw()));
                }
                _ => {}
            }
            pending.extend(ty.children());
        }
        (found.into_iter())
            .filter(|&(kind, raw)| self.ids.contains_owned(kind, raw))
            .map(|(kind, raw)| self.ids.item_name(kind, raw))
            .collect()
    }

    /// Hashes the code of a function and of its closures, with positions.
    fn code(&self, raw: u32) -> Result<u64, Error> {
        let id = flux_hir::FunctionId::from_raw(raw);
        let mir = self.checked.mir;
        let digest = self.hash(|e| {
            mir.encode_function(id, |_| Positions::Ranges, e)?;
            let owner = ClosureOwner::Function(id);
            mir.encode_closures(owner, &self.closures, |_| Positions::Ranges, e)
        })?;
        Ok(short(digest))
    }

    /// Hashes the crate's sources and the hashes of its functions' code.
    fn sources(&self, bodies: Vec<u64>) -> Result<[u8; 32], Error> {
        let items = self.checked.items;
        self.hash(|e| {
            for &file in &self.indices.files {
                let source = (items.files.get(&flux_hir::FileId(file)))
                    .ok_or(Error::new("missing crate source"))?;
                if source.expansion_of.is_none() {
                    source.path.encode(e)?;
                    digest(source.text().as_bytes()).as_slice().encode(e)?;
                }
            }
            bodies.iter().for_each(|body| e.write(&body.to_le_bytes()));
            Ok(())
        })
    }

    /// Hashes what belongs to no item, and the items that are special.
    fn rest(&self, special: &[Row]) -> Result<[u8; 32], Error> {
        let CheckedCrate {
            items, mir, krate, ..
        } = *self.checked;
        self.hash(|e| {
            crate::flib::compiler_identity()
                .map_err(|_| Error::new("unknown compiler"))?
                .as_slice()
                .encode(e)?;
            items.crates[krate.0 as usize].encode(e)?;
            mir.panic_strategy.encode(e)?;
            let assembly: Vec<&String> = (items.global_assembly.iter())
                .filter(|(owner, _)| *owner == krate)
                .map(|(_, text)| text)
                .collect();
            assembly.encode(e)?;
            special.len().encode(e)?;
            special.iter().try_for_each(|row| row.encode(e))
        })
    }
}
