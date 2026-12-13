//! Imports in source order, indexed for lookup during item collection.

use std::ops::Index;
use std::sync::Arc;

use flux_intern::Symbol;
use rustc_hash::FxHashMap;

use super::{ModuleId, Use, UseKind};

#[derive(Debug, Clone, Default)]
struct UsesLayer {
    values: Vec<Use>,
    names: FxHashMap<(ModuleId, Symbol), Vec<usize>>,
    globs: FxHashMap<ModuleId, Vec<usize>>,
    glob_order: Vec<usize>,
}

impl UsesLayer {
    fn push(&mut self, index: usize, import: Use) {
        if let UseKind::Named(name) | UseKind::Module(name) = import.kind {
            self.names
                .entry((import.module, name))
                .or_default()
                .push(index);
        }
        if matches!(import.kind, UseKind::Glob) {
            self.glob_order.push(index);
            self.globs.entry(import.module).or_default().push(index);
        }
        self.values.push(import);
    }

    fn named_in(
        &self,
        module: ModuleId,
        name: Symbol,
        followed: &[usize],
        offset: usize,
    ) -> Option<(usize, &Use)> {
        let &index = self
            .names
            .get(&(module, name))?
            .iter()
            .rev()
            .find(|index| !followed.contains(index))?;
        Some((index, &self.values[index - offset]))
    }
}

/// Append-only imports with read-only access to their source order.
/// Keeping mutation here prevents the name index from becoming stale.
/// An optional shared base avoids cloning the embedded libraries' imports
/// for every compiled crate.
#[derive(Debug, Clone, Default)]
pub struct Uses {
    base: Option<Arc<UsesLayer>>,
    local: Arc<UsesLayer>,
}

impl Uses {
    pub fn new() -> Self {
        Self::default()
    }

    /// Freezes the current imports into a shared base so future clones are O(1)
    /// and subsequent user imports append without cloning the base.
    pub(crate) fn freeze(&mut self) {
        if self.base.is_none() && !self.local.values.is_empty() {
            self.base = Some(std::mem::take(&mut self.local));
        }
    }

    fn base_len(&self) -> usize {
        self.base.as_ref().map_or(0, |base| base.values.len())
    }

    pub fn len(&self) -> usize {
        self.base_len() + self.local.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Use> + ExactSizeIterator {
        (0..self.len()).map(|index| &self[index])
    }

    pub(crate) fn iter_from(&self, from: usize) -> impl Iterator<Item = &Use> {
        let base_len = self.base_len();
        let base_slice = match &self.base {
            Some(base) if from < base_len => &base.values[from..],
            _ => &[],
        };
        let local_start = from.saturating_sub(base_len);
        let local_slice = self.local.values.get(local_start..).unwrap_or(&[]);
        base_slice.iter().chain(local_slice.iter())
    }

    pub fn push(&mut self, import: Use) {
        let index = self.len();
        Arc::make_mut(&mut self.local).push(index, import);
    }

    pub(crate) fn globs(&self, module: ModuleId) -> impl Iterator<Item = (usize, &Use)> {
        let base_len = self.base_len();
        let base = self.base.iter().flat_map(move |base| {
            base.globs
                .get(&module)
                .into_iter()
                .flatten()
                .map(move |&index| (index, &base.values[index]))
        });
        let local = self
            .local
            .globs
            .get(&module)
            .into_iter()
            .flatten()
            .map(move |&index| (index, &self.local.values[index - base_len]));
        base.chain(local)
    }

    pub(crate) fn all_globs(&self) -> impl Iterator<Item = &Use> {
        let base_len = self.base_len();
        let base = self
            .base
            .iter()
            .flat_map(|base| base.glob_order.iter().map(|&index| &base.values[index]));
        let local = self
            .local
            .glob_order
            .iter()
            .map(move |&index| &self.local.values[index - base_len]);
        base.chain(local)
    }

    /// The most recent matching binding not already followed by this lookup.
    pub(crate) fn named(
        &self,
        module: ModuleId,
        name: Symbol,
        followed: &[usize],
    ) -> Option<(usize, &Use)> {
        let base_len = self.base_len();
        if let Some(found) = self.local.named_in(module, name, followed, base_len) {
            return Some(found);
        }
        self.base.as_deref()?.named_in(module, name, followed, 0)
    }
}

impl Index<usize> for Uses {
    type Output = Use;

    fn index(&self, index: usize) -> &Self::Output {
        let base_len = self.base_len();
        if index < base_len {
            &self.base.as_deref().expect("base present").values[index]
        } else {
            &self.local.values[index - base_len]
        }
    }
}

impl Extend<Use> for Uses {
    fn extend<T: IntoIterator<Item = Use>>(&mut self, imports: T) {
        for import in imports {
            self.push(import);
        }
    }
}

impl FromIterator<Use> for Uses {
    fn from_iter<T: IntoIterator<Item = Use>>(imports: T) -> Self {
        let mut uses = Self::new();
        uses.extend(imports);
        uses
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FileId, Path, Visibility};
    use flux_syntax::TextRange;

