//! Stable runtime type identities shared by evaluation and monomorphization.

use std::sync::{Arc, Mutex, OnceLock};

use flux_hir::flib::{Encode, Encoder, IdKind, IdMap};
use flux_hir::{CrateId, ItemTree};
use rustc_hash::FxHashMap;

use crate::{ClosureId, ClosureOwner, Ty, TyKind};

/// Exact identities supplied by an artifact compilation graph.
pub type CrateHashes = Vec<(CrateId, [u8; 32])>;

#[derive(Debug, Default)]
struct CachedKeys {
    crates: FxHashMap<CrateId, Box<[u8]>>,
    ordinals: [Vec<u32>; 4],
    seen: [FxHashMap<(CrateId, String), u32>; 4],
    keys: FxHashMap<(u8, u32), Box<[u8]>>,
}

impl CachedKeys {
    fn clear(&mut self) {
        self.crates.clear();
        for o in &mut self.ordinals {
            o.clear();
        }
        for s in &mut self.seen {
            s.clear();
        }
        self.keys.clear();
    }

    fn key(
        &mut self,
        items: &ItemTree,
        hashes: &[(CrateId, [u8; 32])],
        kind: IdKind,
        raw: u32,
    ) -> Result<&[u8], &'static str> {
        let slot = DefinitionKeys::slot(kind)?;
        if !self.keys.contains_key(&(slot, raw)) {
            let krate = definition_crate(items, kind, raw)?;
            let ordinal = self.ordinal(items, kind, slot, raw)?;
            if let std::collections::hash_map::Entry::Vacant(entry) = self.crates.entry(krate) {
                let prefix = crate_identity(items, hashes, krate)?;
                entry.insert(prefix.into());
            }
            let prefix = &self.crates[&krate];
            let key = definition_key_after(items, prefix, kind, raw, ordinal as usize)?;
            self.keys.insert((slot, raw), key.into());
        }
        Ok(&self.keys[&(slot, raw)])
    }

    fn ordinal(
        &mut self,
        items: &ItemTree,
        kind: IdKind,
        slot: u8,
        raw: u32,
    ) -> Result<u32, &'static str> {
        let idx = usize::from(slot);
        let target = raw as usize;
        let len = match kind {
            IdKind::Struct => items.structs.len(),
            IdKind::Trait => items.traits.len(),
            IdKind::Function => items.functions.len(),
            IdKind::Const => items.consts.len(),
            _ => return Err("unsupported type definition kind"),
        };
        if target >= len {
            return Err("invalid type definition");
        }
        let ordinals = &mut self.ordinals[idx];
        if target >= ordinals.len() {
            let start = ordinals.len();
            ordinals.resize(len, 0);
            let seen = &mut self.seen[idx];
            for (r, slot) in ordinals.iter_mut().enumerate().take(len).skip(start) {
                let r_u32 = r as u32;
                let krate = definition_crate(items, kind, r_u32)?;
                let path = definition_path(items, kind, r_u32)?;
                let count = seen.entry((krate, path)).or_default();
                *slot = *count;
                *count += 1;
            }
        }
        Ok(ordinals[target])
    }
}

#[derive(Debug, Default)]
struct TypeIdCache {
    by_ty: FxHashMap<Ty, u128>,
    by_id: FxHashMap<u128, Ty>,
    keys: CachedKeys,
}

/// Shared identity cache and the exact crate hashes of a compilation graph.
#[derive(Debug, Clone, Default)]
pub struct TypeIds {
    cache: Arc<Mutex<TypeIdCache>>,
    hashes: Arc<Mutex<CrateHashes>>,
}

impl TypeIds {
    /// Creates an independent identity cache for another compilation graph.
    pub fn fork(&self) -> Self {
        Self {
            cache: Arc::new(Mutex::new(TypeIdCache::default())),
            hashes: Arc::new(Mutex::new(
                self.hashes
                    .lock()
                    .expect("type identity lock poisoned")
                    .clone(),
            )),
        }
    }

    /// Installs crate identities before constant evaluation or code generation.
    pub fn set_crate_hashes(&self, hashes: &[(CrateId, [u8; 32])]) {
        *self.hashes.lock().expect("type identity lock poisoned") = hashes.to_vec();
        let mut cache = self.cache.lock().expect("type identity lock poisoned");
        cache.by_ty.clear();
        cache.by_id.clear();
        cache.keys.clear();
    }

    /// Native closure names can use ordinals. A runtime TypeId can still
    /// observe the original expression number, even inside a generic type.
    pub fn observes_closure(&self, owner: ClosureOwner) -> bool {
        let cache = self.cache.lock().expect("type identity lock poisoned");
        cache.by_ty.keys().any(|&ty| {
            identity_postorder(ty).map_or(true, |parts| {
                parts
                    .iter()
                    .any(|part| matches!(part.kind(), TyKind::Closure(id, _) if id.owner == owner))
            })
        })
    }

    /// Assigns a deterministic ID to an already normalized type.
    /// A fingerprint collision is an internal error rather than an alias.
    pub fn of(&self, items: &ItemTree, canonical_ty: Ty) -> Result<u128, &'static str> {
        let hashes = self.hashes.lock().expect("type identity lock poisoned");
        let mut cache = self.cache.lock().expect("type identity lock poisoned");
        if let Some(&id) = cache.by_ty.get(&canonical_ty) {
            return Ok(id);
        }
        let key = stable_key_with(canonical_ty, |kind, raw| {
            cache
                .keys
                .key(items, &hashes, kind, raw)
                .map(<[u8]>::to_vec)
        })?;
        let digest = flux_hir::flib::digest(&key);
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        let fingerprint = u128::from_le_bytes(bytes);
        if let Some(&existing) = cache.by_id.get(&fingerprint)
            && existing != canonical_ty
        {
            return Err("type identity fingerprint collision");
        }
        cache.by_ty.insert(canonical_ty, fingerprint);
        cache.by_id.insert(fingerprint, canonical_ty);
        Ok(fingerprint)
    }
}

