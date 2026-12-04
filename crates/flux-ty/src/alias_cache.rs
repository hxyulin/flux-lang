//! Type aliases expanded once, not at each use.
//!
//! An alias's expansion depends only on the item tree and the traits'
//! defaults. A caller under which both stay the same starts a cache with
//! [`reuse_aliases`]; without one, every use expands its alias again.
use crate::regions::AliasRegions;
use crate::resolve::{alias_targets, expand_alias};
use crate::traits::TraitDefaults;
use crate::{ArrayLens, Ty};
use flux_hir::{ItemTree, TypeAliasId};
use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::RefCell;
use std::rc::Rc;

struct Cache {
    /// What the entries were expanded with, for its identity only.
    items: *const ItemTree,
    defaults: *const TraitDefaults,
    /// By whether array lengths were evaluated. Expansions that used the
    /// value of a constant are not here: it may be known later.
    types: FxHashMap<(TypeAliasId, bool), Ty>,
    /// By whether the use is in a body.
    regions: FxHashMap<(TypeAliasId, bool), Rc<AliasRegions>>,
}

thread_local! {
    static CACHE: RefCell<Option<Cache>> = const { RefCell::new(None) };
}

/// Ends the cache when dropped, and restores the one before it.
pub(crate) struct AliasReuse(Option<Cache>);

impl Drop for AliasReuse {
    fn drop(&mut self) {
        CACHE.with_borrow_mut(|cache| *cache = self.0.take());
    }
}

/// Expands each alias once until the result is dropped. `items` and
/// `defaults` must neither change nor move before that.
pub(crate) fn reuse_aliases(items: &ItemTree, defaults: &TraitDefaults) -> AliasReuse {
    AliasReuse(CACHE.with_borrow_mut(|cache| {
        cache.replace(Cache {
            items,
            defaults,
            types: FxHashMap::default(),
            regions: FxHashMap::default(),
        })
    }))
}

/// Expands the aliases from `from` on, each after those it names, so
/// that a long chain of aliases does not recurse once for each.
pub(crate) fn expand_aliases(
    items: &ItemTree,
    from: usize,
    lens: Option<&ArrayLens<'_>>,
    defaults: &TraitDefaults,
) {
    let mut seen = FxHashSet::default();
    for (id, _) in items.type_aliases.iter().skip(from) {
        let mut stack = vec![(id, false)];
        while let Some((id, ready)) = stack.pop() {
            if ready {
                expand_alias(items, id, lens, Some(defaults), &mut Vec::new());
                crate::regions::alias_regions(items, id, Some(defaults), &mut Vec::new());
            } else if seen.insert(id) {
                stack.push((id, true));
                stack.extend(alias_targets(items, id).into_iter().map(|id| (id, false)));
            }
        }
    }
}

fn with<T>(
    items: &ItemTree,
    defaults: Option<&TraitDefaults>,
    f: impl FnOnce(&mut Cache) -> Option<T>,
) -> Option<T> {
    let defaults = defaults?;
    CACHE.with_borrow_mut(|cache| {
        f(cache.as_mut().filter(|cache| {
            std::ptr::eq(cache.items, items) && std::ptr::eq(cache.defaults, defaults)
        })?)
    })
}

/// The type `id` stands for, if it was expanded already.
pub(crate) fn expanded(
    items: &ItemTree,
    id: TypeAliasId,
    lens: Option<&ArrayLens<'_>>,
    defaults: Option<&TraitDefaults>,
) -> Option<Ty> {
    with(items, defaults, |cache| {
        cache.types.get(&(id, lens.is_some())).copied()
    })
}

pub(crate) fn insert_expanded(
    items: &ItemTree,
    id: TypeAliasId,
    lens: Option<&ArrayLens<'_>>,
    defaults: Option<&TraitDefaults>,
    ty: Ty,
) {
    with(items, defaults, |cache| {
        cache.types.insert((id, lens.is_some()), ty)
    });
}

pub(crate) fn regions(
    items: &ItemTree,
    id: TypeAliasId,
    defaults: Option<&TraitDefaults>,
    body: bool,
) -> Option<Rc<AliasRegions>> {
    with(items, defaults, |cache| {
        cache.regions.get(&(id, body)).cloned()
    })
}

pub(crate) fn insert_regions(
    items: &ItemTree,
    id: TypeAliasId,
    defaults: Option<&TraitDefaults>,
    body: bool,
    regions: &Rc<AliasRegions>,
) {
    with(items, defaults, |cache| {
        cache.regions.insert((id, body), regions.clone())
    });
}
