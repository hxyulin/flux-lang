//! Finds the items of a library that its dependents cannot reach.
//!
//! Dependents can name what the public modules of a crate export. From there
//! they reach what declarations, constants and inferred types refer to, the
//! public associated items of types they know, and `impl` blocks of traits.
//! Everything else can change without a need to check them again.

use std::collections::HashMap;

use flux_hir::def_map::{Binding, Def};
use flux_hir::flib::{CrateIndices, IdKind, IdMap};
use flux_hir::{Impl, ImplId, ImplTarget, ItemTree, ModuleId, Visibility};
use flux_ty::{Signatures, TyKind};

use crate::crate_rows::{Hashes, parallel};
use crate::semantic::CheckedCrate;

/// An item kind and the process number of one of its items.
type Item = (IdKind, u32);

/// The positions of the hidden rows in each table of `indices`, for
/// [`CrateIndices::hidden`].
///
/// # Errors
/// Returns a message if an item cannot be encoded.
pub(crate) fn hidden_rows(
    checked: &CheckedCrate<'_>,
    indices: &CrateIndices,
    ids: IdMap,
) -> Result<[Vec<u32>; 10], String> {
    let CheckedCrate {
        items, sigs, krate, ..
    } = *checked;
    let tables = indices.tables();
    let rows: Vec<Item> = (tables.iter())
        .filter(|(kind, _)| *kind != IdKind::File)
        .flat_map(|&(kind, rows)| rows.iter().map(move |&raw| (kind, raw)))
        .collect();
    let hashes = Hashes::new(checked, indices, ids);
    let references = parallel(rows.len(), |row| {
        let (kind, raw) = rows[row];
        hashes.references(kind, raw)
    });
    let mut reach = Reach {
        tables,
        references: HashMap::with_capacity(rows.len()),
        visible: tables.map(|(_, rows)| vec![false; rows.len()]),
        pending: Vec::new(),
    };
    for (item, references) in rows.iter().zip(references) {
        let references = references.map_err(|e| e.to_string())?;
        reach.references.insert(*item, references);
    }
    let mut blocked = reach.impl_blocks(items, sigs);
    for (&(strukt, _), &function) in &items.ctor_fns {
        reach.add_edge(
            (IdKind::Struct, strukt.into_raw()),
            (IdKind::Function, function.into_raw()),
        );
    }
    reach.macros();
    reach.exports(items, items.crates[krate.0 as usize].root);
    loop {
        reach.follow();
        let before = blocked.len();
        blocked.retain(|(block, needs)| {
            let visible = needs.iter().all(|&item| reach.is_visible(item));
            if visible {
                reach.pending.push(*block);
            }
            !visible
        });
        if blocked.len() == before {
            break;
        }
    }
    reach.sources(items);
    Ok(reach.visible.map(|rows| {
        (rows.iter().zip(0..))
            .filter_map(|(&visible, position)| (!visible).then_some(position))
            .collect()
    }))
}

