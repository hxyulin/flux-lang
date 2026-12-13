//! The traits in scope in each module, whose methods its bodies may
//! call: listed once per module rather than for every body.

use std::sync::Arc;

use flux_hir::def_map::Def;
use flux_hir::{ItemTree, ModuleId, TraitId};

/// The traits in scope in each module, by index, without duplicates:
/// those its scope names (with a block's, those of the blocks around it
/// and its module's) and the prelude's. Dependency modules can share
/// a frozen prefix while each source crate appends its own scopes.
#[derive(Debug, Clone, Default)]
pub struct TraitsInScope {
    prefix: Option<Arc<ScopeRows>>,
    local: ScopeRows,
}

#[derive(Debug, Clone, Default)]
struct ScopeRows {
    traits: Vec<TraitId>,
    /// Where each delta module's traits start in `traits`, and where the last
    /// delta module's end.
    starts: Vec<u32>,
}

impl ScopeRows {
    fn len(&self) -> usize {
        self.starts.len().saturating_sub(1)
    }

    fn get(&self, index: usize) -> &[TraitId] {
        match self.starts.get(index..index + 2) {
            Some(&[start, end]) => &self.traits[start as usize..end as usize],
            _ => &[],
        }
    }
}

impl TraitsInScope {
    /// The traits in scope in each module of `items`.
    pub fn new(items: &ItemTree) -> TraitsInScope {
        let mut scopes = Self::default();
        scopes.append(items);
        scopes
    }

    /// Updates the table when imports or source collection append modules.
    pub fn append(&mut self, items: &ItemTree) {
        let def_map = &items.def_map;
        let first = self.prefix.as_deref().map_or(0, ScopeRows::len) + self.local.len();
        if first >= def_map.scopes.len() {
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
        let ScopeRows { traits, starts } = &mut self.local;
        starts.pop();
        starts.reserve(def_map.scopes.len() - first + 1);
        let mut module_traits = Vec::new();
        for index in first..def_map.scopes.len() {
            starts.push(start(traits));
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
            traits.append(&mut module_traits);
        }
        starts.push(start(traits));
    }

    /// Shares the current rows with later forks.
    pub fn freeze(&mut self) {
        if self.local.starts.is_empty() {
            return;
        }
        let local = std::mem::take(&mut self.local);
        let Some(prefix) = &mut self.prefix else {
            self.prefix = Some(Arc::new(local));
            return;
        };
        let prefix = Arc::make_mut(prefix);
        let offset = prefix
            .starts
            .pop()
            .expect("frozen trait scopes have an end offset");
        prefix.starts.extend(local.starts.into_iter().map(|start| {
            offset
                .checked_add(start)
                .expect("fewer than 2^32 traits in scope")
        }));
        prefix.traits.extend(local.traits);
    }

    /// The traits in scope in `module`, by index.
    pub fn get(&self, module: ModuleId) -> &[TraitId] {
        let mut index = module.index();
        if let Some(prefix) = &self.prefix {
            if index < prefix.len() {
                return prefix.get(index);
            }
            index -= prefix.len();
        }
        self.local.get(index)
    }
}