/// Stable definition identity: owning crate, definition path and disambiguator.
/// The ordinal disambiguates repeated names, impl methods and anonymous items.
/// Explicit hashes carry package/source/configuration identity for artifacts.
pub fn definition_key(
    items: &ItemTree,
    hashes: &[(CrateId, [u8; 32])],
    kind: IdKind,
    raw: u32,
) -> Result<Vec<u8>, &'static str> {
    definition_key_inner(items, hashes, kind, raw, None)
}

/// Encodes a definition using a crate-local ordinal computed by the caller.
/// This avoids rescanning arenas when naming every definition in a crate.
pub fn definition_key_with_ordinal(
    items: &ItemTree,
    hashes: &[(CrateId, [u8; 32])],
    kind: IdKind,
    raw: u32,
    ordinal: u32,
) -> Result<Vec<u8>, &'static str> {
    definition_key_inner(items, hashes, kind, raw, Some(ordinal as usize))
}

fn definition_key_inner(
    items: &ItemTree,
    hashes: &[(CrateId, [u8; 32])],
    kind: IdKind,
    raw: u32,
    ordinal: Option<usize>,
) -> Result<Vec<u8>, &'static str> {
    let krate = definition_crate(items, kind, raw)?;
    let ordinal = match ordinal {
        Some(ordinal) => ordinal,
        None => {
            let path = definition_path(items, kind, raw)?;
            let name = definition_name(items, kind, raw);
            (0..raw)
                .filter(|&other| {
                    definition_name(items, kind, other) == name
                        && definition_crate(items, kind, other) == Ok(krate)
                        && definition_path(items, kind, other).as_ref() == Ok(&path)
                })
                .count()
        }
    };
    let prefix = crate_identity(items, hashes, krate)?;
    definition_key_after(items, &prefix, kind, raw, ordinal)
}

/// The crate that defines definition `raw` of `kind`.
fn definition_crate(items: &ItemTree, kind: IdKind, raw: u32) -> Result<CrateId, &'static str> {
    let loc = match kind {
        IdKind::Struct => {
            (items.structs.get(flux_hir::StructId::from_raw(raw)))
                .ok_or("invalid type definition")?
                .loc
        }
        IdKind::Trait => {
            (items.traits.get(flux_hir::TraitId::from_raw(raw)))
                .ok_or("invalid trait definition")?
                .loc
        }
        IdKind::Function => {
            (items.functions.get(flux_hir::FunctionId::from_raw(raw)))
                .ok_or("invalid function definition")?
                .loc
        }
        IdKind::Const => {
            (items.consts.get(flux_hir::ConstId::from_raw(raw)))
                .ok_or("invalid constant definition")?
                .loc
        }
        _ => return Err("unsupported type definition kind"),
    };
    Ok(items.modules[loc.module].krate)
}

/// The start of every definition key of `krate`: the key's version and
/// the crate's identity.
fn crate_identity(
    items: &ItemTree,
    hashes: &[(CrateId, [u8; 32])],
    krate: CrateId,
) -> Result<Vec<u8>, &'static str> {
    let mut e = Encoder::new();
    e.write(b"flux-definition-v2");
    if let Some((_, hash)) = hashes.iter().find(|(id, _)| *id == krate) {
        e.write(hash);
    } else {
        // Standalone graphs have no package hash yet. Paths disambiguate
        // same-named source crates; artifact drivers always provide hashes.
        let data = &items.crates[krate.0 as usize];
        data.name
            .encode(&mut e)
            .map_err(|_| "invalid crate identity")?;
        let root = &items.modules[data.root];
        let file = items
            .files
            .get(&root.file)
            .ok_or("missing crate root source identity")?;
        file.path.encode(&mut e).map_err(|_| "invalid crate path")?;
        let source_hash = flux_hir::flib::digest(file.parse.tree().text().as_bytes());
        e.write(&source_hash);
        format!("{:?}", data.edition)
            .encode(&mut e)
            .map_err(|_| "invalid crate edition")?;
    }
    Ok(e.into_bytes())
}

fn definition_name(items: &ItemTree, kind: IdKind, raw: u32) -> Option<flux_intern::Symbol> {
    match kind {
        IdKind::Struct => Some(items.structs[flux_hir::StructId::from_raw(raw)].name),
        IdKind::Trait => Some(items.traits[flux_hir::TraitId::from_raw(raw)].name),
        IdKind::Function => Some(items.functions[flux_hir::FunctionId::from_raw(raw)].name),
        _ => items.consts[flux_hir::ConstId::from_raw(raw)].name,
    }
}

