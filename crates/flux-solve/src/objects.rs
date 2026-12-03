//! What makes a trait usable as a trait object (rustc's *dyn
//! compatibility*), and the supertraits and associated types an object
//! of it has.
//!
//! Everything here reads the item tree alone, so it can be asked while
//! signatures are resolved: a trait's supertraits are found from their
//! paths, and dyn compatibility from its items as written.

use flux_hir::def_map::{Def, Ns, Resolved};
use flux_hir::{
    Bound, GenericArgs, ItemTree, ModuleId, Path, PathAnchor, TraitId, TypeAliasId, TypeRef,
};
use flux_intern::{Symbol, kw};

/// Trait `t` and its supertraits, through any chain of them, each once,
/// `t` first, then depth first in the order they are written.
pub fn supertraits_of(items: &ItemTree, t: TraitId) -> Vec<TraitId> {
    let mut out = vec![t];
    let mut i = 0;
    while let Some(&current) = out.get(i) {
        i += 1;
        let data = &items.traits[current];
        let mut found = Vec::new();
        for bound in data.supertraits.iter() {
            if let (Some(sup), _) = items.resolve_trait(data.loc.module, bound)
                && !out.contains(&sup)
                && !found.contains(&sup)
            {
                found.push(sup);
            }
        }
        // `where Self: Sup` is a supertrait too.
        for p in data.generics.predicates.iter() {
            if is_self(&p.ty)
                && let (Some(sup), _) = items.resolve_trait(data.loc.module, &p.bound)
                && !out.contains(&sup)
                && !found.contains(&sup)
            {
                found.push(sup);
            }
        }
        out.splice(i..i, found);
    }
    out
}

/// The associated types a trait object of `t` gives, in order: each of
/// `t`'s and its supertraits' ([`supertraits_of`]), as each declares
/// them.
pub fn dyn_assoc(items: &ItemTree, t: TraitId) -> Vec<(TraitId, Symbol)> {
    supertraits_of(items, t)
        .into_iter()
        .flat_map(|t| {
            let module = items.traits[t].loc.module;
            items.traits[t]
                .types
                .iter()
                .filter(move |ty| {
                    !ty.generics.predicates.iter().any(|predicate| {
                        is_self(&predicate.ty) && is_sized(items, module, &predicate.bound)
                    })
                })
                .map(move |ty| (t, ty.name))
        })
        .collect()
}

/// Whether `ty` is `Self`, as written.
fn is_self(ty: &TypeRef) -> bool {
    matches!(ty, TypeRef::Path(p) if p.as_name() == Some(kw::SelfUpper))
}

/// Whether a method whose receiver is `ty`, written in `module`, can be
/// called on a trait object: its receiver is `self`, or `Self` behind
/// `&`, `&mut`, `Box`, `Rc` or `Arc`, or behind a `Pin` of one of those
/// (rustc's `DispatchFromDyn`). Paths that name no struct are left to the
/// signature's receiver check.
fn dispatchable_receiver(items: &ItemTree, module: ModuleId, ty: &TypeRef, pinned: bool) -> bool {
    match ty {
        TypeRef::Ref { pointee, .. } => is_self(pointee),
        TypeRef::Path(path) if !is_self(ty) => {
            let last = path.segments.len().saturating_sub(1);
            let Some([arg, params @ ..]) = path.args(last).map(|args| &args.types[..]) else {
                return true;
            };
            let Ok(Resolved::Def(Def::Struct(strukt))) = items.resolve(module, path, Ns::Types)
            else {
                return true;
            };
            if Some(strukt) == flux_hir::owned_box() {
                return is_self(arg)
                    && match params {
                        [] => true,
                        [TypeRef::Path(allocator)] => {
                            matches!(items.resolve(module, allocator, Ns::Types),
                                Ok(Resolved::Def(Def::Struct(id)))
                                if crate::is_lang_struct(items, id, "global_alloc_ty"))
                        }
                        _ => false,
                    };
            }
            if crate::is_lang_struct(items, strukt, "arc")
                || crate::is_lang_struct(items, strukt, "rc")
            {
                params.is_empty() && is_self(arg)
            } else if !pinned && params.is_empty() && crate::is_lang_struct(items, strukt, "pin") {
                dispatchable_receiver(items, module, arg, true)
            } else {
                false
            }
        }
        _ => !pinned,
    }
}

