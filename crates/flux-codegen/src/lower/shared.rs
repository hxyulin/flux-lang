//! Instances that do not depend on a group of crates, usually the one being
//! compiled.

use std::cell::RefCell;

use flux_hir::{CrateId, ItemTree, ModuleId, Owner};
use flux_mir::mono::Instance;
use flux_ty::{ClosureOwner, Ty, TyKind};
use rustc_hash::{FxHashMap, FxHashSet};

use super::mangle::runtime_fallback;

/// Finds the instances whose function and types name nothing of some crates.
/// No other crate may depend on one of those.
///
/// Such an instance means the same in every program with the same other
/// crates. An implementation must name a type or a trait of its own crate, so
/// nothing that the instance resolves can come from a crate that neither its
/// function nor its arguments name.
pub(super) struct SharedInstances<'a> {
    items: &'a ItemTree,
    /// Whether each crate is one of them.
    own: Vec<bool>,
    types: RefCell<FxHashMap<Ty, bool>>,
    /// The shared instances that another object has to define.
    found: RefCell<FxHashSet<Instance>>,
}

impl<'a> SharedInstances<'a> {
    pub(super) fn new(items: &'a ItemTree, crates: &[CrateId]) -> Self {
        let mut own = vec![false; items.crates.len()];
        for krate in crates {
            own[krate.0 as usize] = true;
        }
        Self {
            items,
            own,
            types: RefCell::default(),
            found: RefCell::default(),
        }
    }

    /// Records `instance` if an object of shared instances can define it.
    pub(super) fn admit(&self, instance: Instance) -> bool {
        let shared = self.can_define(instance);
        if shared {
            self.found.borrow_mut().insert(instance);
        }
        shared
    }

    /// Whether an object of shared instances can define `instance`.
    pub(super) fn can_define(&self, instance: Instance) -> bool {
        let function = &self.items.functions[instance.function];
        // The compiler makes the body of some trait methods, such as the call
        // of a closure through a reference.
        let has_body = function.has_body || matches!(function.owner, Some(Owner::Trait(_)));
        // A linker name selects between definitions of the whole program.
        !function.is_extern
            && has_body
            && function.intrinsic.is_none()
            && function.link_name.is_none()
            && !runtime_fallback(self.items, function)
            && self.is_shared(instance)
    }

    /// Whether `instance` names nothing of the crates.
    pub(super) fn is_shared(&self, instance: Instance) -> bool {
        let function = &self.items.functions[instance.function];
        !self.is_own(function.loc.module) && instance.args.iter().all(|&ty| self.shares(ty))
    }

    /// The admitted instances among `collected`, in its order.
    pub(super) fn select(&self, collected: &[Instance]) -> Vec<Instance> {
        let found = self.found.borrow();
        (collected.iter().copied())
            .filter(|instance| found.contains(instance))
            .collect()
    }

    fn is_own(&self, module: ModuleId) -> bool {
        self.own[self.items.modules[module].krate.0 as usize]
    }

    /// Whether `ty` names nothing of the crates.
    fn shares(&self, ty: Ty) -> bool {
        if let Some(&known) = self.types.borrow().get(&ty) {
            return known;
        }
        let items = self.items;
        let own_function = |id| self.is_own(items.functions[id].loc.module);
        let own_trait = |id| self.is_own(items.traits[id].loc.module);
        let shared = match ty.kind() {
            TyKind::Adt(id, _) => !self.is_own(items.structs[id.strukt].loc.module),
            TyKind::Closure(id, _) => match id.owner {
                ClosureOwner::Function(id) => !own_function(id),
                ClosureOwner::Const(id) => !self.is_own(items.consts[id].loc.module),
            },
            TyKind::FnDef(def) => !own_function(def.function),
            TyKind::Opaque(opaque) => !own_function(opaque.function),
            TyKind::Dynamic(object) => {
                !own_trait(object.trait_)
                    && !object.assoc_traits.iter().any(|&id| own_trait(id))
                    && !(object.auto_traits.iter()).any(|bound| own_trait(bound.trait_))
            }
            TyKind::Value(value) => self.shares(value.ty),
            // Only concrete types have instances.
            TyKind::Param(_) | TyKind::Alias(_) | TyKind::Infer(_) | TyKind::Error => false,
            TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Bool
            | TyKind::Char
            | TyKind::Str
            | TyKind::CStr
            | TyKind::Never
            | TyKind::Tuple(_)
            | TyKind::RawPtr(..)
            | TyKind::Ref(..)
            | TyKind::Array(..)
            | TyKind::Slice(_)
            | TyKind::FnPtr(_) => true,
        } && ty.children().all(|child| self.shares(child));
        self.types.borrow_mut().insert(ty, shared);
        shared
    }
}