/// The modules, `impl` header and name of a definition. Edits elsewhere in
/// the crate keep it, so it leaves out positions and item order.
fn definition_path(items: &ItemTree, kind: IdKind, raw: u32) -> Result<String, &'static str> {
    let (module, owner, name) = match kind {
        IdKind::Struct => {
            let item = &items.structs[flux_hir::StructId::from_raw(raw)];
            (item.loc.module, None, item.name.to_string())
        }
        IdKind::Trait => {
            let item = &items.traits[flux_hir::TraitId::from_raw(raw)];
            (item.loc.module, None, item.name.to_string())
        }
        IdKind::Function => {
            let item = &items.functions[flux_hir::FunctionId::from_raw(raw)];
            (item.loc.module, item.owner, item.name.to_string())
        }
        IdKind::Const => {
            let id = flux_hir::ConstId::from_raw(raw);
            let item = &items.consts[id];
            (item.loc.module, item.owner, items.const_name(id))
        }
        _ => return Err("unsupported type definition kind"),
    };
    let mut path = vec![name];
    match owner {
        Some(flux_hir::Owner::Impl(id)) => {
            let item = &items.impls[id];
            let mut header = match &item.trait_ref {
                Some(bound) => format!("impl {} for {}", bound.path, item.self_ty),
                None => format!("impl {}", item.self_ty),
            };
            // `$crate` carries a crate index of this process.
            while let Some(at) = header.find("$crate") {
                let rest = header[at + 6..].trim_start_matches(|c: char| c.is_ascii_digit());
                header = format!("{}crate{rest}", &header[..at]);
            }
            path.push(header);
        }
        Some(flux_hir::Owner::Trait(id)) => path.push(format!("trait {}", items.traits[id].name)),
        None => {}
    }
    let mut current = Some(module);
    while let Some(id) = current {
        let module = &items.modules[id];
        path.push(match module.block {
            Some(block) => format!(
                "{{{}}}",
                block
                    .function
                    .map_or_else(String::new, |f| items.functions[f].name.to_string())
            ),
            None => module.name.to_string(),
        });
        current = module.parent;
    }
    path.reverse();
    Ok(path.join("::"))
}

/// The key of definition `raw` of `kind`, whose crate's identity is
/// `prefix`. `ordinal` tells apart the crate's definitions with one path.
fn definition_key_after(
    items: &ItemTree,
    prefix: &[u8],
    kind: IdKind,
    raw: u32,
    ordinal: usize,
) -> Result<Vec<u8>, &'static str> {
    let mut e = Encoder::new();
    e.write(prefix);
    definition_path(items, kind, raw)?
        .encode(&mut e)
        .map_err(|_| "invalid definition path")?;
    let tag = match kind {
        IdKind::Struct => 0u8,
        IdKind::Trait => 1,
        IdKind::Function => 2,
        IdKind::Const => 3,
        _ => unreachable!(),
    };
    tag.encode(&mut e).map_err(|_| "invalid type definition")?;
    u32::try_from(ordinal)
        .map_err(|_| "type definition index overflow")?
        .encode(&mut e)
        .map_err(|_| "invalid type definition")?;
    Ok(e.into_bytes())
}

/// The definition keys of one item tree under one set of crate hashes,
/// each computed once, with the crate-local ordinals and crate identities
/// they share: for naming many definitions and types of one compilation.
pub struct DefinitionKeys<'a> {
    items: &'a ItemTree,
    hashes: &'a [(CrateId, [u8; 32])],
    /// Each crate's identity, by crate index, once a key needs it.
    crates: Vec<Option<Box<[u8]>>>,
    ordinals: DefinitionOrdinals,
    prefix: Option<&'a DefinitionOrdinalPrefix>,
    keys: FxHashMap<(u8, u32), Box<[u8]>>,
}

/// Crate-local path ordinals by raw index. The four tables are initialized on
/// demand and can be shared by workers using the same item tables.
#[derive(Clone, Default)]
pub struct DefinitionOrdinals(Arc<[OnceLock<Arc<[u32]>>; 4]>);

/// Path ordinals of the immutable item tables of loaded dependencies.
pub struct DefinitionOrdinalPrefix {
    items: Arc<ItemTree>,
    ordinals: DefinitionOrdinals,
}

impl DefinitionOrdinalPrefix {
    pub fn new(items: Arc<ItemTree>) -> Self {
        Self {
            items,
            ordinals: DefinitionOrdinals::default(),
        }
    }

    fn shared_by(&self, items: &ItemTree) -> bool {
        items.modules.shares_frozen_prefix(&self.items.modules)
            && items.functions.shares_frozen_prefix(&self.items.functions)
            && items.structs.shares_frozen_prefix(&self.items.structs)
            && items.traits.shares_frozen_prefix(&self.items.traits)
            && items.impls.shares_frozen_prefix(&self.items.impls)
            && items.consts.shares_frozen_prefix(&self.items.consts)
    }

    fn ordinals(&self, kind: IdKind, slot: usize) -> &[u32] {
        self.ordinals.0[slot].get_or_init(|| compute_ordinals(&self.items, kind, &[]))
    }
}

impl<'a> DefinitionKeys<'a> {
    pub fn new(items: &'a ItemTree, hashes: &'a [(CrateId, [u8; 32])]) -> Self {
        DefinitionKeys {
            items,
            hashes,
            crates: vec![None; items.crates.len()],
            ordinals: Default::default(),
            prefix: None,
            keys: FxHashMap::default(),
        }
    }

    /// Uses cached ordinals when the definition tables share this prefix.
    pub fn with_prefix(mut self, prefix: &'a DefinitionOrdinalPrefix) -> Self {
        if prefix.shared_by(self.items) {
            self.prefix = Some(prefix);
        }
        self
    }

    /// Creates a worker's cache. Path ordinals belong to the item tree, while
    /// encoded keys and crate prefixes stay local to each worker.
    pub fn fork(&self) -> Self {
        DefinitionKeys {
            items: self.items,
            hashes: self.hashes,
            crates: vec![None; self.crates.len()],
            ordinals: self.ordinals.clone(),
            prefix: self.prefix,
            keys: FxHashMap::default(),
        }
    }