/// Whether `ty` names `Self` other than through its associated types
/// (`Self::Item` is allowed in a trait object's methods).
fn mentions_self(ty: &TypeRef) -> bool {
    match ty {
        TypeRef::Path(p) => {
            if p.qself.is_none() && p.segments.first() == Some(&kw::SelfUpper) {
                return p.segments.len() == 1;
            }
            p.args.iter().flatten().any(|a| {
                a.types.iter().any(mentions_self) || a.bindings.iter().any(|b| mentions_self(&b.ty))
            })
        }
        TypeRef::Tuple(list) => list.iter().any(mentions_self),
        TypeRef::Ptr { pointee, .. }
        | TypeRef::Ref { pointee, .. }
        | TypeRef::Array { elem: pointee, .. }
        | TypeRef::Slice(pointee) => mentions_self(pointee),
        TypeRef::FnPtr { params, ret, .. } => {
            params.iter().any(mentions_self) || mentions_self(ret)
        }
        TypeRef::Dyn(d) => d.bounds.iter().any(|b| {
            b.path.args.iter().flatten().any(|a| {
                a.types.iter().any(mentions_self) || a.bindings.iter().any(|b| mentions_self(&b.ty))
            })
        }),
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SelfUse {
    Absent,
    Bare,
    Nested,
}

struct MethodSelfUse<'a> {
    items: &'a ItemTree,
    supertraits: Vec<TraitId>,
    aliases: Vec<TypeAliasId>,
}

impl MethodSelfUse<'_> {
    fn type_use(
        &mut self,
        module: ModuleId,
        params: &[(Symbol, SelfUse)],
        ty: &TypeRef,
    ) -> SelfUse {
        let found = match ty {
            TypeRef::Path(path) => return self.path_use(module, params, path),
            TypeRef::Tuple(types) => types
                .iter()
                .any(|ty| self.type_use(module, params, ty) != SelfUse::Absent),
            TypeRef::Ptr { pointee, .. }
            | TypeRef::Ref { pointee, .. }
            | TypeRef::Array { elem: pointee, .. }
            | TypeRef::Slice(pointee) => self.type_use(module, params, pointee) != SelfUse::Absent,
            TypeRef::FnPtr {
                params: inputs,
                ret,
                ..
            } => inputs
                .iter()
                .chain(std::iter::once(ret.as_ref()))
                .any(|ty| self.type_use(module, params, ty) != SelfUse::Absent),
            TypeRef::Dyn(object) => object
                .bounds
                .iter()
                .any(|bound| self.path_use(module, params, &bound.path) != SelfUse::Absent),
            _ => false,
        };
        if found {
            SelfUse::Nested
        } else {
            SelfUse::Absent
        }
    }

    fn path_use(&mut self, module: ModuleId, params: &[(Symbol, SelfUse)], path: &Path) -> SelfUse {
        if path.qself.is_none() && path.anchor == PathAnchor::Plain {
            if path.segments.first() == Some(&kw::SelfUpper) && path.segments.len() == 1 {
                return SelfUse::Bare;
            }
            if let Some(&(_, used)) = params
                .iter()
                .find(|(name, _)| Some(name) == path.segments.first())
            {
                // An alias parameter's unqualified associated type does not
                // identify which trait provides the projection here.
                return if used == SelfUse::Bare && path.segments.len() > 1 {
                    SelfUse::Nested
                } else {
                    used
                };
            }
        }
        if let Some(qualified) = &path.qself {
            let input = self.type_use(module, params, &qualified.ty);
            if let Some(trait_path) = &qualified.trait_ {
                if self.path_uses_args(module, params, trait_path) {
                    return SelfUse::Nested;
                }
                if input != SelfUse::Absent
                    && !(input == SelfUse::Bare
                        && matches!(self.items.resolve(module, trait_path, Ns::Types),
                            Ok(Resolved::Def(Def::Trait(t))) if self.supertraits.contains(&t)
                                && self.items.traits[t].generics.params.is_empty()))
                {
                    return SelfUse::Nested;
                }
            } else if input != SelfUse::Absent {
                return SelfUse::Nested;
            }
        } else if let Ok(Resolved::Def(Def::TypeAlias(alias))) =
            self.items.resolve(module, path, Ns::Types)
        {
            let last = path.segments.len().saturating_sub(1);
            let written = path.args(last).map_or(&[][..], |args| &args.types);
            let given: Vec<_> = written
                .iter()
                .map(|ty| self.type_use(module, params, ty))
                .collect();
            if self.aliases.len() >= 32 || self.aliases.contains(&alias) {
                return SelfUse::Nested;
            }
            self.aliases.push(alias);
            let def = &self.items.type_aliases[alias];
            let mut args = Vec::with_capacity(def.generics.params.len());
            for (index, param) in def.generics.params.iter().enumerate() {
                let used = if let Some(&used) = given.get(index) {
                    used
                } else if let Some((ty, _)) = &param.default {
                    self.type_use(def.loc.module, &args, ty)
                } else {
                    SelfUse::Absent
                };
                args.push((param.name, used));
            }
            let used = if args.iter().all(|&(_, used)| used == SelfUse::Absent) {
                SelfUse::Absent
            } else {
                self.type_use(def.loc.module, &args, &def.ty)
            };
            self.aliases.pop();
            return used;
        }
        if self.path_uses_args(module, params, path) {
            SelfUse::Nested
        } else {
            SelfUse::Absent
        }
    }

    fn path_uses_args(
        &mut self,
        module: ModuleId,
        params: &[(Symbol, SelfUse)],
        path: &Path,
    ) -> bool {
        path.args
            .iter()
            .flatten()
            .any(|args| self.uses_args(module, params, args))
    }

    fn uses_args(
        &mut self,
        module: ModuleId,
        params: &[(Symbol, SelfUse)],
        args: &GenericArgs,
    ) -> bool {
        args.types
            .iter()
            .chain(args.bindings.iter().map(|binding| &binding.ty))
            .any(|ty| self.type_use(module, params, ty) != SelfUse::Absent)
    }
}

