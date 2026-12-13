//! The traits in scope in each module, whose methods its bodies may
//! call: listed once per module rather than for every body.

use std::sync::Arc;

use flux_hir::def_map::Def;
use flux_hir::{ItemTree, ModuleId, TraitId};

#[derive(Debug, Clone)]
struct FrozenTraitsInScope {
    traits: Box<[TraitId]>,
    starts: Box<[u32]>,
}

/// The traits in scope in each module, by index, without duplicates:
/// those its scope names (with a block's, those of the blocks around it
/// and its module's) and the prelude's. One flat array, each
/// module's from its start.
///
/// Freezing shares the immutable library prefix in O(1) across forks; later
/// [`TraitsInScope::append`] calls index only newly added modules.
#[derive(Debug, Clone, Default)]
pub struct TraitsInScope {
    base: Option<Arc<FrozenTraitsInScope>>,
    traits: Vec<TraitId>,
    /// Where each delta module's traits start in `traits`, and where the last
    /// delta module's end.
    starts: Vec<u32>,
}

impl TraitsInScope {
    /// The traits in scope in each module of `items`.
    pub fn new(items: &ItemTree) -> TraitsInScope {
        let mut scopes = Self::default();
        scopes.append(items);
        scopes
    }

    fn base_modules(&self) -> usize {
        self.base
            .as_ref()
            .map_or(0, |b| b.starts.len().saturating_sub(1))
    }

    /// Freezes the current table into a shared base so clones are O(1).
    pub fn freeze(&mut self) {
        if self.base.is_none() {
            let traits = std::mem::take(&mut self.traits).into_boxed_slice();
            let starts = std::mem::take(&mut self.starts).into_boxed_slice();
            self.base = Some(Arc::new(FrozenTraitsInScope { traits, starts }));
            return;
        }
        if self.starts.len() <= 1 {
            return;
        }
        let base = self.base.take().unwrap();
        let mut traits = Vec::with_capacity(base.traits.len() + self.traits.len());
        traits.extend_from_slice(&base.traits);
        let offset = u32::try_from(traits.len()).expect("fewer than 2^32 traits in scope");
        traits.extend_from_slice(&self.traits);
        let mut starts = Vec::with_capacity(base.starts.len() + self.starts.len() - 1);
        if !base.starts.is_empty() {
            starts.extend_from_slice(&base.starts[..base.starts.len() - 1]);
        }
        for &s in &self.starts {
            starts.push(s + offset);
        }
        self.traits.clear();
        self.starts.clear();
        self.base = Some(Arc::new(FrozenTraitsInScope {
            traits: traits.into_boxed_slice(),
            starts: starts.into_boxed_slice(),
        }));
    }

    /// Updates the table when an import or extension appends modules to the item tree.
    pub fn append(&mut self, items: &ItemTree) {
        let def_map = &items.def_map;
        let base_modules = self.base_modules();
        let delta_modules = self.starts.len().saturating_sub(1);
        let first_new = base_modules + delta_modules;
        if first_new >= def_map.scopes.len() {
            return;
        }
        let named = |module: ModuleId| {
            def_map.scopes[module.index()]
                .types
                .values()
                .chain(&def_map.scopes[module.index()].anonymous_traits)
                .filter_map(|binding| match binding.def {
                    Def::Trait(t) => Some(t),
                    _ => None,
                })
        };
        let start = |traits: &[TraitId]| {
            u32::try_from(traits.len()).expect("fewer than 2^32 traits in scope")
        };
        self.starts.pop();
        self.starts.reserve(def_map.scopes.len() - first_new + 1);
        let mut module_traits = Vec::new();
        for index in first_new..def_map.scopes.len() {
            self.starts.push(start(&self.traits));
            // A block's scope, those of the blocks around it, its module's.
            let mut module = Some(ModuleId::from_raw(index as u32));
            while let Some(m) = module {
                module_traits.extend(named(m));
                module = items.modules[m]
                    .parent
                    .filter(|_| items.modules[m].block.is_some());
            }
            let own = ModuleId::from_raw(index as u32);
            if let Some(prelude) = items.prelude_for(own) {
                module_traits.extend(named(prelude));
            }
            module_traits.sort_unstable_by_key(|t| t.index());
            module_traits.dedup();
            self.traits.append(&mut module_traits);
        }
        self.starts.push(start(&self.traits));
    }

    /// The traits in scope in `module`, by index.
    pub fn get(&self, module: ModuleId) -> &[TraitId] {
        let idx = module.index();
        let base_modules = self.base_modules();
        if idx < base_modules {
            let base = self.base.as_ref().unwrap();
            return match base.starts.get(idx..idx + 2) {
                Some(&[start, end]) => &base.traits[start as usize..end as usize],
                _ => &[],
            };
        }
        let delta_idx = idx - base_modules;
        match self.starts.get(delta_idx..delta_idx + 2) {
            Some(&[start, end]) => &self.traits[start as usize..end as usize],
            _ => &[],
        }
    }
}