    /// Moves populated ordinal tables out when they fit the caller's budget.
    pub fn take_ordinals(&mut self, max_bytes: usize) -> Option<DefinitionOrdinals> {
        let bytes = self
            .ordinals
            .0
            .iter()
            .filter_map(OnceLock::get)
            .map(|table| std::mem::size_of_val(table.as_ref()))
            .sum::<usize>();
        (bytes != 0 && bytes <= max_bytes).then(|| std::mem::take(&mut self.ordinals))
    }

    /// Restores tables from a graph whose item IDs and definition paths match.
    pub fn reuse_ordinals(&mut self, previous: DefinitionOrdinals) {
        for (current, previous) in self.ordinals.0.iter().zip(previous.0.iter()) {
            if let Some(previous) = previous.get() {
                current.get_or_init(|| Arc::clone(previous));
            }
        }
    }

    /// What [`definition_key`] returns for the same arguments.
    pub fn key(&mut self, kind: IdKind, raw: u32) -> Result<&[u8], &'static str> {
        let slot = Self::slot(kind)?;
        if !self.keys.contains_key(&(slot, raw)) {
            let items = self.items;
            let krate = definition_crate(items, kind, raw)?;
            let ordinal = self.ordinals(kind)?[raw as usize];
            let prefix = match &mut self.crates[krate.0 as usize] {
                Some(prefix) => prefix,
                empty => empty.insert(crate_identity(items, self.hashes, krate)?.into()),
            };
            let key = definition_key_after(items, prefix, kind, raw, ordinal as usize)?;
            self.keys.insert((slot, raw), key.into());
        }
        Ok(&self.keys[&(slot, raw)])
    }

    /// What [`stable_key`] returns for the same type.
    pub fn stable_key(&mut self, canonical_ty: Ty) -> Result<Vec<u8>, &'static str> {
        stable_key_with(canonical_ty, |kind, raw| {
            self.key(kind, raw).map(<[u8]>::to_vec)
        })
    }

    /// A linker name for a concrete type, with executable-local closures
    /// numbered in expression order within their enclosing function.
    /// Runtime type IDs and serialized metadata keep the original expression IDs.
    pub fn instance_key(
        &mut self,
        canonical_ty: Ty,
        closures: &FxHashMap<ClosureId, u32>,
    ) -> Result<Vec<u8>, &'static str> {
        encode_key(
            canonical_ty,
            |kind, raw| self.key(kind, raw).map(<[u8]>::to_vec),
            Some(closures),
        )
    }

    /// How many earlier definitions of its crate share each definition's path,
    /// by raw index.
    pub fn ordinals(&self, kind: IdKind) -> Result<&[u32], &'static str> {
        let items = self.items;
        let slot = usize::from(Self::slot(kind)?);
        Ok(self.ordinals.0[slot].get_or_init(|| {
            let prefix = self.prefix.filter(|prefix| {
                // A source suffix from another crate cannot share any name
                // counted in the prefix. Fall back for mixed ownership.
                (definition_count(&prefix.items, kind)..definition_count(items, kind)).all(|raw| {
                    definition_crate(items, kind, raw)
                        .is_ok_and(|krate| krate.0 as usize >= prefix.items.crates.len())
                })
            });
            let prefix = prefix.map_or(&[][..], |prefix| prefix.ordinals(kind, slot));
            compute_ordinals(items, kind, prefix)
        }))
    }

    fn slot(kind: IdKind) -> Result<u8, &'static str> {
        match kind {
            IdKind::Struct => Ok(0),
            IdKind::Trait => Ok(1),
            IdKind::Function => Ok(2),
            IdKind::Const => Ok(3),
            _ => Err("unsupported type definition kind"),
        }
    }
}

fn definition_count(items: &ItemTree, kind: IdKind) -> u32 {
    let len = match kind {
        IdKind::Struct => items.structs.len(),
        IdKind::Trait => items.traits.len(),
        IdKind::Function => items.functions.len(),
        IdKind::Const => items.consts.len(),
        _ => unreachable!("slot accepts these kinds only"),
    };
    u32::try_from(len).expect("definition table length fits a raw ID")
}

fn compute_ordinals(items: &ItemTree, kind: IdKind, prefix: &[u32]) -> Arc<[u32]> {
    let len = definition_count(items, kind);
    let mut ordinals = Vec::with_capacity(len as usize);
    ordinals.extend_from_slice(prefix);
    let mut seen: FxHashMap<(CrateId, String), u32> = FxHashMap::default();
    for raw in prefix.len() as u32..len {
        let krate = definition_crate(items, kind, raw).expect("an existing definition");
        let path = definition_path(items, kind, raw).expect("slot accepts this kind");
        let count = seen.entry((krate, path)).or_default();
        ordinals.push(*count);
        *count += 1;
    }
    ordinals.into()
}

/// Encodes a fully normalized type with process-independent references.
/// Normalization and function-pointer binder canonicalization remain solver work.
pub fn stable_key(
    items: &ItemTree,
    hashes: &[(CrateId, [u8; 32])],
    canonical_ty: Ty,
) -> Result<Vec<u8>, &'static str> {
    stable_key_with(canonical_ty, |kind, raw| {
        definition_key(items, hashes, kind, raw)
    })
}

pub(crate) fn stable_key_with(
    canonical_ty: Ty,
    definition_key: impl FnMut(IdKind, u32) -> Result<Vec<u8>, &'static str>,
) -> Result<Vec<u8>, &'static str> {
    encode_key(canonical_ty, definition_key, None)
}