/// Whether `bound`, written in `module`, requires a sized Self, directly
/// or through its supertraits.
fn is_sized(items: &ItemTree, module: ModuleId, bound: &Bound) -> bool {
    let (Some(trait_), _) = items.resolve_trait(module, bound) else {
        return false;
    };
    supertraits_of(items, trait_)
        .iter()
        .any(|&id| items.traits[id].lang == Some(flux_intern::sym::sized))
}

/// Why trait `t` cannot be made a trait object, as rustc's note says
/// ("...because method `g` has generic type parameters"), if it cannot:
/// the first reason found in it or its supertraits.
pub fn dyn_incompatibility(items: &ItemTree, t: TraitId) -> Option<String> {
    for current in supertraits_of(items, t) {
        let data = &items.traits[current];
        let module = data.loc.module;
        let requires_sized = data.supertraits.iter().any(|b| is_sized(items, module, b))
            || data
                .generics
                .predicates
                .iter()
                .any(|p| is_self(&p.ty) && is_sized(items, module, &p.bound));
        if requires_sized {
            return Some("it requires `Self: Sized`".into());
        }
        for family in &data.types {
            if (!family.generics.params.is_empty() || !family.generics.lifetimes.is_empty())
                && !family.generics.predicates.iter().any(|predicate| {
                    is_self(&predicate.ty) && is_sized(items, module, &predicate.bound)
                })
            {
                return Some(format!(
                    "associated type `{}` has generic parameters",
                    family.name
                ));
            }
        }
        // `trait Tr: PartialEq` is `PartialEq<Self>`, as is
        // `where Self: PartialEq`.
        let where_self = data
            .generics
            .predicates
            .iter()
            .filter(|p| is_self(&p.ty))
            .map(|p| &p.bound);
        for bound in data.supertraits.iter().chain(where_self) {
            let last = bound.path.segments.len().saturating_sub(1);
            let args = bound.path.args(last);
            let explicit = args.is_some_and(|a| a.types.iter().any(mentions_self));
            let defaulted = match items.resolve_trait(module, bound) {
                (Some(sup), _) => {
                    let given = args.map_or(0, |a| a.types.len());
                    items.traits[sup].generics.params
                        [given.min(items.traits[sup].generics.params.len())..]
                        .iter()
                        .any(|p| p.default.as_ref().is_some_and(|(d, _)| mentions_self(d)))
                }
                _ => false,
            };
            if explicit || defaulted {
                return Some("it uses `Self` as a type parameter".into());
            }
        }
        // `core`'s stand-ins for specialization are not rustc's consts.
        if let Some(&c) = data
            .consts
            .iter()
            .find(|&&c| !items.consts[c].specialization)
        {
            let name = items.consts[c].name.map_or("_", |n| n.as_str());
            return Some(format!("it contains associated const `{name}`"));
        }
        let mut self_use = MethodSelfUse {
            items,
            supertraits: supertraits_of(items, current),
            aliases: Vec::new(),
        };
        let params: Vec<_> = data
            .generics
            .params
            .iter()
            .map(|param| (param.name, SelfUse::Absent))
            .collect();
        for &f in &data.functions {
            let function = &items.functions[f];
            // `where Self: Sized` keeps a method off trait objects.
            if function
                .generics
                .predicates
                .iter()
                .any(|p| is_self(&p.ty) && is_sized(items, function.loc.module, &p.bound))
            {
                continue;
            }
            let name = function.name;
            if !function.has_self {
                return Some(format!(
                    "associated function `{name}` has no `self` parameter"
                ));
            }
            if !function.generics.params.is_empty() {
                return Some(format!("method `{name}` has generic type parameters"));
            }
            if let Some(receiver) = function.params.first()
                && !dispatchable_receiver(items, function.loc.module, &receiver.ty, false)
            {
                return Some(format!(
                    "method `{name}`'s `self` parameter cannot be dispatched on"
                ));
            }
            let mut uses_self = |ty: &TypeRef| {
                mentions_self(ty)
                    && self_use.type_use(function.loc.module, &params, ty) != SelfUse::Absent
            };
            if function.params.iter().skip(1).any(|p| uses_self(&p.ty)) {
                return Some(format!(
                    "method `{name}` references the `Self` type in this parameter"
                ));
            }
            if !function.opaques.is_empty() {
                return Some(format!(
                    "method `{name}` references an `impl Trait` type in its return type"
                ));
            }
            if uses_self(&function.ret) {
                return Some(format!(
                    "method `{name}` references the `Self` type in its return type"
                ));
            }
        }
    }
    None
}

/// Whether method `f` of a trait may be called on a trait object: it
/// does not say `where Self: Sized`.
pub fn is_dispatchable(items: &ItemTree, f: flux_hir::FunctionId) -> bool {
    let function = &items.functions[f];
    function.has_self
        && !function
            .generics
            .predicates
            .iter()
            .any(|p| is_self(&p.ty) && is_sized(items, function.loc.module, &p.bound))
}