struct Reach<'a> {
    tables: [(IdKind, &'a [u32]); 10],
    /// What each item makes visible.
    references: HashMap<Item, Vec<Item>>,
    visible: [Vec<bool>; 10],
    pending: Vec<Item>,
}

impl Reach<'_> {
    /// The place of one of the crate's own items.
    fn place(&self, (kind, raw): Item) -> Option<(usize, usize)> {
        let table = (kind as usize).checked_sub(1)?;
        Some((table, self.tables[table].1.binary_search(&raw).ok()?))
    }

    /// Whether dependents can reach an item. They can reach other crates'.
    fn is_visible(&self, item: Item) -> bool {
        (self.place(item)).is_none_or(|(table, row)| self.visible[table][row])
    }

    fn add_edge(&mut self, from: Item, to: Item) {
        if let Some(references) = self.references.get_mut(&from) {
            references.push(to);
        }
    }

    /// Makes the pending items visible, and what they refer to.
    fn follow(&mut self) {
        while let Some(item) = self.pending.pop() {
            let Some((table, row)) = self.place(item) else {
                continue;
            };
            if !std::mem::replace(&mut self.visible[table][row], true) {
                self.pending
                    .extend(self.references.get(&item).into_iter().flatten());
            }
        }
    }

    /// Any macro can be in the expansion of an exported one.
    fn macros(&mut self) {
        for (kind, rows) in self.tables {
            if matches!(kind, IdKind::Macro | IdKind::MacroScope) {
                self.pending.extend(rows.iter().map(|&raw| (kind, raw)));
            }
        }
    }

    /// Makes the public names of `root` and of the public modules in it
    /// visible.
    fn exports(&mut self, items: &ItemTree, root: ModuleId) {
        let mut seen = std::collections::HashSet::from([root]);
        let mut modules = vec![root];
        while let Some(module) = modules.pop() {
            self.pending.push((IdKind::Module, module.into_raw()));
            let scope = &items.def_map.scopes[module.into_raw() as usize];
            let mut export = |binding: &Binding| {
                if binding.vis != Visibility::Public {
                    return;
                }
                self.pending.push(match binding.def {
                    Def::Primitive(_) => return,
                    Def::Module(id) => {
                        let own = self.tables[0].1.binary_search(&id.into_raw()).is_ok();
                        if own && seen.insert(id) {
                            modules.push(id);
                        }
                        return;
                    }
                    Def::Struct(id) | Def::Variant(id, _) => (IdKind::Struct, id.into_raw()),
                    Def::Trait(id) => (IdKind::Trait, id.into_raw()),
                    Def::Function(id) => (IdKind::Function, id.into_raw()),
                    Def::Const(id) | Def::Static(id) => (IdKind::Const, id.into_raw()),
                    Def::TypeAlias(id) => (IdKind::TypeAlias, id.into_raw()),
                    Def::Macro(id) => (IdKind::Macro, id.into_raw()),
                });
            };
            let names = [&scope.types, &scope.values, &scope.macros];
            (names.into_iter().flat_map(|names| names.values())).for_each(&mut export);
            scope.anonymous_traits.iter().for_each(&mut export);
        }
    }

    /// Adds the public items of inherent blocks to what their type makes
    /// visible. Returns the blocks of traits, and the crate's own type and
    /// trait that each is for. A block for a type that dependents cannot
    /// reach does not matter to them. If its type only mentions such a type,
    /// it can still make inference ambiguous.
    fn impl_blocks(&mut self, items: &ItemTree, sigs: &Signatures) -> Vec<(Item, Vec<Item>)> {
        let mut blocks = Vec::new();
        for &raw in self.tables[IdKind::Impl as usize - 1].1 {
            let id = ImplId::from_raw(raw);
            let block = &items.impls[id];
            if block.trait_ref.is_none() {
                self.public_items(items, block, (IdKind::Impl, raw));
                continue;
            }
            let mut needs: Vec<Item> = (block.trait_.iter())
                .map(|trait_| (IdKind::Trait, trait_.into_raw()))
                .collect();
            match sigs.impls.get(id).map(|ty| ty.kind()) {
                Some(TyKind::Adt(adt, _)) => needs.push((IdKind::Struct, adt.strukt.into_raw())),
                Some(TyKind::Dynamic(object)) => {
                    needs.push((IdKind::Trait, object.trait_.into_raw()));
                }
                _ => {}
            }
            blocks.push(((IdKind::Impl, raw), needs));
        }
        blocks
    }

    fn public_items(&mut self, items: &ItemTree, block: &Impl, item: Item) {
        let functions = (block.functions.iter())
            .filter(|&&id| items.functions[id].loc.vis == Visibility::Public)
            .map(|id| (IdKind::Function, id.into_raw()));
        let consts = (block.consts.iter())
            .filter(|&&id| items.consts[id].loc.vis == Visibility::Public)
            .map(|id| (IdKind::Const, id.into_raw()));
        let public = functions.chain(consts);
        let target = match block.target {
            Some(ImplTarget::Struct(id)) => (IdKind::Struct, id.into_raw()),
            Some(ImplTarget::Object(id)) => (IdKind::Trait, id.into_raw()),
            Some(ImplTarget::Primitive(_)) | None => {
                self.pending.push(item);
                self.pending.extend(public);
                return;
            }
        };
        match self.references.get_mut(&target) {
            Some(references) => references.extend(public),
            None => self.pending.extend(public),
        }
    }

    /// Makes the files visible that visible expansions are of.
    fn sources(&mut self, items: &ItemTree) {
        let files = IdKind::File as usize - 1;
        for row in 0..self.visible[files].len() {
            let mut file = self.tables[files].1[row];
            if !self.visible[files][row] {
                continue;
            }
            while let Some(source) = items.files.get(&flux_hir::FileId(file))
                && let Some(parent) = source.expansion_of
                && let Some((_, row)) = self.place((IdKind::File, parent.0))
                && !std::mem::replace(&mut self.visible[files][row], true)
            {
                file = parent.0;
            }
        }
    }
}