fn encode_key(
    canonical_ty: Ty,
    mut definition_key: impl FnMut(IdKind, u32) -> Result<Vec<u8>, &'static str>,
    closures: Option<&FxHashMap<ClosureId, u32>>,
) -> Result<Vec<u8>, &'static str> {
    let mut refs = std::collections::BTreeSet::new();
    let postorder = identity_postorder(canonical_ty)?;
    let mut needs_auto_reorder = false;
    for &ty in &postorder {
        if let Some(regions) = ty.fn_sig().and_then(|sig| sig.regions) {
            for projection in regions.projections {
                refs.insert((IdKind::Trait, projection.alias.trait_.into_raw()));
            }
        }
        match ty.kind() {
            TyKind::Adt(adt, _) => {
                refs.insert((IdKind::Struct, adt.strukt.into_raw()));
            }
            TyKind::Dynamic(d) => {
                refs.insert((IdKind::Trait, d.trait_.into_raw()));
                if d.auto_traits.len() > 1 {
                    needs_auto_reorder = true;
                }
                for auto in d.auto_traits {
                    refs.insert((IdKind::Trait, auto.trait_.into_raw()));
                }
                for &assoc_trait in d.assoc_traits {
                    refs.insert((IdKind::Trait, assoc_trait.into_raw()));
                }
            }
            TyKind::FnDef(f) => {
                refs.insert((IdKind::Function, f.function.into_raw()));
            }
            TyKind::Closure(id, _) => {
                refs.insert(match id.owner {
                    ClosureOwner::Function(f) => (IdKind::Function, f.into_raw()),
                    ClosureOwner::Const(c) => (IdKind::Const, c.into_raw()),
                });
            }
            TyKind::Alias(_)
            | TyKind::Opaque(_)
            | TyKind::Param(_)
            | TyKind::Infer(_)
            | TyKind::Error => return Err("type identity requires a fully resolved type"),
            _ => {}
        }
    }
    let mut definitions = Vec::new();
    for (kind, raw) in refs {
        definitions.push((definition_key(kind, raw)?, kind, raw));
    }
    definitions.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut ids = IdMap::strict();
    let mut prefix = Encoder::new();
    prefix.write(b"flux-type-id-v2");
    definitions
        .len()
        .encode(&mut prefix)
        .map_err(|_| "type identity overflow")?;
    for (index, (key, kind, raw)) in definitions.into_iter().enumerate() {
        key.encode(&mut prefix)
            .map_err(|_| "type identity overflow")?;
        ids.insert(kind, raw, index as u32);
    }
    // Auto-trait ordering in the interner may follow process-local IDs.
    fn ordered(ty: Ty, ids: &IdMap, memo: &mut FxHashMap<Ty, Ty>) -> Ty {
        if let Some(&ordered) = memo.get(&ty) {
            return ordered;
        }
        let original = ty;
        let ty = ty.map_children(|child| ordered(child, ids, memo));
        if let TyKind::Dynamic(mut d) = ty.kind()
            && d.auto_traits.len() > 1
        {
            let mut autos = d.auto_traits.to_vec();
            autos.sort_unstable_by_key(|tr| {
                ids.get(IdKind::Trait, tr.trait_.into_raw())
                    .unwrap_or(u32::MAX)
            });
            d.auto_traits = crate::ty::object_auto_traits(&autos);
            let ty = Ty::new(TyKind::Dynamic(d));
            memo.insert(original, ty);
            return ty;
        }
        memo.insert(original, ty);
        ty
    }
    let mut e = Encoder::with_ids(ids);
    let ordered_postorder = if needs_auto_reorder {
        let reordered = ordered(canonical_ty, &e.ids, &mut FxHashMap::default());
        if reordered == canonical_ty {
            postorder
        } else {
            identity_postorder(reordered)?
        }
    } else {
        postorder
    };
    // Encode definitions before their parents. Nested metadata wrappers then
    // contain only completed type references, so the wire nesting budget does
    // not impose a stricter limit than the semantic type-depth budget.
    for ty in ordered_postorder {
        let ordinal = match ty.kind() {
            TyKind::Closure(id, _) => closures.and_then(|map| map.get(&id)).copied(),
            _ => None,
        };
        ty.encode_with_closure_ordinal(&mut e, ordinal)
            .map_err(|error| error.0)?;
    }
    prefix.write(&e.into_bytes());
    Ok(prefix.into_bytes())
}

// Every type-valued field serialized by Ty, including fields omitted by the
// ordinary semantic child walk. Completion order also computes subtree heights,
// so sharing a child at different depths cannot hide an over-limit type.
fn identity_children(ty: Ty) -> Vec<Ty> {
    let mut children: Vec<_> = ty.children().collect();
    if let Some(regions) = ty.fn_sig().and_then(|sig| sig.regions) {
        for projection in regions.projections {
            children.extend_from_slice(projection.alias.args);
            children.extend_from_slice(projection.alias.family_args);
        }
    }
    match ty.kind() {
        TyKind::Value(value) => children.push(value.ty),
        TyKind::Dynamic(object) => {
            for bound in object.auto_traits {
                children.extend_from_slice(bound.args);
            }
        }
        _ => {}
    }
    children
}

pub(crate) fn identity_postorder(root: Ty) -> Result<Vec<Ty>, &'static str> {
    let mut pending = vec![(root, false)];
    let mut depths = FxHashMap::<Ty, u32>::default();
    let mut ordered = Vec::new();
    while let Some((ty, complete)) = pending.pop() {
        if depths.contains_key(&ty) {
            continue;
        }
        let children = identity_children(ty);
        if !complete {
            pending.push((ty, true));
            pending.extend(children.into_iter().rev().map(|child| (child, false)));
            continue;
        }
        let mut depth = 1;
        for child in children {
            depth = depth.max(depths[&child] + 1);
        }
        if depth > flux_hir::flib::MAX_NESTING_DEPTH {
            return Err("type identity recursion limit reached");
        }
        depths.insert(ty, depth);
        ordered.push(ty);
    }
    Ok(ordered)
}