    fn import(module: ModuleId, kind: UseKind) -> Use {
        Use {
            module,
            file: FileId::UNKNOWN,
            vis: Visibility::Module(module),
            path: Path::single(Symbol::intern("source")),
            kind,
            range: TextRange::default(),
        }
    }

    #[test]
    fn indexed_lookup_matches_reverse_scan_after_every_append() {
        let a = ModuleId::from_raw(0);
        let b = ModuleId::from_raw(1);
        let x = Symbol::intern("x");
        let y = Symbol::intern("y");
        let missing = Symbol::intern("missing");
        let mut uses = Uses::default();
        for value in [
            import(a, UseKind::Named(x)),
            import(b, UseKind::Named(x)),
            import(a, UseKind::Module(y)),
            import(a, UseKind::Glob),
            import(a, UseKind::Named(x)),
            import(a, UseKind::Anonymous { module_only: false }),
            import(a, UseKind::Module(x)),
        ] {
            let prior = uses.clone();
            uses.push(value);
            assert_eq!(uses.len(), prior.len() + 1);
            for mask in 0..1usize << uses.len() {
                let followed: Vec<_> = (0..uses.len()).filter(|i| mask & (1 << i) != 0).collect();
                for module in [a, b] {
                    for name in [x, y, missing] {
                        let expected = uses.iter().enumerate().rev().find(|(index, u)| {
                            !followed.contains(index)
                                && u.module == module
                                && matches!(u.kind, UseKind::Named(alias) | UseKind::Module(alias) if alias == name)
                        });
                        assert_eq!(
                            uses.named(module, name, &followed).map(|(index, _)| index),
                            expected.map(|(index, _)| index),
                        );
                    }
                }
            }
        }
        let mut cloned = uses.clone();
        cloned.extend([import(b, UseKind::Module(y)), import(a, UseKind::Named(x))]);
        assert_eq!(cloned.named(a, x, &[]).unwrap().0, 8);
        assert_eq!(uses.named(a, x, &[]).unwrap().0, 6);
        assert!(uses.named(b, y, &[]).is_none());
        assert_eq!(cloned.named(b, y, &[]).unwrap().0, 7);
    }

    #[test]
    fn archive_loading_rebuilds_the_name_index() {
        use crate::flib::{CrateIndices, Decoder, Encoder, IdMap, read_items, write_items};
        use crate::{CrateId, ItemTree, SourceDb};

        let mut db = SourceDb::new();
        let root = db.add(
            "dep.rs",
            "pub fn value() {} pub use value as renamed; mod child {}",
        );
        let original = ItemTree::new(&mut db, root, Symbol::intern("dep"), false);
        assert!(
            original.diagnostics.is_empty(),
            "{:?}",
            original.diagnostics
        );
        let mut ids = IdMap::strict();
        CrateIndices::collect(&original, CrateId(0))
            .add_mapping(&mut ids, CrateId(0), 0)
            .unwrap();
        let mut encoder = Encoder::with_ids(ids);
        write_items(&original, CrateId(0), &mut encoder).unwrap();
        let bytes = encoder.into_bytes();
        let mut decoded = ItemTree::default();
        let mut decoder = Decoder::with_ids(&bytes, IdMap::strict());
        read_items(&mut decoded, &mut db, &mut decoder).unwrap();
        decoder.finish().unwrap();
        let name = Symbol::intern("renamed");
        let binding = &decoded.uses[0];
        assert_eq!(decoded.uses.named(binding.module, name, &[]).unwrap().0, 0);
        assert!(decoded.uses.named(binding.module, name, &[0]).is_none());
        assert!(
            decoded
                .module_children
                .contains(&(binding.module, Symbol::intern("child")))
        );
    }

    #[test]
    fn frozen_layered_uses_preserves_order_and_lookups() {
        let a = ModuleId::from_raw(0);
        let b = ModuleId::from_raw(1);
        let x = Symbol::intern("x");
        let y = Symbol::intern("y");

        let mut base = Uses::default();
        base.push(import(a, UseKind::Named(x)));
        base.push(import(a, UseKind::Glob));
        base.push(import(b, UseKind::Module(y)));
        base.freeze();

        let mut child = base.clone();
        child.push(import(a, UseKind::Named(x)));
        child.push(import(a, UseKind::Glob));

        assert_eq!(base.len(), 3);
        assert_eq!(child.len(), 5);
        assert_eq!(child.named(a, x, &[]).unwrap().0, 3);
        assert_eq!(child.named(a, x, &[3]).unwrap().0, 0);
        assert!(child.named(a, x, &[0, 3]).is_none());
        assert_eq!(child.named(b, y, &[]).unwrap().0, 2);
        assert_eq!(
            child.globs(a).map(|(i, _)| i).collect::<Vec<_>>(),
            vec![1, 4]
        );
        assert_eq!(child.all_globs().count(), 2);
        assert_eq!(child.iter_from(2).count(), 3);
        assert_eq!(child.iter_from(4).count(), 1);
        assert_eq!(child.iter().count(), 5);
    }
}