/// Fingerprints canonical structural type bytes using 128 bits of SHA-256.
pub fn stable_id(
    items: &ItemTree,
    hashes: &[(CrateId, [u8; 32])],
    canonical_ty: Ty,
) -> Result<u128, &'static str> {
    let digest = flux_hir::flib::digest(&stable_key(items, hashes, canonical_ty)?);
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    Ok(u128::from_le_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{IntTy, Mutability};
    use flux_intern::Symbol;

    #[test]
    fn legal_semantic_depth_does_not_exhaust_wire_nesting() {
        let items = ItemTree::default();
        let mut ty = Ty::BOOL;
        for _ in 1..flux_hir::flib::MAX_NESTING_DEPTH {
            ty = Ty::tuple(&[ty]);
        }
        let key = stable_key(&items, &[], ty).unwrap();
        assert!(
            key.len() < 32 * flux_hir::flib::MAX_NESTING_DEPTH as usize,
            "type definitions must remain linear"
        );
        assert!(stable_id(&items, &[], ty).is_ok());
        let too_deep = Ty::tuple(&[ty]);
        assert_eq!(
            stable_key(&items, &[], too_deep),
            Err("type identity recursion limit reached")
        );
        // The same subtree is first reached shallowly, then through a deeper
        // branch. Its cached completion must still contribute its full height.
        assert_eq!(
            stable_key(&items, &[], Ty::tuple(&[Ty::BOOL, too_deep])),
            Err("type identity recursion limit reached")
        );
    }

    #[test]
    fn query_order_does_not_assign_runtime_identity() {
        let items = ItemTree::default();
        let first = TypeIds::default();
        let second = TypeIds::default();
        let a = Ty::tuple(&[Ty::BOOL, Ty::int(IntTy::U32)]);
        let b = Ty::raw_ptr(Mutability::Not, Ty::BOOL);
        let first_a = first.of(&items, a).unwrap();
        let first_b = first.of(&items, b).unwrap();
        let second_b = second.of(&items, b).unwrap();
        let second_a = second.of(&items, a).unwrap();
        assert_eq!(first_a, second_a);
        assert_eq!(first_b, second_b);
        assert_ne!(first_a, first_b);
    }

    #[test]
    fn crate_hash_and_local_identity_survive_graph_offsets() {
        fn graph(extra: bool) -> (ItemTree, Ty, CrateId) {
            let mut db = flux_hir::SourceDb::new();
            let mut sources = Vec::new();
            if extra {
                let root = db.add("/unrelated/lib.rs", "pub struct Other; fn unrelated() {}\n");
                sources.push(flux_hir::SourceCrate {
                    root,
                    name: Symbol::intern("unrelated"),
                    dependencies: vec![],
                });
            }
            let root = db.add("/packet/lib.rs", "pub struct Packet;\n");
            sources.push(flux_hir::SourceCrate {
                root,
                name: Symbol::intern("packet"),
                dependencies: vec![],
            });
            let hir = flux_hir::lower_sources(&mut db, &sources);
            assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
            let (id, item) = hir
                .items
                .structs
                .iter()
                .find(|(_, s)| {
                    s.name.as_str() == "Packet"
                        && hir.items.crates[hir.items.modules[s.loc.module].krate.0 as usize]
                            .name
                            .as_str()
                            == "packet"
                })
                .unwrap();
            let krate = hir.items.modules[item.loc.module].krate;
            let ty = Ty::adt(id, item.name, &[]);
            (hir.items, ty, krate)
        }
        let (a, ta, ka) = graph(false);
        let (b, tb, kb) = graph(true);
        assert_ne!(
            ta,
            tb,
            "test must exercise a shifted arena index: {:?} {:?} counts {} {}",
            ta.kind(),
            tb.kind(),
            a.structs.len(),
            b.structs.len()
        );
        let hash = [7; 32];
        let TyKind::Adt(adt, _) = ta.kind() else {
            panic!("expected test ADT");
        };
        assert_eq!(
            definition_key(&a, &[(ka, hash)], IdKind::Struct, adt.strukt.into_raw()).unwrap(),
            definition_key_with_ordinal(
                &a,
                &[(ka, hash)],
                IdKind::Struct,
                adt.strukt.into_raw(),
                0
            )
            .unwrap()
        );
        let ia = stable_id(&a, &[(ka, hash)], ta).unwrap();
        let ib = stable_id(&b, &[(kb, hash)], tb).unwrap();
        assert_eq!(ia, ib);
        assert_ne!(ia, stable_id(&a, &[(ka, [8; 32])], ta).unwrap());
    }

    #[test]
    fn macro_impl_definition_keys_ignore_definition_crate_indices() {
        fn graph(padded: bool) -> (ItemTree, flux_hir::FunctionId, CrateId) {
            let mut db = flux_hir::SourceDb::new();
            let mut sources = Vec::new();
            if padded {
                let root = db.add("/padding/lib.rs", "pub struct Padding;");
                sources.push(flux_hir::SourceCrate {
                    root,
                    name: Symbol::intern("padding"),
                    dependencies: vec![],
                });
            }
            let root = db.add(
                "/macro_impl/lib.rs",
                r#"
                pub trait Finish { fn finish(self) -> u32; }
                macro_rules! make {
                    () => {
                        pub struct Value;
                        impl $crate::Finish for Value { fn finish(self) -> u32 { 42 } }
                    };
                }
                make!();
            "#,
            );
            sources.push(flux_hir::SourceCrate {
                root,
                name: Symbol::intern("macro_impl"),
                dependencies: vec![],
            });
            let hir = flux_hir::lower_sources(&mut db, &sources);
            assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
            let krate = hir.items.main_crate();
            let function = hir
                .items
                .functions
                .iter()
                .find(|(_, f)| {
                    hir.items.modules[f.loc.module].krate == krate
                        && f.name.as_str() == "finish"
                        && matches!(f.owner, Some(flux_hir::Owner::Impl(_)))
                })
                .unwrap()
                .0;
            (hir.items, function, krate)
        }
        let (left, a, ka) = graph(false);
        let (right, b, kb) = graph(true);
        assert_ne!(
            left.function_path(&left.functions[a]),
            right.function_path(&right.functions[b])
        );
        assert_eq!(
            definition_key(&left, &[(ka, [7; 32])], IdKind::Function, a.into_raw()).unwrap(),
            definition_key(&right, &[(kb, [7; 32])], IdKind::Function, b.into_raw()).unwrap(),
        );
    }

    #[test]
    fn shared_prefix_ordinals_match_fresh_numbering() {
        let mut db = flux_hir::SourceDb::new();
        let root = db.add("/dep/lib.rs", "pub struct Data; pub fn work() {}");
        let mut dependency = flux_hir::collect_sources(
            &mut db,
            &[flux_hir::SourceCrate {
                root,
                name: Symbol::intern("dep"),
                dependencies: Vec::new(),
            }],
        )
        .items;
        dependency.freeze();
        let work = dependency
            .functions
            .values()
            .find(|function| function.name == Symbol::intern("work"))
            .unwrap()
            .clone();
        let dependency = Arc::new(dependency);
        let prefix = DefinitionOrdinalPrefix::new(dependency.clone());
        let root = db.add("/bin/main.rs", "fn work() {} fn main() { work(); }");
        let mut items = flux_hir::collect_source_on(
            &mut db,
            (*dependency).clone(),
            root,
            Symbol::intern("bin"),
            Vec::new(),
        )
        .items;
        let compare = |items: &ItemTree| {
            let reused = DefinitionKeys::new(items, &[]).with_prefix(&prefix);
            assert!(reused.prefix.is_some());
            let fresh = DefinitionKeys::new(items, &[]);
            for kind in [
                IdKind::Function,
                IdKind::Struct,
                IdKind::Const,
                IdKind::Trait,
            ] {
                assert_eq!(reused.ordinals(kind), fresh.ordinals(kind));
            }
        };
        compare(&items);
        assert!(prefix.ordinals.0.iter().all(|table| table.get().is_some()));

        // A suffix item owned by the dependency can collide with its prefix.
        let duplicate = items.functions.alloc(work);
        compare(&items);
        assert_eq!(
            DefinitionKeys::new(&items, &[])
                .ordinals(IdKind::Function)
                .unwrap()[duplicate.index()],
            1
        );
    }

    #[test]
    fn cached_definition_keys_match_uncached() {
        let mut db = flux_hir::SourceDb::new();
        let mut sources = Vec::new();
        for (path, name, text) in [
            (
                "/one/lib.rs",
                "one",
                "pub struct A; pub trait T {} fn f() {} const C: u8 = 0;\n",
            ),
            (
                "/two/lib.rs",
                "two",
                "pub struct B; mod m { pub struct A; fn f() {} } fn g() {} static S: u8 = 1;\n",
            ),
        ] {
            let root = db.add(path, text);
            sources.push(flux_hir::SourceCrate {
                root,
                name: Symbol::intern(name),
                dependencies: vec![],
            });
        }
        let hir = flux_hir::lower_sources(&mut db, &sources);
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let items = &hir.items;
        let hashed = [(CrateId(1), [3; 32])];
        for hashes in [&[][..], &hashed[..]] {
            let mut keys = DefinitionKeys::new(items, hashes);
            let worker = keys.fork();
            let mut definitions = Vec::new();
            definitions.extend(
                items
                    .structs
                    .iter()
                    .map(|(id, _)| (IdKind::Struct, id.into_raw())),
            );
            definitions.extend(
                items
                    .traits
                    .iter()
                    .map(|(id, _)| (IdKind::Trait, id.into_raw())),
            );
            definitions
                .extend((items.functions.iter()).map(|(id, _)| (IdKind::Function, id.into_raw())));
            definitions.extend(
                items
                    .consts
                    .iter()
                    .map(|(id, _)| (IdKind::Const, id.into_raw())),
            );
            // Twice: computed, then remembered.
            for (kind, raw) in definitions.iter().chain(&definitions) {
                assert_eq!(
                    keys.key(*kind, *raw).unwrap(),
                    definition_key(items, hashes, *kind, *raw).unwrap(),
                    "{kind:?} {raw}"
                );
            }
            for kind in [
                IdKind::Struct,
                IdKind::Trait,
                IdKind::Function,
                IdKind::Const,
            ] {
                assert!(std::ptr::eq(
                    keys.ordinals(kind).unwrap(),
                    worker.ordinals(kind).unwrap()
                ));
            }
            for (id, s) in items.structs.iter() {
                let ty = Ty::tuple(&[Ty::adt(id, s.name, &[]), Ty::BOOL]);
                assert_eq!(
                    keys.stable_key(ty).unwrap(),
                    stable_key(items, hashes, ty).unwrap()
                );
            }
        }
    }

    #[test]
    fn fingerprint_collision_is_reported() {
        let items = ItemTree::default();
        let ids = TypeIds::default();
        let fingerprint = stable_id(&items, &[], Ty::BOOL).unwrap();
        {
            let mut cache = ids.cache.lock().unwrap();
            cache.by_ty.insert(Ty::int(IntTy::U8), fingerprint);
            cache.by_id.insert(fingerprint, Ty::int(IntTy::U8));
        }
        assert_eq!(
            ids.of(&items, Ty::BOOL),
            Err("type identity fingerprint collision")
        );
    }
}

#[cfg(test)]
mod process_tests {
    use super::*;
    use crate::{AliasTy, FnPtrRegions, FnRegion, FnSigTy, Mutability};
    use flux_hir::{StructId, TraitId};
    use flux_intern::Symbol;

    #[test]
    fn identity_matches_fresh_process() {
        let items = ItemTree::default();
        let ty = Ty::tuple(&[Ty::BOOL, Ty::raw_ptr(Mutability::Mut, Ty::CHAR)]);
        let id = stable_id(&items, &[], ty).unwrap();
        if let Ok(expected) = std::env::var("FLUX_TYPE_ID_CHILD_EXPECTED") {
            assert_eq!(id.to_string(), expected);
            return;
        }
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "type_identity::process_tests::identity_matches_fresh_process",
            ])
            .env("FLUX_TYPE_ID_CHILD_EXPECTED", id.to_string())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
    }

    #[test]
    fn callable_binders_contribute_to_identity() {
        let items = ItemTree::default();
        let reference = Ty::new(TyKind::Ref(Mutability::Not, Ty::BOOL));
        let sig = |rows: &[Vec<FnRegion>]| {
            Ty::new(TyKind::FnPtr(FnSigTy {
                inputs_output: Ty::list(&[reference, reference]),
                is_unsafe: false,
                is_variadic: false,
                abi: flux_hir::Abi::Rust,
                regions: Some(FnPtrRegions::intern(1, 0, rows, &[])),
            }))
        };
        let bound = sig(&[vec![FnRegion::Bound(0)], vec![FnRegion::Bound(0)]]);
        let static_return = sig(&[vec![FnRegion::Bound(0)], vec![FnRegion::Static]]);
        assert_ne!(
            stable_id(&items, &[], bound).unwrap(),
            stable_id(&items, &[], static_return).unwrap()
        );
    }

    #[test]
    fn callable_projection_definitions_use_stable_keys() {
        let key = |owner, receiver, family, owner_key| {
            let alias = AliasTy {
                trait_: TraitId::from_raw(owner),
                trait_name: Symbol::intern("Family"),
                name: Symbol::intern("Output"),
                args: Ty::list(&[Ty::adt(
                    StructId::from_raw(receiver),
                    Symbol::intern("Receiver"),
                    &[],
                )]),
                owner_lifetimes: 1,
                family_lifetimes: 0,
                family_args: Ty::list(&[Ty::adt(
                    StructId::from_raw(family),
                    Symbol::intern("Argument"),
                    &[],
                )]),
            };
            let sig = FnSigTy {
                regions: Some(FnPtrRegions::intern_with_projections(
                    1,
                    0,
                    &[vec![FnRegion::Projection(0)]],
                    &[],
                    &[(alias, vec![FnRegion::Bound(0)])],
                )),
                ..FnSigTy::new(&[], Ty::new(TyKind::Ref(Mutability::Not, Ty::BOOL)), false)
            };
            stable_key_with(Ty::new(TyKind::FnPtr(sig)), |kind, raw| match kind {
                IdKind::Trait if raw == owner => Ok(vec![owner_key]),
                IdKind::Struct if raw == receiver => Ok(vec![2]),
                IdKind::Struct if raw == family => Ok(vec![3]),
                _ => Err("unexpected definition"),
            })
            .unwrap()
        };
        let original = key(8, 3, 5, 1);
        assert_eq!(original, key(2, 9, 4, 1));
        assert_ne!(original, key(2, 9, 4, 4));
    }
}

#[cfg(test)]
mod source_identity_tests {
    use super::*;
    use flux_intern::Symbol;

    #[test]
    fn same_name_crates_in_one_directory_keep_distinct_identities() {
        let mut db = flux_hir::SourceDb::new();
        let first = db.add("/same/first.rs", "pub struct SourceIdentity;\n");
        let second = db.add("/same/second.rs", "pub struct SourceIdentity;\n");
        let sources = [
            flux_hir::SourceCrate {
                root: first,
                name: Symbol::intern("same_name"),
                dependencies: vec![],
            },
            flux_hir::SourceCrate {
                root: second,
                name: Symbol::intern("same_name"),
                dependencies: vec![],
            },
        ];
        let hir = flux_hir::lower_sources(&mut db, &sources);
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let identities: Vec<_> = hir
            .items
            .structs
            .iter()
            .filter(|(_, s)| s.name.as_str() == "SourceIdentity")
            .map(|(id, s)| stable_id(&hir.items, &[], Ty::adt(id, s.name, &[])).unwrap())
            .collect();
        assert_eq!(identities.len(), 2);
        assert_ne!(identities[0], identities[1]);
    }
}

#[cfg(test)]
mod isolation_tests {
    use super::*;
    #[test]
    fn extension_graphs_do_not_share_hash_configuration() {
        let source = TypeIds::default();
        source.set_crate_hashes(&[(CrateId(0), [1; 32])]);
        let fork = source.fork();
        let same_graph = source.clone();
        fork.set_crate_hashes(&[(CrateId(0), [2; 32])]);
        assert_eq!(
            source.hashes.lock().unwrap().as_slice(),
            &[(CrateId(0), [1; 32])]
        );
        same_graph.set_crate_hashes(&[(CrateId(0), [3; 32])]);
        assert_eq!(
            source.hashes.lock().unwrap().as_slice(),
            &[(CrateId(0), [3; 32])]
        );
        assert_eq!(
            fork.hashes.lock().unwrap().as_slice(),
            &[(CrateId(0), [2; 32])]
        );
    }
}
