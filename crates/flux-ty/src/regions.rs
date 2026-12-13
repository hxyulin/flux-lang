//! Lifetimes in signatures, for the borrow checker.
//!
//! Types are checked without lifetimes: a [`Ty`] has none, and bodies
//! are inferred as if every reference had the same one, as rustc's type
//! checking erases them. What the borrow checker needs of lifetimes is
//! here, beside the types of signatures: the lifetime of each *region
//! slot* of each type in each function's, struct's and `impl` block's
//! signature. A type's slots are, in order: a reference's own, then its
//! pointee's; a struct's or enum's lifetime arguments, then its type
//! arguments' slots; a tuple's, array's or raw pointer's parts'; a
//! closure's captures'; and a trait object's lifetime bound (`dyn Tr +
//! 'a`, or rustc's default: the reference it is behind, `'static`
//! elsewhere). An associated type has those of its inputs; a function
//! item its lifetime arguments, then its type arguments' slots; and a
//! function pointer those its binder does not quantify. [`slot_parts`]
//! defines the order. A generic parameter has none: an instance of a
//! signature has the slots of its types with the arguments substituted,
//! each parameter's at its place ([`instantiate`]).
//!
//! A signature's lifetimes are its parameters (its owner's, then its
//! own, then one for each lifetime elided in a function's inputs or an
//! `impl` block's header), `'static`, or, in a body, elided ones the
//! borrow checker infers. Elision follows rustc: in a function's return
//! type, an elided lifetime is that of `&self` or `&mut self`, or the
//! only one in the inputs (E0106 otherwise); in a constant's or
//! static's type it is `'static`.

use flux_hir::def_map::{Def, Ns, Resolved};
use flux_hir::{
    GenericArgs, Generics, ItemTree, LifetimeRef, ModuleId, Path, TypeAlias, TypeAliasId, TypeRef,
};
use flux_intern::{Symbol, kw};
use flux_syntax::TextRange;

use crate::{ClosureArgs, Signatures, Ty, TyKind, TypeScope, alias_cache};
use std::rc::Rc;

pub use flux_ty_ir::fn_regions::{
    instantiate as instantiate_fn_pointer, instantiate_with as instantiate_fn_pointer_with,
};
pub use flux_ty_ir::regions::{
    AliasRegions, CallbackBinder, FUNCTION_LIFETIMES_ARG, FamilyProjection, FamilyRegions,
    FnRegions, IMPL_SELF_ARG, ImplRegions, LifetimeName, OpaqueBoundRegions, OpaqueRegions,
    Outlives, ProjectionOutlives, ProjectionSelection, Region, RegionSigs, SlotPart, SplitRow,
    StructRegions, TRAIT_LIFETIMES_ARG, TraitRefRegions, TraitRegions, TypeArgRegions, Variance,
    function_item_owner_lifetimes, has_declared_projection_inputs, has_projection_inputs,
    instantiate, object_associated_range, object_own_slots, object_region_types, slot_parts, slots,
    split_row,
};

pub use crate::fn_regions::variances as fn_pointer_variances;

/// A concrete nominal type with no free lifetime or callable capture inputs.
pub fn is_closed_nominal(items: &ItemTree, ty: Ty) -> bool {
    fn has_callable_capture(ty: Ty) -> bool {
        matches!(ty.kind(), TyKind::Closure(..) | TyKind::FnDef(_))
            || ty.children().any(has_callable_capture)
    }

    matches!(ty.kind(), TyKind::Adt(..))
        && !ty.has_infer()
        && is_closed_region_free(items, ty)
        && !has_callable_capture(ty)
}

/// A concrete definition whose shape cannot acquire regions by substitution.
pub(crate) fn is_closed_region_free(items: &ItemTree, ty: Ty) -> bool {
    !ty.has_error()
        && !ty.has_params()
        && !ty.has_aliases()
        && !ty.has_opaques()
        && slots(items, ty) == 0
        && ty
            .children()
            .all(|child| is_closed_region_free(items, child))
}

/// A function item can carry type arguments with regions. Its const arguments
/// are stored as the same parameter kind in the type IR but carry no regions.
pub fn function_item_type_args(
    items: &ItemTree,
    def: crate::FnDefTy,
) -> impl Iterator<Item = Ty> + '_ {
    let function = &items.functions[def.function];
    let self_arg = usize::from(matches!(function.owner, Some(flux_hir::Owner::Trait(_))));
    let owner = items
        .owner_generics(function.owner)
        .into_iter()
        .flat_map(|g| &g.params);
    let consts = std::iter::repeat_n(false, self_arg)
        .chain(
            owner
                .chain(&function.generics.params)
                .map(flux_hir::GenericParam::is_const),
        )
        .chain(std::iter::repeat(false));
    def.args
        .iter()
        .copied()
        .zip(consts)
        .filter_map(|(arg, konst)| (!konst).then_some(arg))
}

pub(crate) const BODY_PROJECTION_LIFETIMES: &str =
    "lifetimes in associated type annotations are not supported yet";

mod method_binders;
mod object;
mod projection_outlives;
pub use projection_outlives::{
    signature_projection_outlives, type_projection_outlives, with_projection_outlives_cache,
};
mod resolve;
mod selected;
pub(crate) use selected::closed_impl_predicates_hold;
mod selected_signatures;
pub use method_binders::method_early_lifetimes;
pub use selected_signatures::{SelectedMethodSignature, selected_method_signature};
mod trait_profile;

pub use trait_profile::{
    TraitProfileError, TraitProfileReason, required_method_trait_profile, safe_method_trait_profile,
};

pub use resolve::{
    BoundProjectionSelections, TraitBoundRegions, function_bound_projection_selections,
    trait_bound_regions, trait_bound_schemes,
};
pub(crate) use resolve::{PartVariances, outlives_known, resolve_regions};

fn has_projection_outlives_inputs(items: &ItemTree, ty: Ty) -> bool {
    matches!(ty.kind(), TyKind::Alias(alias) if has_projection_inputs(items, alias))
        || ty
            .children()
            .any(|ty| has_projection_outlives_inputs(items, ty))
}

/// What an elided lifetime (`&T`, `'_`, or a struct's lifetime
/// arguments left out) is where a type is written.
#[derive(Debug, Clone)]
pub(crate) enum Elided {
    /// A new lifetime parameter: in a function's inputs and an `impl`
    /// block's header.
    Fresh,
    /// This one: a function's return type's, a constant's (`'static`),
    /// or one to infer in a body.
    Is(Region),
    /// Missing (E0106), with rustc's help.
    Missing(Option<String>),
    /// Not allowed (E0637): in a bound's generic arguments.
    NotAllowed,
}

/// The lifetime an object type takes from its principal trait when its bound
/// is omitted, as `Self: 'r` bounds on the trait and its supertraits decide:
/// `'static`, or one of the principal's lifetime parameters. `Err` if several
/// differ. This query uses declarations because signature walkers run while
/// Signatures is built. Bounds on other type parameters never determine it.
pub(crate) fn object_default_lifetime(
    items: &ItemTree,
    principal: flux_hir::TraitId,
) -> Result<Option<Region>, ()> {
    let is_self =
        |ty: &TypeRef| matches!(ty, TypeRef::Path(path) if path.as_name() == Some(kw::SelfUpper));
    let count = items.traits[principal].generics.lifetimes.len() as u32;
    let mut pending = vec![(principal, (0..count).map(Region::Param).collect::<Vec<_>>())];
    let mut seen = rustc_hash::FxHashSet::default();
    let mut found = None;
    let mut ambiguous = false;
    while let Some((owner, lifetimes)) = pending.pop() {
        if !seen.insert((owner, lifetimes.clone())) {
            continue;
        }
        let data = &items.traits[owner];
        // A lifetime in the principal's terms, or one its supertrait binds.
        let named = |lifetime: &LifetimeRef| {
            if lifetime.is_static() {
                return Region::Static;
            }
            data.generics
                .lifetimes
                .iter()
                .position(|l| l.name == lifetime.name)
                .and_then(|i| lifetimes.get(i).copied())
                .unwrap_or(Region::Erased)
        };
        for bound in &data.generics.type_outlives {
            if !is_self(&bound.ty) {
                continue;
            }
            match named(&bound.lifetime) {
                Region::Static => return Ok(Some(Region::Static)),
                Region::Erased => {}
                r => ambiguous |= found.replace(r).is_some_and(|old| old != r),
            }
        }
        for bound in data.supertraits.iter().chain(
            data.generics
                .predicates
                .iter()
                .filter(|predicate| is_self(&predicate.ty))
                .map(|predicate| &predicate.bound),
        ) {
            if let (Some(parent), _) = items.resolve_trait(data.loc.module, bound) {
                let args = bound.path.args(bound.path.segments.len().saturating_sub(1));
                let lifetimes = args.map_or(&[][..], |args| &args.lifetimes);
                pending.push((parent, lifetimes.iter().map(named).collect()));
            }
        }
    }
    if ambiguous { Err(()) } else { Ok(found) }
}

/// Finds the regions of types as written, beside their resolved types.
#[derive(Clone)]
pub(crate) struct Walker<'a> {
    pub items: &'a ItemTree,
    pub module: ModuleId,
    /// The lifetime parameters in scope, by index; `None` for one an
    /// elided lifetime stands for, which cannot be named.
    pub names: Vec<Option<Symbol>>,
    /// The current Fn bound's names and their first input-slot positions.
    pub late_names: Vec<(Symbol, u32)>,
    /// What `Self` is, if it has slots.
    pub self_regions: Option<&'a [Region]>,
    /// Projection inputs from the impl header that defines `Self`.
    pub self_selections: &'a [ProjectionSelection],
    /// In a trait's `impl` block's methods, the slots of its associated
    /// types, which `Self::Out` resolves to.
    pub self_types: &'a [(Symbol, Box<[Region]>)],
    /// Projection inputs from those same associated type definitions.
    pub self_type_selections: &'a [(Symbol, Box<[ProjectionSelection]>)],
    /// Inherited projections whose selected impl needs an unrepresented map.
    pub unmapped_self_types: &'a [Symbol],
    pub inherited_self_types: &'a [(Symbol, Box<[Region]>)],
    /// For resolving the types an alias is given.
    pub scope: TypeScope<'a>,
    /// Completed impl signatures for concrete qualified projection occurrences.
    pub signatures: Option<&'a Signatures>,
    /// Original caller equalities, before concrete impl selection.
    pub caller_projections: &'a [crate::Projection],
    /// Lifetime bounds available when selecting a written projection.
    pub caller_outlives: &'a [Outlives<Region>],
    /// A qualified body root retains the original inference variables until
    /// they are solved. Consume it before walking nested projection inputs.
    pub inferred_root_alias: Option<crate::AliasTy>,
    /// Selection inputs stay invariant even when normalization erases them.
    pub selected_inputs: Vec<(crate::AliasTy, Box<[Region]>)>,
    /// Use expression and local type rules, including inference for elided rows.
    pub body: bool,
    /// An unqualified associated value path infers an unwritten owner type.
    pub infer_root_type_arguments: bool,
    /// Omitted object bounds in expression type spellings are inferred.
    /// Alias declarations and generic defaults keep their declaration defaults.
    pub infer_objects: bool,
    pub elided: Elided,
    /// Trait-object lifetime arguments must be explicit in impl headers.
    pub in_impl_header: bool,
    /// The lifetime parameters elided lifetimes made, after `names`.
    pub fresh: Vec<TextRange>,
    /// In a function's return type, the lifetimes each of its opaque
    /// types captures, which are their slots.
    pub opaque_captures: Vec<Box<[Region]>>,
    pub errors: Vec<(TextRange, String)>,
    /// Enabled only while collecting an impl associated value's regions.
    pub selections: Option<Vec<ProjectionSelection>>,
    /// Method comparison captures only its supported qualified legacy inputs;
    /// declaration/header collectors keep all selection occurrences.
    pub qualified_legacy_selections: bool,
    /// Written-bound proofs also collect inputs hidden behind type aliases.
    pub expand_alias_selections: bool,
    /// Original trait bounds provide owner lifetime arguments for `T::Family`.
    projection_owners: Vec<ProjectionOwner>,
    /// An impl/trait's own trait arguments have already been resolved in its header.
    pub self_projection_owner: Option<(flux_hir::TraitId, Box<[Region]>)>,
    self_projection_args: Option<ProjectionArgumentRows<'a>>,
    /// The region of the reference whose pointee is being walked, if
    /// that is what is: a trait object's lifetime bound there.
    ref_region: Option<Region>,
    inherited_projection_stack: Vec<crate::AliasTy>,
    /// In a body's written annotation, the owner lifetimes of a projection
    /// whose bound is not known here (`A::Error` for `A: MapAccess<'de>`)
    /// are left to inference, as an unwritten lifetime is.
    pub infer_unknown_owners: bool,
}

#[derive(Clone)]
struct ProjectionOwner {
    subject: Ty,
    trait_: flux_hir::TraitId,
    module: ModuleId,
    bound: flux_hir::Bound,
}

#[derive(Clone, Copy)]
struct ProjectionArgumentRows<'a> {
    types: &'static [Ty],
    rows: &'a [Box<[Region]>],
}

fn inherited_region_selections(
    selections: &[ProjectionSelection],
) -> impl Iterator<Item = ProjectionSelection> + '_ {
    // The impl declaration already proves region-free selections. Only
    // occurrences with inputs need to carry their rows into the signature.
    selections
        .iter()
        .filter(|selection| {
            !selection.lifetimes.is_empty() || selection.args.iter().any(|row| !row.is_empty())
        })
        .cloned()
        .map(|mut selection| {
            selection.qualified = false;
            selection
        })
}

pub(crate) fn default_region_recipe(
    items: &ItemTree,
    module: ModuleId,
    params: &flux_hir::Generics,
    written: &TypeRef,
    range: TextRange,
    outer: TypeScope<'_>,
    errors: &mut Vec<(TextRange, String)>,
) -> (Ty, Box<[Region]>, Vec<ProjectionSelection>) {
    let generics = crate::generic_names(items, None, params);
    let consts = crate::generic_consts(items, module, None, params);
    let scope = TypeScope {
        generics: &generics,
        consts: &consts,
        defaults: outer.defaults,
        lens: outer.lens,
        struct_fields: outer.struct_fields,
        ..TypeScope::default()
    };
    let generic = crate::resolve_type(items, module, written, scope, range, &mut Vec::new());
    let (regions, selections) =
        written_default_regions(items, module, params, written, generic, scope, errors);
    (generic, regions, selections)
}

fn written_default_regions(
    items: &ItemTree,
    module: ModuleId,
    params: &flux_hir::Generics,
    written: &TypeRef,
    generic: Ty,
    scope: TypeScope<'_>,
    errors: &mut Vec<(TextRange, String)>,
) -> (Box<[Region]>, Vec<ProjectionSelection>) {
    let names = params.lifetimes.iter().map(|l| Some(l.name)).collect();
    let mut walker = Walker::new(items, module, names);
    walker.scope = scope;
    walker.add_projection_bounds(params);
    walker.selections = Some(Vec::new());
    walker.expand_alias_selections = true;
    let table = walker.regions(written, generic);
    errors.append(&mut walker.errors);
    (table, walker.selections.take().unwrap_or_default())
}

impl<'a> Walker<'a> {
    pub fn new(items: &'a ItemTree, module: ModuleId, names: Vec<Option<Symbol>>) -> Self {
        Walker {
            items,
            module,
            names,
            late_names: Vec::new(),
            self_regions: None,
            self_selections: &[],
            self_types: &[],
            self_type_selections: &[],
            unmapped_self_types: &[],
            inherited_self_types: &[],
            scope: TypeScope::default(),
            signatures: None,
            caller_projections: &[],
            caller_outlives: &[],
            inferred_root_alias: None,
            selected_inputs: Vec::new(),
            body: false,
            infer_root_type_arguments: false,
            infer_objects: false,
            elided: Elided::Is(Region::Erased),
            in_impl_header: false,
            fresh: Vec::new(),
            opaque_captures: Vec::new(),
            errors: Vec::new(),
            selections: None,
            qualified_legacy_selections: false,
            expand_alias_selections: false,
            projection_owners: Vec::new(),
            self_projection_owner: None,
            self_projection_args: None,
            ref_region: None,
            inherited_projection_stack: Vec::new(),
            infer_unknown_owners: false,
        }
    }

    /// The slots of `ty`, written as `written`.
    pub fn regions(&mut self, written: &TypeRef, ty: Ty) -> Box<[Region]> {
        let mut out = Vec::new();
        self.walk(written, ty, &mut out);
        // A type that did not resolve as written (an error, reported)
        // has its slots inferred; otherwise fail closed on a slot mismatch
        // instead of silently truncating or erasing regions.
        let want = slots(self.items, ty);
        if out.len() != want && self.errors.is_empty() && !ty.has_error() && !ty.has_infer() {
            debug_assert_eq!(
                out.len(),
                want,
                "`{ty}` has {want} region slots, not {}",
                out.len()
            );
            self.errors.push((
                TextRange::default(),
                format!("internal lifetime mismatch for `{ty}`"),
            ));
        }
        out.resize(want, Region::Erased);
        out.into()
    }

    /// What an elided lifetime in `function`'s return type is, as rustc
    /// decides it from the lifetimes written in the parameters: that of the
    /// references to `Self` in the receiver's type, or the only lifetime
    /// the parameters name or elide. `fresh` has how many elided lifetimes
    /// each parameter's walk ended with.
    pub(crate) fn return_elision(&self, function: &flux_hir::Function, fresh: &[usize]) -> Elided {
        let mut params = Vec::new();
        let mut candidates = Vec::new();
        let mut start = 0;
        for (param, &end) in function.params.iter().zip(fresh) {
            let own = self.elision_candidates(&param.ty, start..end);
            start = end;
            params.push((param.name, own.len()));
            candidates.extend(own);
        }
        if function.has_self {
            let mut borrows = Vec::new();
            self.self_borrows(function, &function.params[0].ty, &mut borrows);
            match borrows.as_slice() {
                // Only a reference to `Self` in the receiver lends its lifetime.
                [] => {
                    candidates.drain(..params[0].1);
                }
                [first, rest @ ..] if rest.iter().all(|r| r == first) => {
                    return Elided::Is(*first);
                }
                _ => candidates.clear(),
            }
        }
        match candidates.as_slice() {
            [only] => Elided::Is(*only),
            _ => Elided::Missing(Some(elision_help(&params, start != 0))),
        }
    }

    /// The lifetimes `written`, a parameter's type, names or elides, each
    /// once. `fresh` are those its walk made.
    fn elision_candidates(&self, written: &TypeRef, fresh: std::ops::Range<usize>) -> Vec<Region> {
        let mut out: Vec<_> = fresh
            .map(|i| Region::Param((self.names.len() + i) as u32))
            .collect();
        let mut named = Vec::new();
        written_lifetimes(written, false, &mut named);
        for region in named.into_iter().filter_map(|l| self.in_scope(l)) {
            if !out.contains(&region) {
                out.push(region);
            }
        }
        out
    }

    /// The lifetimes of the references in a receiver's type whose pointee
    /// mentions `Self`, or the impl's own type by its name.
    fn self_borrows(&self, function: &flux_hir::Function, ty: &TypeRef, out: &mut Vec<Region>) {
        let nominal = |module, path: &Path| match self.items.resolve(module, path, Ns::Types) {
            Ok(resolved @ (Resolved::Def(Def::Struct(_)) | Resolved::Primitive(_))) => {
                Some(resolved)
            }
            _ => None,
        };
        let impl_self =
            function
                .owner
                .and_then(flux_hir::Owner::as_impl)
                .and_then(|id| match &self.items.impls[id].self_ty {
                    TypeRef::Path(path) => nominal(self.items.impls[id].module, path),
                    _ => None,
                });
        let is_self = |path: &Path| {
            path.as_name() == Some(kw::SelfUpper)
                || impl_self.is_some() && nominal(self.module, path) == impl_self
        };
        fn mentions(ty: &TypeRef, is_self: &dyn Fn(&Path) -> bool) -> bool {
            matches!(ty, TypeRef::Path(path) if path.qself.is_none() && is_self(path))
                || type_parts(ty)
                    .into_iter()
                    .any(|part| mentions(part, is_self))
        }
        if let TypeRef::Ref {
            lifetime,
            amp,
            pointee,
            ..
        } = ty
            && mentions(pointee, &is_self)
        {
            let named = lifetime.filter(|l| !l.is_anonymous());
            let region = match named {
                Some(l) => self.in_scope(l),
                None => {
                    let at = lifetime.map_or(*amp, |l| l.range);
                    let index = self.fresh.iter().position(|&range| range == at);
                    index.map(|i| Region::Param((self.names.len() + i) as u32))
                }
            };
            out.push(region.unwrap_or(Region::Erased));
        }
        for part in type_parts(ty) {
            self.self_borrows(function, part, out);
        }
    }

    /// The region a lifetime written as `lifetime` is.
    pub fn named(&mut self, lifetime: LifetimeRef) -> Region {
        if lifetime.is_static() {
            return Region::Static;
        }
        if lifetime.is_anonymous() {
            return self.elide(lifetime.range);
        }
        if let Some(region) = self.in_scope(lifetime) {
            if region == Region::Late(u32::MAX) {
                self.errors.push((
                    lifetime.range,
                    "bound output lifetime does not appear in the input types".to_owned(),
                ));
                return Region::Erased;
            }
            return region;
        }
        let message = if outer_lifetime(self.items, self.module, lifetime.name) {
            "can't use generic parameters from outer item".to_owned()
        } else {
            format!("use of undeclared lifetime name `{}`", lifetime.name)
        };
        self.errors.push((lifetime.range, message));
        Region::Erased
    }

    /// The region a named lifetime is, if it is in scope.
    fn in_scope(&self, lifetime: LifetimeRef) -> Option<Region> {
        if lifetime.is_static() {
            return Some(Region::Static);
        }
        let mut late = self.late_names.iter().rev();
        if let Some(&(_, index)) = late.find(|(name, _)| *name == lifetime.name) {
            return Some(Region::Late(index));
        }
        let index = self.names.iter().rposition(|&n| n == Some(lifetime.name))?;
        Some(Region::Param(index as u32))
    }

    /// The region an elided lifetime at `range` is.
    fn elide(&mut self, range: TextRange) -> Region {
        match &self.elided {
            Elided::Fresh => {
                let index = self.names.len() + self.fresh.len();
                self.fresh.push(range);
                Region::Param(index as u32)
            }
            Elided::Is(r) => *r,
            Elided::Missing(help) => {
                let mut message = "missing lifetime specifier".to_owned();
                if let Some(help) = help {
                    message = format!("{message}\nhelp: {help}");
                }
                self.errors.push((range, message));
                Region::Erased
            }
            Elided::NotAllowed => {
                self.errors.push((
                    range,
                    "`&` without an explicit lifetime name cannot be used here".to_owned(),
                ));
                Region::Erased
            }
        }
    }

    fn walk(&mut self, written: &TypeRef, ty: Ty, out: &mut Vec<Region>) {
        let enclosing = self.ref_region.take();
        match (written, ty.kind()) {
            (_, TyKind::Error) => {}
            (
                TypeRef::Ref {
                    lifetime,
                    amp,
                    pointee,
                    ..
                },
                TyKind::Ref(_, inner),
            ) => {
                let r = match lifetime {
                    Some(l) if l.is_anonymous() => self.elide(l.range),
                    Some(l) => self.named(*l),
                    None => self.elide(*amp),
                };
                out.push(r);
                self.ref_region = Some(r);
                self.walk(pointee, inner, out);
                self.ref_region = None;
            }
            // A trait object's lifetime bound, as written, or rustc's
            // default: the reference it is behind, `'static` elsewhere.
            (TypeRef::Dyn(d), TyKind::Dynamic(object)) => {
                let r = match d.lifetime {
                    Some(l) if l.is_anonymous() => self.elide(l.range),
                    Some(l) => self.named(l),
                    None => self.omitted_object_bound(enclosing),
                };
                let start = out.len();
                out.push(r);
                if let Some(written) = d.bounds.iter().find(|bound| {
                    self.items.resolve_trait(self.module, bound).0 == Some(object.trait_)
                }) {
                    self.object_arguments(&written.path, &written.bound_lifetimes, object, out);
                    if d.lifetime.is_none() {
                        self.default_object_bound(object, d.range, &mut out[start..]);
                    }
                }
            }
            (TypeRef::Ptr { pointee, .. }, TyKind::RawPtr(_, inner))
            | (TypeRef::Array { elem: pointee, .. }, TyKind::Array(inner, _))
            | (TypeRef::Slice(pointee), TyKind::Slice(inner)) => self.walk(pointee, inner, out),
            (TypeRef::Tuple(elements), TyKind::Tuple(types)) => {
                for (e, &t) in elements.iter().zip(types) {
                    self.walk(e, t, out);
                }
            }
            (
                TypeRef::FnPtr {
                    bound_lifetimes,
                    params,
                    ret,
                    ..
                },
                TyKind::FnPtr(sig),
            ) => self.fn_ptr(bound_lifetimes, params, ret, sig, out),
            (TypeRef::Opaque(i), TyKind::Opaque(opaque)) => {
                match self.opaque_captures.get(*i as usize) {
                    Some(captures) => out.extend_from_slice(captures),
                    None => out.extend((0..opaque.lifetimes).map(|_| Region::Erased)),
                }
            }
            (TypeRef::Path(path), TyKind::Dynamic(object))
                if matches!(
                    self.items.resolve(self.module, path, crate::Ns::Types),
                    Ok(crate::Resolved::Def(crate::Def::Trait(_)))
                ) =>
            {
                let start = out.len();
                out.push(self.omitted_object_bound(enclosing));
                self.object_arguments(path, &[], object, out);
                let last = path.segments.len().saturating_sub(1);
                let range = path.range(last, TextRange::default());
                self.default_object_bound(object, range, &mut out[start..]);
            }
            (TypeRef::Path(path), _) => self.path(path, ty, out),
            (TypeRef::Infer, _) => {
                out.extend(std::iter::repeat_n(Region::Erased, slots(self.items, ty)))
            }
            _ => {}
        }
    }

    /// An omitted object bound is that of the reference it is behind, or
    /// `'static` elsewhere, unless its trait decides it.
    fn omitted_object_bound(&self, enclosing: Option<Region>) -> Region {
        enclosing.unwrap_or(if self.infer_objects {
            Region::Erased
        } else {
            Region::Static
        })
    }

    /// Replace the omitted bound that starts `row` by the one the principal
    /// trait's `Self` bounds decide, once its lifetime arguments are known.
    fn default_object_bound(&mut self, object: crate::DynTy, range: TextRange, row: &mut [Region]) {
        match object_default_lifetime(self.items, object.trait_) {
            Ok(Some(Region::Param(i))) if object.quantified.is_none() => {
                if let Some(&r) = row.get(1 + i as usize) {
                    row[0] = r;
                }
            }
            Ok(Some(Region::Static)) => row[0] = Region::Static,
            Ok(_) => {}
            Err(()) => self
                .errors
                .push((range, "ambiguous object lifetime bound".into())),
        }
    }

    fn object_arguments(
        &mut self,
        path: &Path,
        names: &[Symbol],
        object: crate::DynTy,
        out: &mut Vec<Region>,
    ) {
        if let Some(signature) = object.quantified_signature() {
            if let Some((params, _)) = crate::objects::quantified_type_ref(self.items, path, object)
            {
                self.fn_ptr(
                    names,
                    &params,
                    &TypeRef::Tuple(Box::default()),
                    signature,
                    out,
                );
            } else {
                self.errors.push((
                    path.range(path.segments.len().saturating_sub(1), TextRange::default()),
                    "quantified object argument regions are not represented".into(),
                ));
            }
            return;
        }
        if crate::fn_trait_kind(self.items, object.trait_).is_some() {
            if let Some(signature) = object.callable_signature() {
                if let Some(TypeRef::FnPtr {
                    bound_lifetimes,
                    params,
                    ret,
                    ..
                }) = crate::objects::callable_type_ref(path, names)
                {
                    self.fn_ptr(&bound_lifetimes, &params, &ret, signature, out);
                } else {
                    out.extend(std::iter::repeat_n(
                        Region::Erased,
                        slots(self.items, Ty::new(TyKind::FnPtr(signature))),
                    ));
                }
            } else {
                for &output in object.assoc_tys {
                    out.extend(std::iter::repeat_n(
                        Region::Erased,
                        slots(self.items, output),
                    ));
                }
            }
            return;
        }
        let start = out.len();
        let last = path.segments.len().saturating_sub(1);
        if !self.in_impl_header && path.args(last).is_none_or(|args| args.lifetimes.is_empty()) {
            let count = self.items.traits[object.trait_].generics.lifetimes.len();
            self.lifetime_args(path, "trait", count, out);
        } else {
            self.trait_lifetimes(path, object.trait_, self.in_impl_header, out);
        }
        let owner = out[start..].to_vec();
        let mut rows = Vec::new();
        let arguments = path.args(path.segments.len().saturating_sub(1));
        for (i, &ty) in object.args.iter().enumerate() {
            let start = out.len();
            if let Some(written) = arguments.and_then(|args| args.types.get(i)) {
                self.walk(written, ty, out);
            } else {
                out.extend(std::iter::repeat_n(Region::Erased, slots(self.items, ty)));
                if slots(self.items, ty) != 0 {
                    self.errors.push((
                        path.ranges.first().copied().unwrap_or_default(),
                        "object argument region rows are not supported yet".into(),
                    ));
                }
            }
            rows.push(out[start..].into());
        }
        let inherited = object::object_equalities(
            self.items,
            crate::TraitRef {
                trait_: object.trait_,
                name: object.name,
                args: object.args,
            },
            &owner,
            &rows,
        );
        // Names follow the declaring-trait order, not written equality order.
        for ((&owner, &name), &ty) in object
            .assoc_traits
            .iter()
            .zip(object.assoc_names)
            .zip(object.assoc_tys)
        {
            let unique_name = object.assoc_names.iter().filter(|&&n| n == name).count() == 1;
            if let Some(written) = (unique_name || owner == object.trait_)
                .then_some(())
                .and_then(|()| {
                    arguments
                        .and_then(|args| args.bindings.iter().find(|binding| binding.name == name))
                })
            {
                self.walk(&written.ty, ty, out);
            } else if let Some((_, row)) = inherited.as_ref().and_then(|rows| {
                rows.iter().find(|(projection, _)| {
                    projection.alias.trait_ == owner && projection.alias.name == name
                })
            }) {
                out.extend_from_slice(row);
            } else {
                out.extend(std::iter::repeat_n(Region::Erased, slots(self.items, ty)));
                if slots(self.items, ty) != 0 {
                    self.errors.push((
                        path.ranges.first().copied().unwrap_or_default(),
                        "object equality region rows are not supported yet".into(),
                    ));
                }
            }
        }
    }

    /// Bound lifetimes belong to the pointer signature. Only free lifetimes
    /// and captured generic storage contribute slots to the containing value.
    fn fn_ptr(
        &mut self,
        names: &[Symbol],
        params: &[TypeRef],
        ret: &TypeRef,
        sig: crate::FnSigTy,
        out: &mut Vec<Region>,
    ) {
        // Binders in signatures are checked where they are lowered.
        if self.body {
            let mut written = Vec::new();
            params
                .iter()
                .chain([ret])
                .for_each(|ty| lifetimes_in(ty, &mut written));
            for &name in names {
                if self.names.contains(&Some(name)) || self.late_names.iter().any(|n| n.0 == name) {
                    let range = written.iter().find(|l| l.name == name).map(|l| l.range);
                    self.errors.push((
                        range.unwrap_or_default(),
                        format!("lifetime name `{name}` shadows a lifetime name that is already in scope"),
                    ));
                }
            }
        }
        let description = crate::fn_regions::describe(
            self.items,
            crate::fn_regions::Scope {
                module: self.module,
                self_impl: self.scope.self_impl,
                defaults: self.scope.defaults,
            },
            names,
            params,
            ret,
            sig,
            &mut self.errors,
        );
        for lifetime in description.free {
            out.push(self.named(lifetime));
        }
        for (written, ty) in description.captures {
            out.extend(self.regions(&written, ty));
        }
    }

    fn path(&mut self, path: &Path, ty: Ty, out: &mut Vec<Region>) {
        let infer_arguments = std::mem::take(&mut self.infer_root_type_arguments)
            && path.qself.is_none()
            && path.args(path.segments.len().saturating_sub(1)).is_none();
        // A named alias can resolve to a projection whose input row grows
        // after substitution. Walk the alias arguments in its own declaration
        // scope, rather than interpret its spelling as a qualified projection.
        if path.qself.is_none()
            && matches!(ty.kind(), TyKind::Alias(_))
            && !(path.segments.len() == 1 && self.scope.generics.contains(&path.segments[0]))
        {
            let alias = match self.items.resolve(self.module, path, Ns::Types) {
                Ok(Resolved::Def(Def::TypeAlias(id))) => Some(id),
                Err(flux_hir::def_map::ResolveError::Private {
                    resolved: Resolved::Def(Def::TypeAlias(id)),
                    ..
                }) => Some(id),
                _ => None,
            };
            if let Some(id) = alias {
                self.alias(path, id, ty, infer_arguments, out);
                return;
            }
        }
        if path.qself.is_some()
            && let Some(sigs) = self.signatures
        {
            let raw = self
                .inferred_root_alias
                .take()
                .map(Ty::alias)
                .unwrap_or_else(|| {
                    crate::resolve_type(
                        self.items,
                        self.module,
                        &TypeRef::Path(path.clone()),
                        self.scope,
                        path.range(0, TextRange::default()),
                        &mut Vec::new(),
                    )
                });
            let raw = match raw.kind() {
                TyKind::Alias(alias) if self.body && raw != ty => {
                    Ty::alias(self.normalize_written_projection_inputs(path, sigs, alias))
                }
                _ => raw,
            };
            if self.body
                && let TyKind::Alias(alias) = raw.kind()
                && raw != ty
                && selected::closed_type_projection(self.items, sigs, alias, ty)
            {
                let mut inputs = Vec::new();
                self.projection_inputs(path, alias, &mut inputs);
                if inputs.len() == alias.family_lifetimes as usize {
                    return;
                }
            }
            if self.body
                && let TyKind::Alias(alias) = raw.kind()
                && raw != ty
                && selected::generic_zero_row_projection(
                    self.items,
                    sigs,
                    alias,
                    ty,
                    self.scope,
                    self.caller_projections,
                )
            {
                let mut inputs = Vec::new();
                self.projection_inputs(path, alias, &mut inputs);
                if inputs.is_empty() {
                    return;
                }
            }
            if let TyKind::Alias(alias) = raw.kind()
                && raw != ty
                && !has_declared_projection_inputs(alias)
                && alias.args.iter().all(|&input| {
                    slots(self.items, input) == 0 && !input.has_aliases() && !input.has_opaques()
                })
                && slots(self.items, ty) == 0
                && !ty.has_aliases()
                && !ty.has_opaques()
                && self
                    .caller_projections
                    .iter()
                    .any(|p| p.alias == alias && p.ty == ty)
                && self.scope.bounds.contains(&crate::Predicate {
                    self_ty: alias.args[0],
                    trait_ref: crate::TraitRef {
                        trait_: alias.trait_,
                        name: alias.trait_name,
                        args: &alias.args[1..],
                    },
                })
            {
                // This exact caller equality supplies the abstract output type;
                // no impl or output lifetime is inferred from empty input rows.
                // A type parameter remains a parameter after this substitution.
                let mut inputs = Vec::new();
                self.projection_inputs(path, alias, &mut inputs);
                if inputs.is_empty() {
                    return;
                }
            }
            if let TyKind::Alias(alias) = raw.kind()
                && (!has_declared_projection_inputs(alias)
                    || (self.body && is_closed_region_free(self.items, ty)))
                && flux_solve::traits::normalize(self.items, sigs, &[], raw) == ty
                && raw != ty
            {
                let mut inputs = Vec::new();
                self.projection_inputs(path, alias, &mut inputs);
                let closed = || {
                    selected::closed_projection(
                        self.items,
                        sigs,
                        alias,
                        &inputs,
                        ty,
                        self.scope,
                        self.caller_outlives,
                    )
                };
                let row = if self.body && is_closed_region_free(self.items, ty) {
                    closed()
                } else {
                    selected::projection(self.items, sigs, alias, &inputs).or_else(closed)
                };
                if let Some(row) = row {
                    self.selected_inputs.push((alias, inputs.into()));
                    out.extend(row);
                } else {
                    self.errors.push((
                        path.range(0, TextRange::default()),
                        "selected projection lifetime mapping is not supported yet".into(),
                    ));
                }
                return;
            }
            if raw != ty {
                self.errors.push((
                    path.range(0, TextRange::default()),
                    "selected projection lifetime mapping is not supported yet".into(),
                ));
                return;
            }
        }
        // `Self::Out` can resolve to a projection written in this impl's
        // associated type value. Its input row belongs to that definition.
        // When it still names the impl's own trait projection, use that
        // occurrence's inputs, even if the definition has the same slot count.
        if let TyKind::Alias(output) = ty.kind()
            && path.qself.is_none()
            && let [first, name] = &*path.segments
            && *first == kw::SelfUpper
            && path.args(1).is_none()
            && self.scope.self_types.contains(&(*name, ty))
            && let Some((_, row)) = self
                .self_types
                .iter()
                .find(|(candidate, _)| candidate == name)
            && row.len() == slots(self.items, ty)
        {
            self.check_args(path);
            out.extend_from_slice(row);
            if let Some(selections) = &mut self.selections
                && let Some((_, associated)) = self
                    .self_type_selections
                    .iter()
                    .find(|(candidate, _)| candidate == name)
            {
                // Only replay an input from the associated definition when this
                // occurrence has resolved to that projection already. If the
                // method signature still names its own trait's alias, its input
                // row belongs to that alias.
                selections.extend(
                    associated
                        .iter()
                        .filter(|selection| {
                            selection.alias == output
                                && selection.qualified
                                && !has_declared_projection_inputs(selection.alias)
                                && selection.args.iter().any(|row| !row.is_empty())
                        })
                        .cloned()
                        .map(|mut selection| {
                            selection.qualified = false;
                            selection
                        }),
                );
            }
            return;
        }
        if let TyKind::Alias(alias) = ty.kind()
            && has_projection_inputs(self.items, alias)
        {
            let start = out.len();
            self.projection_inputs(path, alias, out);
            if out.len() - start != slots(self.items, ty) {
                self.errors.push((
                    path.range(0, TextRange::default()),
                    "projection lifetime inputs do not match this occurrence".into(),
                ));
                return;
            }
            if (!self.qualified_legacy_selections || !has_declared_projection_inputs(alias))
                && let Some(selections) = self.selections.as_mut()
            {
                let row = &out[start..];
                let mut offset = alias.owner_lifetimes as usize;
                let args = alias
                    .args
                    .iter()
                    .map(|&ty| {
                        let len = slots(self.items, ty);
                        let regions = row[offset..offset + len].into();
                        offset += len;
                        regions
                    })
                    .collect();
                selections.push(ProjectionSelection {
                    alias,
                    qualified: path.qself.is_some(),
                    lifetimes: row[..alias.owner_lifetimes as usize].into(),
                    args,
                });
            }
            return;
        }
        if self.body && path.qself.is_some() {
            let mut found = Vec::new();
            lifetimes_in(&TypeRef::Path(path.clone()), &mut found);
            if let Some(l) = found.iter().find(|l| !l.is_anonymous()) {
                self.errors
                    .push((l.range, BODY_PROJECTION_LIFETIMES.to_owned()));
            }
        }
        if let TyKind::Alias(alias) = ty.kind()
            && self.selections.is_some()
            && (!self.qualified_legacy_selections || path.qself.is_some())
        {
            // Missing syntax-to-slot mappings stay unknown. In particular,
            // never recover Self's lifetimes by comparing erased types: an
            // explicitly written instance may have different lifetimes.
            let mut args: Vec<Box<[Region]>> = alias
                .args
                .iter()
                .map(|&t| vec![Region::Erased; slots(self.items, t)].into())
                .collect();
            if let Some(q) = &path.qself {
                args[0] = self.regions(&q.ty, alias.args[0]);
            } else if path.segments.first() == Some(&kw::SelfUpper)
                && let Some(regions) = self.self_regions
            {
                args[0] = regions.into();
            }
            self.selections.as_mut().unwrap().push(ProjectionSelection {
                alias,
                qualified: path.qself.is_some(),
                lifetimes: Box::default(),
                args: args.into(),
            });
        }
        if matches!(ty.kind(), TyKind::Param(_) | TyKind::Alias(_)) {
            self.check_args(path);
            return;
        }
        // `Self::Out` or `<Self as Tr>::Out`, which the type resolved to
        // the block's own (otherwise it is an associated type).
        let is_self = |p: &Path| p.as_name() == Some(kw::SelfUpper);
        let own = match (&path.qself, &*path.segments) {
            (None, [first, name]) if *first == kw::SelfUpper => Some(*name),
            (Some(q), [name]) if matches!(&q.ty, TypeRef::Path(p) if is_self(p)) => Some(*name),
            _ => None,
        };
        if path.qself.is_none() && own.is_some_and(|name| self.unmapped_self_types.contains(&name))
        {
            self.errors.push((
                path.range(0, TextRange::default()),
                "regions in inherited associated types are not supported for this impl".into(),
            ));
            return;
        }
        if let Some(name) = own
            && let Some((_, regions)) = self.self_types.iter().find(|(n, _)| *n == name)
        {
            self.check_args(path);
            out.extend_from_slice(regions);
            if self.scope.self_types.contains(&(name, ty))
                && let Some(selections) = &mut self.selections
                && let Some((_, associated)) =
                    self.self_type_selections.iter().find(|(n, _)| *n == name)
            {
                // The spelling expands to the associated definition, which
                // also supplies the input rows for its nested projections.
                selections.extend(inherited_region_selections(associated));
            }
            return;
        }
        if path.qself.is_none()
            && let Some(name) = own
            && let Some((_, regions)) = self.inherited_self_types.iter().find(|(n, _)| *n == name)
        {
            self.check_args(path);
            out.extend_from_slice(regions);
            return;
        }
        let resolved = match self.items.resolve(self.module, path, Ns::Types) {
            Ok(r) => r,
            Err(flux_hir::def_map::ResolveError::Private { resolved, .. }) => resolved,
            Err(_) => {
                if self.body && path.qself.is_none() {
                    let mut found = Vec::new();
                    lifetimes_in(&TypeRef::Path(path.clone()), &mut found);
                    if let Some(l) = found.iter().find(|l| !l.is_anonymous()) {
                        self.errors
                            .push((l.range, BODY_PROJECTION_LIFETIMES.to_owned()));
                    }
                    // A name this walk cannot find, such as one a block
                    // imports. Type checking found it, so its slots are inferred.
                    out.resize(out.len() + slots(self.items, ty), Region::Erased);
                }
                return;
            }
        };
        let last = path.segments.len().saturating_sub(1);
        let args = path.args(last);
        match resolved {
            Resolved::SelfType => {
                if let Some(regions) = self.self_regions {
                    out.extend_from_slice(regions);
                }
                if let Some(selections) = &mut self.selections {
                    selections.extend(inherited_region_selections(self.self_selections));
                }
            }
            Resolved::Def(Def::Struct(id)) => {
                let def = &self.items.structs[id];
                let kind = if def.is_enum() { "enum" } else { "struct" };
                let want = def.generics.lifetimes.len();
                let start = out.len();
                self.lifetime_args(path, kind, want, out);
                let lifetimes = out[start..].to_vec();
                if let TyKind::Adt(_, types) = ty.kind() {
                    let mut type_regions = Vec::new();
                    for (i, &t) in types.iter().enumerate() {
                        let mut regions = Vec::new();
                        if let Some(written) = args.and_then(|a| a.types.get(i)) {
                            self.type_argument_regions(
                                written,
                                t,
                                &def.generics,
                                i,
                                &lifetimes,
                                &mut regions,
                            );
                        } else if !infer_arguments
                            && let Some(default) =
                                def.generics.params.get(i).and_then(|p| p.default.as_ref())
                            && !def.generics.params[i].is_const()
                        {
                            regions = self.default_regions(
                                def.loc.module,
                                &def.generics,
                                default,
                                &lifetimes,
                                &type_regions,
                                Some(&types[..i]),
                            );
                        }
                        regions.resize(slots(self.items, t), Region::Erased);
                        out.extend_from_slice(&regions);
                        type_regions.push(regions);
                    }
                }
            }
            Resolved::Def(Def::TypeAlias(id)) => self.alias(path, id, ty, infer_arguments, out),
            _ => self.check_args(path),
        }
    }

    /// A direct object argument inherits an explicit bound on the containing
    /// type's parameter. This is distinct from inference in an unbounded Box.
    fn type_argument_regions(
        &mut self,
        written: &TypeRef,
        ty: Ty,
        generics: &flux_hir::Generics,
        index: usize,
        lifetimes: &[Region],
        out: &mut Vec<Region>,
    ) {
        let previous = self.ref_region.take();
        if let TypeRef::Dyn(object) = written
            && object.lifetime.is_none()
            && let Some(parameter) = generics.params.get(index)
        {
            let mut bounds = Vec::new();
            for bound in &generics.type_outlives {
                if matches!(&bound.ty,TypeRef::Path(path) if path.as_name()==Some(parameter.name))
                    && !bounds
                        .iter()
                        .any(|l: &LifetimeRef| l.name == bound.lifetime.name)
                {
                    bounds.push(bound.lifetime);
                }
            }
            if bounds.iter().any(|bound| bound.is_static()) {
                self.ref_region = Some(Region::Static);
            } else if let [bound] = bounds.as_slice() {
                let region = generics
                    .lifetimes
                    .iter()
                    .position(|l| l.name == bound.name)
                    .and_then(|i| lifetimes.get(i))
                    .copied()
                    .unwrap_or(Region::Erased);
                if region == Region::Erased {
                    self.errors.push((
                        object.range,
                        "inferred containing-type object lifetimes are not supported yet".into(),
                    ));
                }
                self.ref_region = Some(region);
            } else if !bounds.is_empty() && !self.infer_objects {
                self.errors
                    .push((object.range, "ambiguous object lifetime bound".into()));
            }
        }
        self.walk(written, ty, out);
        self.ref_region = previous;
    }

    pub(crate) fn add_projection_bounds(&mut self, generics: &Generics) {
        for predicate in &generics.predicates {
            let mut scratch = Vec::new();
            let subject = crate::resolve_type(
                self.items,
                self.module,
                &predicate.ty,
                self.scope,
                predicate.ty_range,
                &mut scratch,
            );
            if let (Some(trait_), _) = self.items.resolve_trait(self.module, &predicate.bound) {
                self.add_projection_owner(subject, trait_, &predicate.bound);
            }
        }
    }

    fn add_trait_projection_bounds(&mut self, owner: flux_hir::TraitId) {
        let declaration = &self.items.traits[owner];
        let subject = Ty::param(0, kw::SelfUpper);
        self.in_module(declaration.loc.module, |walker| {
            for bound in &declaration.supertraits {
                if let (Some(trait_), _) = walker.items.resolve_trait(walker.module, bound) {
                    walker.add_projection_owner(subject, trait_, bound);
                }
            }
        });
    }

    fn add_projection_owner(
        &mut self,
        subject: Ty,
        trait_: flux_hir::TraitId,
        bound: &flux_hir::Bound,
    ) {
        self.projection_owners.push(ProjectionOwner {
            subject,
            trait_,
            module: self.module,
            bound: bound.clone(),
        });
    }

    fn in_module<T>(&mut self, module: ModuleId, f: impl FnOnce(&mut Self) -> T) -> T {
        let previous = std::mem::replace(&mut self.module, module);
        let value = f(self);
        self.module = previous;
        value
    }

    /// A selected input contributes the regions of its output, after its own
    /// occurrence has been checked. Normalize through written wrappers so
    /// `projection_inputs` can walk each original spelling with the
    /// corresponding normalized type.
    fn normalize_written_projection_inputs(
        &self,
        path: &Path,
        sigs: &Signatures,
        alias: crate::AliasTy,
    ) -> crate::AliasTy {
        let Some(qself) = &path.qself else {
            return alias;
        };
        if !alias
            .args
            .iter()
            .chain(alias.family_args)
            .any(|ty| ty.has_aliases())
        {
            return alias;
        }
        let owner = qself.trait_.as_ref().filter(|_| !qself.associated_bound);
        let owner_args = owner.and_then(|path| path.args(path.segments.len().saturating_sub(1)));
        let family_args = path.args(path.segments.len().saturating_sub(1));
        let normalize = |ty: Ty, written: Option<&TypeRef>| {
            written.map_or(ty, |written| {
                self.normalize_written_projection_input(sigs, written, ty)
            })
        };
        let self_ty = normalize(alias.args[0], Some(&qself.ty));
        let args =
            std::iter::once(self_ty).chain(alias.args[1..].iter().enumerate().map(|(i, &ty)| {
                let written = owner_args.and_then(|args| args.types.get(i));
                if written.is_none()
                    && self_ty != alias.args[0]
                    && ty == alias.args[0]
                    && owner.is_some()
                    && resolve::trait_default_self(self.items, alias.trait_, i)
                {
                    self_ty
                } else {
                    normalize(ty, written)
                }
            }));
        crate::AliasTy {
            args: Ty::list(&args.collect::<Vec<_>>()),
            family_args: Ty::list(
                &alias
                    .family_args
                    .iter()
                    .enumerate()
                    .map(|(i, &ty)| normalize(ty, family_args.and_then(|args| args.types.get(i))))
                    .collect::<Vec<_>>(),
            ),
            ..alias
        }
    }

    fn normalize_written_projection_input(
        &self,
        sigs: &Signatures,
        written: &TypeRef,
        ty: Ty,
    ) -> Ty {
        if !ty.has_aliases() {
            return ty;
        }
        match (written, ty.kind()) {
            (TypeRef::Path(path), _) if path.qself.is_some() => {
                flux_solve::traits::normalize(self.items, sigs, &[], ty)
            }
            (TypeRef::Ref { pointee, .. }, TyKind::Ref(mutability, inner)) => Ty::new(TyKind::Ref(
                mutability,
                self.normalize_written_projection_input(sigs, pointee, inner),
            )),
            _ => ty,
        }
    }

    /// Resolve a projection's inputs from this exact syntax occurrence. Never
    /// infer trait lifetimes by comparing only erased self/argument types.
    fn projection_inputs(&mut self, path: &Path, alias: crate::AliasTy, out: &mut Vec<Region>) {
        let owner_path = path
            .qself
            .as_ref()
            .and_then(|q| q.trait_.as_ref())
            .filter(|owner| {
                self.items
                    .resolve_trait(
                        self.module,
                        &flux_hir::Bound {
                            path: (*owner).clone(),
                            bound_lifetimes: Box::default(),
                            range: TextRange::default(),
                        },
                    )
                    .0
                    == Some(alias.trait_)
            })
            .map(|path| (self.module, path.clone()));
        let explicit_owner = owner_path.is_some();
        let candidates: Vec<_> = self
            .projection_owners
            .iter()
            .filter(|owner| {
                owner.subject == alias.args[0]
                    && owner.trait_ == alias.trait_
                    // An inferred occurrence can instantiate a higher-ranked
                    // bound, but its binder is not a named body lifetime.
                    && (!self.infer_unknown_owners || owner.bound.bound_lifetimes.is_empty())
            })
            .map(|owner| (owner.module, &owner.bound.path))
            .collect();
        let owner_path = owner_path.or_else(|| {
            if candidates.windows(2).all(|pair| pair[0] == pair[1]) {
                candidates
                    .first()
                    .map(|&(module, path)| (module, path.clone()))
            } else {
                None
            }
        });
        let written_self = match &path.qself {
            Some(q) => matches!(&q.ty, TypeRef::Path(p) if p.as_name() == Some(kw::SelfUpper)),
            None => path.segments.first() == Some(&kw::SelfUpper),
        };
        let reuse_self_owner = !explicit_owner
            && written_self
            && self.scope.self_ty == Some(alias.args[0])
            && self
                .self_projection_owner
                .as_ref()
                .is_some_and(|(trait_, lifetimes)| {
                    *trait_ == alias.trait_ && lifetimes.len() == alias.owner_lifetimes as usize
                });
        let inherited = if owner_path.is_none() && !reuse_self_owner {
            self.inherited_projection_inputs(alias)
        } else {
            None
        };
        if alias.owner_lifetimes != 0 {
            if reuse_self_owner && let Some((_, lifetimes)) = &self.self_projection_owner {
                // An implicit Self owner reuses the resolved impl header.
                // In particular, its anonymous lifetime is not elided again
                // under an associated output or method return's elision scope.
                out.extend(lifetimes.iter().copied());
            } else if let Some((lifetimes, _)) = &inherited {
                out.extend(lifetimes.iter().copied());
            } else if let Some((module, owner)) = &owner_path {
                self.in_module(*module, |walker| {
                    if explicit_owner {
                        // A qualified projection is a type occurrence. Its
                        // omitted lifetime participates in type elision,
                        // including the output of a parenthesized Fn bound.
                        walker.lifetime_args(owner, "trait", alias.owner_lifetimes as usize, out);
                    } else {
                        walker.trait_lifetimes(owner, alias.trait_, false, out);
                    }
                });
            } else if let Some((trait_, lifetimes)) = &self.self_projection_owner
                && *trait_ == alias.trait_
                && self.scope.self_ty == Some(alias.args[0])
                && lifetimes.len() == alias.owner_lifetimes as usize
            {
                out.extend(lifetimes.iter().copied());
            } else if self.infer_unknown_owners {
                out.extend(std::iter::repeat_n(
                    Region::Erased,
                    alias.owner_lifetimes as usize,
                ));
            } else {
                self.errors.push((
                    path.range(0, TextRange::default()),
                    "projection owner lifetimes are not represented at this occurrence".into(),
                ));
                out.extend(std::iter::repeat_n(
                    Region::Erased,
                    alias.owner_lifetimes as usize,
                ));
            }
        }
        let self_ty = alias.args[0];
        let self_start = out.len();
        if let Some(qself) = &path.qself {
            self.walk(&qself.ty, self_ty, out);
        } else if path.segments.first() == Some(&kw::SelfUpper) {
            if let Some(regions) = self.self_regions {
                out.extend(regions.iter().copied());
            } else {
                out.extend(std::iter::repeat_n(
                    Region::Erased,
                    slots(self.items, self_ty),
                ));
            }
        } else {
            // A generic Self has no own slots; a concrete written self needs
            // its syntax table and cannot borrow a different bound's table.
            out.extend(std::iter::repeat_n(
                Region::Erased,
                slots(self.items, self_ty),
            ));
        }
        let self_regions = out[self_start..].to_vec();
        let header_args = self
            .self_projection_args
            .filter(|args| reuse_self_owner && args.types == &alias.args[1..]);
        for (index, &ty) in alias.args.iter().skip(1).enumerate() {
            if let Some(row) = header_args.and_then(|args| args.rows.get(index)) {
                out.extend(row.iter().copied());
            } else if let Some((module, written)) =
                owner_path.as_ref().and_then(|(module, path)| {
                    let written = path
                        .args(path.segments.len().saturating_sub(1))?
                        .types
                        .get(index)?;
                    Some((*module, written))
                })
            {
                self.in_module(module, |walker| walker.walk(written, ty, out));
            } else if owner_path.is_some()
                && ty == self_ty
                && resolve::trait_default_self(self.items, alias.trait_, index)
            {
                // An omitted `Rhs = Self` repeats this occurrence's regions,
                // including explicit lifetimes on the qualified Self type.
                out.extend(self_regions.iter().copied());
            } else if let Some(row) = inherited
                .as_ref()
                .and_then(|(_, arguments)| arguments.get(index))
                .filter(|row| row.len() == slots(self.items, ty))
            {
                out.extend(row.iter().copied());
            } else {
                out.extend(std::iter::repeat_n(Region::Erased, slots(self.items, ty)));
            }
        }
        self.lifetime_args(
            path,
            "associated type",
            alias.family_lifetimes as usize,
            out,
        );
        let last = path.segments.len().saturating_sub(1);
        for (index, &ty) in alias.family_args.iter().enumerate() {
            if let Some(written) = path.args(last).and_then(|a| a.types.get(index)) {
                self.walk(written, ty, out);
            } else {
                out.extend(std::iter::repeat_n(Region::Erased, slots(self.items, ty)));
            }
        }
    }

    fn set_impl_projection_owner(
        &mut self,
        trait_ref: crate::TraitRef,
        lifetimes: &[Region],
        args: &'a [Box<[Region]>],
    ) {
        self.self_projection_owner = Some((trait_ref.trait_, lifetimes.into()));
        self.self_projection_args = Some(ProjectionArgumentRows {
            types: trait_ref.args,
            rows: args,
        });
    }

    fn inherited_projection_inputs(
        &mut self,
        alias: crate::AliasTy,
    ) -> Option<object::ProjectionInputs> {
        if self.inherited_projection_stack.contains(&alias)
            || self.inherited_projection_stack.len() >= 64
        {
            return None;
        }
        self.inherited_projection_stack.push(alias);
        let result = (|| {
            let sources: Vec<_> = self
                .projection_owners
                .iter()
                .filter(|owner| {
                    owner.subject == alias.args[0]
                        && owner.trait_ != alias.trait_
                        && owner.bound.bound_lifetimes.is_empty()
                })
                .cloned()
                .collect();
            let target = crate::TraitRef {
                trait_: alias.trait_,
                name: alias.trait_name,
                args: Ty::list(&alias.args[1..]),
            };
            let mut found = None;
            for ProjectionOwner {
                subject,
                trait_,
                module,
                bound,
            } in sources
            {
                let input = self.in_module(module, |walker| {
                    let mut errors = Vec::new();
                    let (principal, _) = crate::traits::resolve_bound(
                        walker.items,
                        module,
                        &bound,
                        subject,
                        walker.scope,
                        &mut errors,
                    )?;
                    if !errors.is_empty() {
                        return None;
                    }
                    let mut lifetimes = Vec::new();
                    walker.trait_lifetimes(&bound.path, trait_, false, &mut lifetimes);
                    let written = bound.path.args(bound.path.segments.len().saturating_sub(1));
                    let mut rows = Vec::new();
                    for (index, &ty) in principal.args.iter().enumerate() {
                        if let Some(written) = written.and_then(|args| args.types.get(index)) {
                            rows.push(walker.regions(written, ty));
                        } else if slots(walker.items, ty) == 0 {
                            rows.push(Box::default());
                        } else {
                            return None;
                        }
                    }
                    object::inherited_inputs(
                        walker.items,
                        subject,
                        principal,
                        &lifetimes,
                        &rows,
                        target,
                    )
                });
                let Some(input) = input else {
                    continue;
                };
                if found.as_ref().is_some_and(|previous| previous != &input) {
                    return None;
                }
                found = Some(input);
            }
            found
        })();
        self.inherited_projection_stack.pop();
        result
    }

    /// The lifetime arguments of `path`, a `kind` with `want` lifetime
    /// parameters: those written, or elided ones.
    fn lifetime_args(&mut self, path: &Path, kind: &str, want: usize, out: &mut Vec<Region>) {
        let last = path.segments.len().saturating_sub(1);
        let whole = path.ranges.get(last).copied().unwrap_or_default();
        let written: &[LifetimeRef] = path.args(last).map_or(&[], |a| &a.lifetimes);
        if written.is_empty() {
            // rustc points after the name, where they would go.
            let at = match path.args(last) {
                Some(args) => TextRange::new(args.range.start(), args.range.start() + 1),
                None => path.range(last, whole),
            };
            // An impl header may elide `&T` and `'_`, but not a path's
            // lifetime arguments (E0726).
            if self.in_impl_header && want != 0 {
                self.errors.push((
                    whole,
                    "implicit elided lifetime not allowed here".to_owned(),
                ));
                out.extend(std::iter::repeat_n(Region::Erased, want));
                return;
            }
            for _ in 0..want {
                let r = self.elide(at);
                out.push(r);
            }
            return;
        }
        if written.len() != want {
            let verb = if written.len() == 1 { "was" } else { "were" };
            let plural = |n: usize| if n == 1 { "" } else { "s" };
            self.errors.push((
                path.range(last, whole),
                format!(
                    "{kind} takes {want} lifetime argument{} but {} lifetime argument{} {verb} supplied",
                    plural(want),
                    written.len(),
                    plural(written.len())
                ),
            ));
            out.extend(std::iter::repeat_n(Region::Erased, want));
            return;
        }
        for &l in written {
            let r = self.named(l);
            out.push(r);
        }
    }

    /// Resolve a trait path against its declaration rather than erased types.
    /// Omission is forbidden in impl headers; bounds require named arguments.
    fn trait_lifetimes(
        &mut self,
        path: &Path,
        trait_: flux_hir::TraitId,
        header: bool,
        out: &mut Vec<Region>,
    ) {
        let want = self.items.traits[trait_].generics.lifetimes.len();
        let last = path.segments.len().saturating_sub(1);
        let written = path.args(last).map_or(&[][..], |a| &a.lifetimes);
        if want != 0 && written.is_empty() {
            if self.body && self.infer_unknown_owners && !header {
                out.extend(std::iter::repeat_n(Region::Erased, want));
                return;
            }
            let at = path.ranges.get(last).copied().unwrap_or_default();
            self.errors.push((
                at,
                if header {
                    "implicit elided lifetime not allowed here"
                } else {
                    "missing lifetime specifier"
                }
                .to_owned(),
            ));
            out.extend(std::iter::repeat_n(Region::Erased, want));
            return;
        }
        // Resolve names even when arity is wrong, so undeclared names are
        // never hidden behind an argument-count diagnostic.
        if written.len() != want {
            for &l in written {
                self.named(l);
            }
        }
        self.lifetime_args(path, "trait", want, out);
    }

    /// Lifetime arguments where there are no lifetime parameters
    /// (E0107), and those in the type arguments, checked.
    fn check_args(&mut self, path: &Path) {
        for (i, args) in path.args.iter().enumerate() {
            let Some(args) = args else { continue };
            if let Some(&first) = args.lifetimes.first() {
                let n = args.lifetimes.len();
                let what = if i + 1 == path.segments.len() {
                    "type"
                } else {
                    "item"
                };
                self.errors.push((
                    first.range,
                    format!(
                        "{what} takes 0 lifetime arguments but {n} lifetime argument{} {} supplied",
                        if n == 1 { "" } else { "s" },
                        if n == 1 { "was" } else { "were" }
                    ),
                ));
            }
            self.check_written(args);
        }
    }

    /// The lifetimes written in `args`' types, without types to match:
    /// each must be in scope.
    fn check_written(&mut self, args: &GenericArgs) {
        let mut found = Vec::new();
        for t in args.types.iter() {
            lifetimes_in(t, &mut found);
        }
        for l in found {
            if !l.is_anonymous() {
                self.named(l);
            }
        }
    }

    /// Instantiate an omitted struct/alias default in its declaration scope.
    /// A default may carry declared lifetimes or repeat an earlier type's slots.
    fn default_regions(
        &mut self,
        module: ModuleId,
        params: &flux_hir::Generics,
        (written, range): &(TypeRef, TextRange),
        lifetimes: &[Region],
        types: &[Vec<Region>],
        actual: Option<&[Ty]>,
    ) -> Vec<Region> {
        let recipe = default_region_recipe(
            self.items,
            module,
            params,
            written,
            *range,
            self.scope,
            &mut self.errors,
        );
        self.instantiate_default_regions(recipe, lifetimes, types, actual)
    }

    fn instantiate_default_regions(
        &mut self,
        (generic, table, selections): (Ty, Box<[Region]>, Vec<ProjectionSelection>),
        lifetimes: &[Region],
        types: &[impl AsRef<[Region]>],
        actual: Option<&[Ty]>,
    ) -> Vec<Region> {
        let mut map = |r| match r {
            Region::Param(i) => lifetimes.get(i as usize).copied().unwrap_or(Region::Erased),
            r => r,
        };
        let args = |j: u32| {
            types
                .get(j as usize)
                .map_or_else(Vec::new, |row| row.as_ref().to_vec())
        };
        let mut out = Vec::new();
        instantiate(self.items, generic, &table, &mut map, &args, &mut out);
        if let Some(actual) = actual {
            self.append_substituted_selections(selections, actual, &mut map, &args);
        }
        out
    }

    fn append_substituted_selections(
        &mut self,
        selections: Vec<ProjectionSelection>,
        actual: &[Ty],
        map: &mut impl FnMut(Region) -> Region,
        args: &impl Fn(u32) -> Vec<Region>,
    ) {
        let Some(target) = &mut self.selections else {
            return;
        };
        for mut selection in selections {
            let rows = selection
                .alias
                .args
                .iter()
                .zip(&selection.args)
                .map(|(&ty, row)| {
                    let mut mapped = Vec::new();
                    instantiate(self.items, ty, row, map, args, &mut mapped);
                    mapped.into_boxed_slice()
                })
                .collect();
            for lifetime in &mut selection.lifetimes {
                *lifetime = map(*lifetime);
            }
            selection.alias = selection.alias.map_args(|ty| ty.subst(actual));
            selection.args = rows;
            // The alias or default supplied the spelling. Replay these rows as
            // declaration proofs without consuming a written projection.
            selection.qualified = false;
            target.push(selection);
        }
    }

    /// Type alias `id` named by `path`: its slots with its parameters'
    /// substituted.
    fn alias(
        &mut self,
        path: &Path,
        id: TypeAliasId,
        ty: Ty,
        infer_arguments: bool,
        out: &mut Vec<Region>,
    ) {
        let def = &self.items.type_aliases[id];
        let last = path.segments.len().saturating_sub(1);
        let mut lifetimes = Vec::new();
        self.lifetime_args(
            path,
            "type alias",
            def.generics.lifetimes.len(),
            &mut lifetimes,
        );
        let table = alias_regions_in(
            self.items,
            id,
            self.scope.defaults,
            &mut self.errors,
            self.body,
        );
        let Some(alias_ty) = table.ty else { return };
        // Match against the resolved instance rather than resolving `_` again:
        // an inferred argument's slots must precede the alias's later slots.
        let resolved = type_alias_arguments(alias_ty, ty);
        let mut types: Vec<Vec<Region>> = Vec::new();
        for (i, param) in def.generics.params.iter().enumerate() {
            let mut regions = Vec::new();
            if let Some((written, &range)) = path
                .args(last)
                .and_then(|a| a.types.get(i).zip(a.ranges.get(i)))
            {
                let t = resolved.get(i).copied().flatten().unwrap_or_else(|| {
                    crate::resolve_type(
                        self.items,
                        self.module,
                        written,
                        self.scope,
                        range,
                        &mut Vec::new(),
                    )
                });
                self.type_argument_regions(written, t, &def.generics, i, &lifetimes, &mut regions);
            } else if infer_arguments {
                if let Some(Some(actual)) = resolved.get(i) {
                    regions.resize(slots(self.items, *actual), Region::Erased);
                }
            } else if !param.is_const()
                && let Some(default) = &param.default
            {
                let actual = resolved
                    .get(..i)
                    .and_then(|args| args.iter().copied().collect::<Option<Vec<_>>>());
                regions = self.default_regions(
                    def.loc.module,
                    &def.generics,
                    default,
                    &lifetimes,
                    &types,
                    actual.as_deref(),
                );
            }
            types.push(regions);
        }
        let mut map = |r: Region| match r {
            Region::Param(i) => lifetimes.get(i as usize).copied().unwrap_or(Region::Erased),
            r => r,
        };
        let args = |j: u32| types.get(j as usize).cloned().unwrap_or_default();
        if self.expand_alias_selections && self.selections.is_some() && self.errors.is_empty() {
            // Alias expansion must forward the selected projection's inputs,
            // even when its eventual concrete output has no lifetime slots.
            let names: Vec<_> = def.generics.params.iter().map(|p| p.name).collect();
            let mut nested = Walker::new(
                self.items,
                def.loc.module,
                def.generics
                    .lifetimes
                    .iter()
                    .map(|l| Some(l.name))
                    .collect(),
            );
            nested.scope = TypeScope {
                generics: &names,
                defaults: self.scope.defaults,
                signature_of: Some("type aliases"),
                ..TypeScope::default()
            };
            nested.elided = Elided::Missing(None);
            nested.selections = Some(Vec::new());
            nested.expand_alias_selections = true;
            nested.regions(&def.ty, alias_ty);
            self.errors.append(&mut nested.errors);
            let selections = nested.selections.take().unwrap_or_default();
            if !selections.is_empty() {
                let actual =
                    if let Some(actual) = resolved.iter().copied().collect::<Option<Vec<_>>>() {
                        actual
                    } else {
                        let mut actual = path.args(last).map_or_else(Vec::new, |written| {
                            crate::resolve::resolve_generic_args(
                                self.items,
                                self.module,
                                def.loc.module,
                                &def.generics.params,
                                written,
                                self.scope,
                                &mut self.errors,
                            )
                        });
                        crate::resolve::fill_type_defaults(
                            self.items,
                            Def::TypeAlias(id),
                            &mut actual,
                            self.scope,
                            &mut self.errors,
                        );
                        for (index, known) in resolved.iter().enumerate() {
                            if let (Some(known), Some(argument)) = (known, actual.get_mut(index)) {
                                *argument = *known;
                            }
                        }
                        actual
                    };
                self.append_substituted_selections(selections, &actual, &mut map, &args);
            }
        }
        instantiate(self.items, alias_ty, &table.regions, &mut map, &args, out);
    }
}

/// Recover the resolved parameters of an expanded type alias from its shape.
fn type_alias_arguments(template: Ty, instance: Ty) -> Vec<Option<Ty>> {
    fn bind(template: Ty, instance: Ty, out: &mut Vec<Option<Ty>>) {
        if let TyKind::Param(param) = template.kind() {
            let index = param.index as usize;
            if out.len() <= index {
                out.resize(index + 1, None);
            }
            out[index] = Some(instance);
        } else {
            for (pattern, actual) in template.children().zip(instance.children()) {
                bind(pattern, actual, out);
            }
        }
    }
    let mut args = Vec::new();
    bind(template, instance, &mut args);
    args
}

/// Type alias `id`'s type and slots in terms of its parameters, with the
/// errors in its lifetimes.
pub(crate) fn alias_regions(
    items: &ItemTree,
    id: TypeAliasId,
    defaults: Option<&crate::traits::TraitDefaults>,
    errors: &mut Vec<(TextRange, String)>,
) -> Rc<AliasRegions> {
    alias_regions_in(items, id, defaults, errors, false)
}

fn alias_regions_in(
    items: &ItemTree,
    id: TypeAliasId,
    defaults: Option<&crate::traits::TraitDefaults>,
    errors: &mut Vec<(TextRange, String)>,
    body: bool,
) -> Rc<AliasRegions> {
    if let Some(regions) = alias_cache::regions(items, id, defaults, body) {
        return regions;
    }
    thread_local! {
        static ACTIVE: std::cell::RefCell<Vec<TypeAliasId>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    if ACTIVE.with(|a| a.borrow().contains(&id)) {
        return Rc::default();
    }
    ACTIVE.with(|a| a.borrow_mut().push(id));
    let def: &TypeAlias = &items.type_aliases[id];
    let names: Vec<Option<Symbol>> = def
        .generics
        .lifetimes
        .iter()
        .map(|l| Some(l.name))
        .collect();
    let generics: Vec<Symbol> = def.generics.params.iter().map(|p| p.name).collect();
    let scope = TypeScope {
        generics: &generics,
        defaults,
        signature_of: Some("type aliases"),
        ..TypeScope::default()
    };
    let bounds = crate::traits::resolve_predicates(
        items,
        def.loc.module,
        &def.generics,
        scope,
        &mut Vec::new(),
    );
    let scope = TypeScope {
        bounds: &bounds.predicates,
        ..scope
    };
    let mut scratch = Vec::new();
    let ty = crate::resolve_type(
        items,
        def.loc.module,
        &def.ty,
        scope,
        def.ty_range,
        &mut scratch,
    );
    let mut walker = Walker::new(items, def.loc.module, names);
    walker.scope = scope;
    walker.body = body;
    walker.elided = Elided::Missing(None);
    let regions = walker.regions(&def.ty, ty);
    ACTIVE.with(|a| a.borrow_mut().pop());
    let complete = walker.errors.is_empty() && !ty.has_error();
    errors.append(&mut walker.errors);
    let regions = Rc::new(AliasRegions {
        ty: Some(ty),
        regions,
    });
    if complete {
        alias_cache::insert_regions(items, id, defaults, body, &regions);
    }
    regions
}

/// Whether `name` is a lifetime parameter of a function whose body has
/// the block `module` is, or is in: which an item declared there cannot
/// use (E0401).
fn outer_lifetime(items: &ItemTree, module: ModuleId, name: Symbol) -> bool {
    let mut module = Some(module);
    while let Some(m) = module {
        let data = &items.modules[m];
        module = data.parent;
        let Some(f) = data.block.and_then(|b| b.function) else {
            continue;
        };
        let f = &items.functions[f];
        let owner = items.owner_generics(f.owner);
        if owner
            .into_iter()
            .chain([&f.generics])
            .any(|g| g.lifetimes.iter().any(|l| l.name == name))
        {
            return true;
        }
    }
    false
}

/// The types written directly inside `ty`, as receivers nest them.
fn type_parts(ty: &TypeRef) -> Vec<&TypeRef> {
    match ty {
        TypeRef::Ref { pointee, .. }
        | TypeRef::Ptr { pointee, .. }
        | TypeRef::Array { elem: pointee, .. }
        | TypeRef::Slice(pointee) => vec![pointee],
        TypeRef::Tuple(types) => types.iter().collect(),
        TypeRef::Path(path) => path
            .args
            .iter()
            .flatten()
            .flat_map(|args| &args.types)
            .collect(),
        _ => Vec::new(),
    }
}

fn generic_lifetimes_in(
    args: &flux_hir::GenericArgs,
    signatures: bool,
    out: &mut Vec<LifetimeRef>,
) {
    if args.parenthesized && !signatures {
        return;
    }
    out.extend(args.lifetimes.iter().copied());
    for ty in &args.types {
        written_lifetimes(ty, signatures, out);
    }
    for binding in &args.bindings {
        if let Some(own) = &binding.args {
            generic_lifetimes_in(own, signatures, out);
        }
        written_lifetimes(&binding.ty, signatures, out);
    }
}

/// The lifetimes written in `ty`, into `out`.
pub(crate) fn lifetimes_in(ty: &TypeRef, out: &mut Vec<LifetimeRef>) {
    written_lifetimes(ty, true, out);
}

/// As [`lifetimes_in`], with or without those in the signatures of function
/// pointers and `Fn(..)` traits, which return-type elision ignores.
pub(crate) fn written_lifetimes(ty: &TypeRef, signatures: bool, out: &mut Vec<LifetimeRef>) {
    match ty {
        TypeRef::Ref {
            lifetime, pointee, ..
        } => {
            out.extend(lifetime.iter().copied());
            written_lifetimes(pointee, signatures, out);
        }
        TypeRef::Path(path) => {
            for args in path.args.iter().flatten() {
                generic_lifetimes_in(args, signatures, out);
            }
            if let Some(qself) = &path.qself {
                written_lifetimes(&qself.ty, signatures, out);
                if let Some(owner) = &qself.trait_ {
                    written_lifetimes(&TypeRef::Path(owner.clone()), signatures, out);
                }
            }
        }
        TypeRef::Tuple(list) => list
            .iter()
            .for_each(|t| written_lifetimes(t, signatures, out)),
        TypeRef::Ptr { pointee, .. }
        | TypeRef::Array { elem: pointee, .. }
        | TypeRef::Slice(pointee) => written_lifetimes(pointee, signatures, out),
        TypeRef::FnPtr { .. } if !signatures => {}
        TypeRef::FnPtr {
            bound_lifetimes,
            params,
            ret,
            ..
        } => {
            let mut own = Vec::new();
            params
                .iter()
                .for_each(|t| written_lifetimes(t, signatures, &mut own));
            written_lifetimes(ret, signatures, &mut own);
            out.extend(
                own.into_iter()
                    .filter(|l| !bound_lifetimes.contains(&l.name)),
            );
        }
        TypeRef::Dyn(d) => {
            for b in d.bounds.iter() {
                let mut own = Vec::new();
                for args in b.path.args.iter().flatten() {
                    generic_lifetimes_in(args, signatures, &mut own);
                }
                out.extend(
                    own.into_iter()
                        .filter(|l| !b.bound_lifetimes.contains(&l.name)),
                );
            }
            out.extend(d.lifetime);
        }
        TypeRef::Never
        | TypeRef::Infer
        | TypeRef::Const(_)
        | TypeRef::ImplTrait(_)
        | TypeRef::ImplParam(_)
        | TypeRef::Opaque(_)
        | TypeRef::Error => {}
    }
}

fn generic_elided_in(args: &flux_hir::GenericArgs, out: &mut Vec<TextRange>) {
    out.extend(
        args.lifetimes
            .iter()
            .filter(|l| l.is_anonymous())
            .map(|l| l.range),
    );
    for ty in &args.types {
        elided_in(ty, out);
    }
    for binding in &args.bindings {
        if let Some(own) = &binding.args {
            generic_elided_in(own, out);
        }
        elided_in(&binding.ty, out);
    }
}

/// Where `ty` elides a reference's lifetime (`&T` or `&'_ T`), into
/// `out`. Structs' elided lifetime arguments are not found: that needs
/// their definitions.
pub(crate) fn elided_in(ty: &TypeRef, out: &mut Vec<TextRange>) {
    match ty {
        TypeRef::Ref {
            lifetime,
            amp,
            pointee,
            ..
        } => {
            match lifetime {
                None => out.push(*amp),
                Some(l) if l.is_anonymous() => out.push(l.range),
                Some(_) => {}
            }
            elided_in(pointee, out);
        }
        TypeRef::Path(path) => {
            for args in path.args.iter().flatten() {
                generic_elided_in(args, out);
            }
        }
        TypeRef::Tuple(list) => list.iter().for_each(|t| elided_in(t, out)),
        TypeRef::Ptr { pointee, .. }
        | TypeRef::Array { elem: pointee, .. }
        | TypeRef::Slice(pointee) => elided_in(pointee, out),
        // `dyn Tr + '_`; without a bound, its default is not elided.
        TypeRef::Dyn(d) => {
            if let Some(l) = d.lifetime.filter(|l| l.is_anonymous()) {
                out.push(l.range);
            }
        }
        // A function pointer's own.
        TypeRef::FnPtr { .. }
        | TypeRef::Never
        | TypeRef::Infer
        | TypeRef::ImplTrait(_)
        | TypeRef::ImplParam(_)
        | TypeRef::Opaque(_)
        | TypeRef::Const(_)
        | TypeRef::Error => {}
    }
}

/// The help rustc gives for a return type's elided lifetime that elision
/// cannot find (E0106): `params` are the parameters' names (or `None` for a
/// pattern) and how many lifetimes each has, and `elided` whether any of
/// those are elided.
fn elision_help(params: &[(Option<Symbol>, usize)], elided: bool) -> String {
    let start = "this function's return type contains a borrowed value";
    let names: Vec<String> = params
        .iter()
        .enumerate()
        .filter(|(_, (_, count))| *count > 0)
        .map(|(i, &(name, count))| {
            let name = match name {
                Some(name) => format!("`{name}`"),
                None => format!("argument {}", i + 1),
            };
            match count {
                1 => name,
                _ => format!("one of {name}'s {count} lifetimes"),
            }
        })
        .collect();
    let list = match names.as_slice() {
        [] => return format!("{start}, but there is no value for it to be borrowed from"),
        _ if !elided => {
            return format!(
                "{start} with an elided lifetime, but the lifetime cannot be derived from the arguments"
            );
        }
        [only] => {
            return format!(
                "{start}, but the signature does not say which {only} it is borrowed from"
            );
        }
        [a, b] => format!("{a} or {b}"),
        [rest @ .., last] => format!("{}, or {last}", rest.join(", ")),
    };
    format!("{start}, but the signature does not say whether it is borrowed from {list}")
}

/// The lifetime parameters of `generics`, named.
pub(crate) fn own_names(generics: &Generics) -> impl Iterator<Item = LifetimeName> + '_ {
    generics.lifetimes.iter().map(|l| LifetimeName {
        name: Some(l.name),
        range: l.range,
    })
}

pub fn trait_requires_static_self(sigs: &Signatures, trait_: flux_hir::TraitId) -> bool {
    sigs.regions.traits.get(trait_).is_some_and(|contract| {
        contract.outlives.iter().any(|requirement| {
            matches!(requirement, Outlives::Type(ty, Region::Static)
                if matches!(ty.kind(), TyKind::Param(param) if param.index == 0))
        })
    })
}

/// Requirements for a well-formed trait reference, in its caller's regions.
/// This instantiates the declaration's bounds (including `Self` at type slot
/// zero) and checks the types supplied as arguments. These are obligations,
/// never assumptions: a bound `N: Tr<'a, &'b T>` cannot imply `'b: 'a`.
/// Malformed region tables return `None`, rather than dropping constraints.
pub fn trait_requirements(
    items: &ItemTree,
    sigs: &Signatures,
    predicate: &crate::Predicate,
    self_regions: &[Region],
    regions: &TraitRefRegions,
) -> Option<Vec<Outlives<Region>>> {
    trait_requirements_with_input_count(items, sigs, predicate, self_regions, regions)
        .map(|(requirements, _)| requirements)
}

fn trait_requirements_with_input_count(
    items: &ItemTree,
    sigs: &Signatures,
    predicate: &crate::Predicate,
    self_regions: &[Region],
    regions: &TraitRefRegions,
) -> Option<(Vec<Outlives<Region>>, usize)> {
    let trait_ref = predicate.trait_ref;
    let declaration = sigs.regions.traits.get(trait_ref.trait_)?;
    let types: Vec<Ty> = std::iter::once(predicate.self_ty)
        .chain(trait_ref.args.iter().copied())
        .collect();
    let tables: Vec<&[Region]> = std::iter::once(self_regions)
        .chain(regions.args.iter().map(|a| &**a))
        .collect();
    if regions.lifetimes.len() != declaration.names.len()
        || tables.len() != types.len()
        || types
            .iter()
            .zip(&tables)
            .any(|(&t, r)| slots(items, t) != r.len())
    {
        return None;
    }
    let map = |r| match r {
        Region::Param(i) => regions
            .lifetimes
            .get(i as usize)
            .copied()
            .unwrap_or(Region::Erased),
        r => r,
    };
    let mut out = Vec::new();
    for (&ty, table) in types.iter().zip(&tables) {
        implied_outlives_with_static(items, sigs, ty, table, Some(Region::Static), &mut out);
    }
    out.retain(|p| !matches!(p, Outlives::Region(a, b) if a == b));
    let inputs = out.len();
    for bound in &declaration.outlives {
        match *bound {
            Outlives::Region(a, b) => {
                let (a, b) = (map(a), map(b));
                if a != b {
                    out.push(Outlives::Region(a, b));
                }
            }
            Outlives::Type(ty, b) => {
                let b = map(b);
                let mut table = Vec::new();
                instantiate(
                    items,
                    ty,
                    &[],
                    &mut |r| map(r),
                    &|i| tables.get(i as usize).map_or(Vec::new(), |r| r.to_vec()),
                    &mut table,
                );
                out.extend(
                    table
                        .into_iter()
                        .filter(|&a| a != b)
                        .map(|a| Outlives::Region(a, b)),
                );
                // Rust decides nominal outlives bounds from the type's
                // arguments. A projection used only in a field is not an
                // extra obligation on the impl header.
                for component in type_outlives_components(items, sigs, ty.subst(&types), false) {
                    out.push(Outlives::Type(component, b));
                }
            }
        }
    }
    Some((out, inputs))
}

/// What a well-formed `ty`, with slots `regions`, implies its lifetimes
/// outlive: `&'a T` that `T: 'a`, and a struct's inferred requirements.
pub fn implied_outlives<R: Copy + PartialEq>(
    items: &ItemTree,
    sigs: &Signatures,
    ty: Ty,
    regions: &[R],
    out: &mut Vec<Outlives<R>>,
) {
    implied_outlives_with_static(items, sigs, ty, regions, None, out);
}

/// As [`implied_outlives`], also mapping explicit `'static` bounds of
/// ADTs and trait objects to `static_region` when checking well-formedness.
pub fn implied_outlives_with_static<R: Copy + PartialEq>(
    items: &ItemTree,
    sigs: &Signatures,
    ty: Ty,
    regions: &[R],
    static_region: Option<R>,
    out: &mut Vec<Outlives<R>>,
) {
    let mut next = 0;
    let context = ImpliedRegions {
        static_region,
        quantified: None,
        objects: true,
    };
    implied_at(items, sigs, ty, regions, &mut next, context, out);
}

/// What rustc infers for a declaration from a field's type. A principal
/// trait's bounds on an object's lifetime are obligations there instead.
fn inferred_outlives(
    items: &ItemTree,
    sigs: &Signatures,
    ty: Ty,
    regions: &[Region],
    out: &mut Vec<Outlives<Region>>,
) {
    let context = ImpliedRegions {
        static_region: Some(Region::Static),
        quantified: None,
        objects: false,
    };
    implied_at(items, sigs, ty, regions, &mut 0, context, out);
}

#[derive(Clone, Copy)]
struct ImpliedRegions<R> {
    static_region: Option<R>,
    quantified: Option<R>,
    /// Whether objects contribute their principal trait's `Self: 'r` bounds.
    objects: bool,
}

impl<R: Copy + PartialEq> ImpliedRegions<R> {
    fn contains_quantified(self, row: &[R]) -> bool {
        self.quantified.is_some_and(|region| row.contains(&region))
    }

    fn type_contains_quantified(self, ty: Ty, ranges: &[(usize, usize)], regions: &[R]) -> bool {
        self.quantified.is_some_and(|region| {
            ranges.iter().enumerate().any(|(index, &(start, end))| {
                crate::constrains_param(ty, index as u32)
                    && regions[start.min(regions.len())..end.min(regions.len())].contains(&region)
            })
        })
    }
}

/// Projection rows describe selection inputs, not references stored in the
/// selected output. Its type-outlives requirement is kept separately.
fn stored_regions<R: Copy>(items: &ItemTree, ty: Ty, regions: &[R]) -> Vec<R> {
    fn visit<R: Copy>(items: &ItemTree, ty: Ty, row: &[R], next: &mut usize, out: &mut Vec<R>) {
        if matches!(ty.kind(), TyKind::Alias(_)) {
            *next += slots(items, ty);
            return;
        }
        slot_parts(items, ty, |part| match part {
            SlotPart::Own(own) => {
                // A function item's lifetime arguments are not stored.
                if !matches!(ty.kind(), TyKind::FnDef(_)) {
                    out.extend_from_slice(
                        &row[(*next).min(row.len())..(*next + own).min(row.len())],
                    );
                }
                *next += own;
            }
            SlotPart::Type(ty) => visit(items, ty, row, next, out),
        });
    }
    let mut out = Vec::new();
    visit(items, ty, regions, &mut 0, &mut out);
    out
}

fn implied_at<R: Copy + PartialEq>(
    items: &ItemTree,
    sigs: &Signatures,
    ty: Ty,
    regions: &[R],
    next: &mut usize,
    context: ImpliedRegions<R>,
    out: &mut Vec<Outlives<R>>,
) {
    match ty.kind() {
        TyKind::Ref(_, inner) => {
            let Some(&r) = regions.get(*next) else { return };
            *next += 1;
            let start = *next;
            implied_at(items, sigs, inner, regions, next, context, out);
            let inner_regions = &regions[start..*next];
            // `Inner: r` is one predicate. A quantified lifetime anywhere
            // in it keeps the predicate inside the pointer's binder.
            if context.quantified == Some(r) || context.contains_quantified(inner_regions) {
                return;
            }
            // Everything in the pointee outlives the reference.
            for inner_r in stored_regions(items, inner, inner_regions) {
                if inner_r != r {
                    out.push(Outlives::Region(inner_r, r));
                }
            }
            outlives_params(items, sigs, inner, r, out);
        }
        TyKind::Alias(alias) if has_projection_inputs(items, alias) => {
            let owner = *next;
            *next += alias.owner_lifetimes as usize;
            let mut arg_ranges = Vec::new();
            for &ty in alias.args {
                let start = *next;
                implied_at(items, sigs, ty, regions, next, context, out);
                arg_ranges.push((start, *next));
            }
            let family = *next;
            *next += alias.family_lifetimes as usize;
            for &ty in alias.family_args {
                let start = *next;
                implied_at(items, sigs, ty, regions, next, context, out);
                arg_ranges.push((start, *next));
            }
            let Some(trait_regions) = sigs.regions.traits.get(alias.trait_) else {
                return;
            };
            // A selected family must prove its own applicability before it
            // normalizes. Its trait's requirements still apply to every
            // well-formed occurrence of the projection.
            let family_bounds = trait_regions
                .families
                .iter()
                .find(|(name, _)| *name == alias.name)
                .map_or(&[][..], |(_, family)| family.outlives.as_ref());
            if trait_regions.outlives.is_empty() && family_bounds.is_empty() {
                return;
            }
            let abstract_family = !family_bounds.is_empty()
                && flux_solve::traits::select_impl(
                    items,
                    sigs,
                    flux_solve::traits::alias_predicate(alias),
                )
                .is_none();
            let lifetime = |r: Region| match r {
                Region::Static => context.static_region,
                Region::Param(i) if i < alias.owner_lifetimes => {
                    regions.get(owner + i as usize).copied()
                }
                Region::Param(i) => regions
                    .get(family + (i - alias.owner_lifetimes) as usize)
                    .copied(),
                _ => None,
            };
            let args = alias.template_args();
            let bounds = trait_regions.outlives.iter().map(|bound| (bound, false));
            let family_bounds = family_bounds.iter().filter(|_| abstract_family);
            // A projection in a well-formed signature carries its trait and
            // family prerequisites, which the eventual caller must establish.
            for (&prerequisite, family_bound) in bounds.chain(family_bounds.map(|b| (b, true))) {
                match prerequisite {
                    Outlives::Region(a, b) => {
                        if let (Some(a), Some(b)) = (lifetime(a), lifetime(b))
                            && a != b
                        {
                            out.push(Outlives::Region(a, b));
                        }
                    }
                    Outlives::Type(ty, b) => {
                        let Some(b) = lifetime(b) else { continue };
                        if context.type_contains_quantified(ty, &arg_ranges, regions) {
                            continue;
                        }
                        if let TyKind::Param(param) = ty.kind()
                            && let Some(&(start, end)) = arg_ranges.get(param.index as usize)
                        {
                            for a in stored_regions(
                                items,
                                args[param.index as usize],
                                &regions[start.min(regions.len())..end.min(regions.len())],
                            ) {
                                if a != b {
                                    out.push(Outlives::Region(a, b));
                                }
                            }
                        }
                        let ty = ty.subst(&args);
                        out.extend(
                            type_outlives_components(items, sigs, ty, family_bound)
                                .into_iter()
                                .map(|ty| Outlives::Type(ty, b)),
                        );
                    }
                }
            }
        }
        TyKind::Adt(adt, args) => {
            let lifetimes = items.structs[adt.strukt].generics.lifetimes.len();
            let start = *next;
            *next += lifetimes;
            let mut arg_ranges = Vec::new();
            for &t in args {
                let from = *next;
                implied_at(items, sigs, t, regions, next, context, out);
                arg_ranges.push((from, *next));
            }
            let Some(def) = sigs.regions.structs.get(adt.strukt) else {
                return;
            };
            let lifetime = |r: Region| match r {
                Region::Param(i) => regions.get(start + i as usize).copied(),
                Region::Static => context.static_region,
                _ => None,
            };
            for p in def.outlives.iter() {
                match *p {
                    Outlives::Region(a, b) => {
                        if let (Some(a), Some(b)) = (lifetime(a), lifetime(b))
                            && a != b
                        {
                            out.push(Outlives::Region(a, b));
                        }
                    }
                    Outlives::Type(t, b) => {
                        let Some(b) = lifetime(b) else { continue };
                        if context.type_contains_quantified(t, &arg_ranges, regions) {
                            continue;
                        }
                        let TyKind::Param(p) = t.kind() else {
                            // A well-formed ADT also carries declared and
                            // field-implied projection contracts, e.g.
                            // `I::Item: 'a`. Substitute the complete type;
                            // requiring only its inputs to outlive would
                            // strengthen or lose the associated-value bound.
                            outlives_params(items, sigs, t.subst(args), b, out);
                            continue;
                        };
                        let Some(&arg) = args.get(p.index as usize) else {
                            continue;
                        };
                        let (from, to) = arg_ranges[p.index as usize];
                        for a in stored_regions(
                            items,
                            arg,
                            &regions[from.min(regions.len())..to.min(regions.len())],
                        ) {
                            if a != b {
                                out.push(Outlives::Region(a, b));
                            }
                        }
                        outlives_params(items, sigs, arg, b, out);
                    }
                }
            }
        }
        TyKind::Dynamic(object) => {
            let own = regions
                .get(*next..*next + object_own_slots(items, object))
                .unwrap_or(&[]);
            *next += object_own_slots(items, object);
            // Well-formed occurrences of an object inherit the principal's
            // `Self: 'r` contracts. This is an occurrence obligation or
            // assumption, not a property of its erased Ty.
            if context.objects
                && let [bound, lifetimes @ ..] = own
            {
                let mut implicit = Vec::new();
                object_self_bounds(
                    sigs,
                    object.trait_,
                    lifetimes,
                    context.static_region,
                    &mut Vec::new(),
                    &mut implicit,
                );
                for r in implicit {
                    if r != *bound {
                        out.push(Outlives::Region(*bound, r));
                    }
                }
            }
            for ty in object_region_types(items, object) {
                implied_at(items, sigs, ty, regions, next, context, out);
            }
        }
        TyKind::FnPtr(sig) => {
            if let Some(r) = sig.regions {
                let start = *next;
                *next += r.free as usize;
                for &ty in r.types {
                    implied_at(items, sigs, ty, regions, next, context, out);
                }
                if let Some(own) = regions.get(start..*next) {
                    implied_fn_pointer(items, sigs, sig, own, context, out);
                }
            }
        }
        _ => slot_parts(items, ty, |part| match part {
            SlotPart::Own(own) => *next += own,
            SlotPart::Type(ty) => implied_at(items, sigs, ty, regions, next, context, out),
        }),
    }
}

/// The lifetimes that `Self: 'r` bounds on `trait_` and its supertraits name,
/// given the trait's lifetime arguments.
fn object_self_bounds<R: Copy + PartialEq>(
    sigs: &Signatures,
    trait_: flux_hir::TraitId,
    lifetimes: &[R],
    static_region: Option<R>,
    active: &mut Vec<flux_hir::TraitId>,
    out: &mut Vec<R>,
) {
    let Some(declaration) = sigs.regions.traits.get(trait_) else {
        return;
    };
    if active.contains(&trait_) {
        return;
    }
    let map = |r: Region| match r {
        Region::Static => static_region,
        Region::Param(i) => lifetimes.get(i as usize).copied(),
        _ => None,
    };
    for requirement in &declaration.outlives {
        if let Outlives::Type(ty, r) = *requirement
            && matches!(ty.kind(), TyKind::Param(p) if p.index == 0)
            && let Some(r) = map(r)
            && !out.contains(&r)
        {
            out.push(r);
        }
    }
    let Some(signature) = sigs.traits.get(trait_) else {
        return;
    };
    active.push(trait_);
    for (parent, rows) in signature.supertraits.iter().zip(&declaration.supertraits) {
        // A lifetime the edge itself binds cannot name the object's bound.
        if let Some(lifetimes) = rows
            .lifetimes
            .iter()
            .map(|&r| map(r))
            .collect::<Option<Vec<_>>>()
        {
            object_self_bounds(sigs, parent.trait_, &lifetimes, static_region, active, out);
        }
    }
    active.pop();
}

fn implied_fn_pointer<R: Copy + PartialEq>(
    items: &ItemTree,
    sigs: &Signatures,
    sig: crate::FnSigTy,
    own: &[R],
    context: ImpliedRegions<R>,
    out: &mut Vec<Outlives<R>>,
) {
    let Some(recipe) = sig.regions else { return };
    // Index the enclosing regions separately from the pointer's quantified
    // slots. An index lets nested pointers reuse this same traversal.
    const QUANTIFIED: usize = usize::MAX;
    const STATIC: usize = usize::MAX - 1;
    let free: Vec<_> = own
        .iter()
        .enumerate()
        .map(|(index, &region)| {
            if context.quantified == Some(region) {
                QUANTIFIED
            } else {
                index
            }
        })
        .collect();
    let bound = vec![QUANTIFIED; recipe.bound as usize];
    let Some(rows) = instantiate_fn_pointer(items, sig, &free, &bound, STATIC) else {
        return;
    };
    let pointer_context = ImpliedRegions {
        static_region: Some(STATIC),
        quantified: Some(QUANTIFIED),
        objects: context.objects,
    };
    let mut implied = Vec::new();
    for (&ty, row) in sig.inputs_output.iter().zip(&rows) {
        implied_at(items, sigs, ty, row, &mut 0, pointer_context, &mut implied);
    }
    let map = |region| match region {
        STATIC => context.static_region,
        QUANTIFIED => None,
        index => own.get(index).copied(),
    };
    out.extend(implied.into_iter().filter_map(|bound| match bound {
        Outlives::Region(a, b) => {
            let (a, b) = (map(a)?, map(b)?);
            (a != b).then_some(Outlives::Region(a, b))
        }
        Outlives::Type(ty, region) => Some(Outlives::Type(ty, map(region)?)),
    }));
}

/// `T: r` for each parameter and associated type in `ty`.
fn outlives_params<R: Copy>(
    items: &ItemTree,
    sigs: &Signatures,
    ty: Ty,
    r: R,
    out: &mut Vec<Outlives<R>>,
) {
    for component in outlives_type_components(items, sigs, ty) {
        out.push(Outlives::Type(component, r));
    }
}

/// Declarations whose stored fields can expose an associated-type projection.
/// Generic arguments supply their own requirements independently of this set.
pub fn structs_with_projections(sigs: &Signatures) -> &rustc_hash::FxHashSet<flux_hir::StructId> {
    // Generic arguments already account for every stored type parameter.
    // Field expansion adds information only when it can expose a projection.
    // Find that nominal closure without instantiating recursive declarations.
    fn dependencies(ty: Ty, adts: &mut Vec<flux_hir::StructId>, projection: &mut bool) {
        match ty.kind() {
            TyKind::Alias(_) => *projection = true,
            TyKind::FnDef(def) => {
                for &arg in def.args {
                    dependencies(arg, adts, projection);
                }
            }
            TyKind::FnPtr(sig) => {
                if let Some(r) = sig.regions {
                    for &ty in r.types {
                        dependencies(ty, adts, projection);
                    }
                }
            }
            TyKind::Closure(_, args) => {
                dependencies(ClosureArgs::split(args).upvars, adts, projection)
            }
            TyKind::Adt(adt, args) => {
                adts.push(adt.strukt);
                for &arg in args {
                    dependencies(arg, adts, projection);
                }
            }
            _ => {
                for child in ty.children() {
                    dependencies(child, adts, projection);
                }
            }
        }
    }
    sigs.projecting_structs.0.get_or_init(|| {
        let mut projected = rustc_hash::FxHashSet::default();
        let mut parents: rustc_hash::FxHashMap<flux_hir::StructId, Vec<flux_hir::StructId>> =
            Default::default();
        let mut pending = Vec::new();
        let mut children = Vec::new();
        for (id, fields) in sigs.structs.iter() {
            let mut projection = false;
            for &field in *fields {
                dependencies(field, &mut children, &mut projection);
            }
            if projection && projected.insert(id) {
                pending.push(id);
            }
            for child in children.drain(..) {
                parents.entry(child).or_default().push(id);
            }
        }
        while let Some(id) = pending.pop() {
            if let Some(parents) = parents.get(&id) {
                for &parent in parents {
                    if projected.insert(parent) {
                        pending.push(parent);
                    }
                }
            }
        }
        projected
    })
}

/// Abstract types whose stored values must outlive a reference to `ty`.
/// ADT fields can contain projections absent from their generic arguments,
/// such as `Cow<B>`'s `B::Owned`. Include those components in both implied
/// assumptions and obligations, using the same storage traversal.
pub fn outlives_type_components(items: &ItemTree, sigs: &Signatures, ty: Ty) -> Vec<Ty> {
    type_outlives_components(items, sigs, ty, true)
}

fn type_outlives_components(
    items: &ItemTree,
    sigs: &Signatures,
    ty: Ty,
    include_projected_fields: bool,
) -> Vec<Ty> {
    // A nominal type gets its free regions through its declaration inputs.
    // A closed instance has no such regions. Its hidden projections can have
    // explicit lifetime rows, which cannot be recovered from their erased types.
    if is_closed_nominal(items, ty) {
        return Vec::new();
    }
    // Leaf queries cannot expose nominal fields. Hidden-field traversal issues
    // many of these; do not rebuild the complete declaration graph for each one.
    match ty.kind() {
        TyKind::Param(_) | TyKind::Alias(_) => return vec![ty],
        TyKind::Int(_)
        | TyKind::Float(_)
        | TyKind::Bool
        | TyKind::Char
        | TyKind::Str
        | TyKind::Never
        | TyKind::CStr
        | TyKind::Infer(_)
        | TyKind::Value(_)
        | TyKind::Error
        | TyKind::Tuple([]) => return Vec::new(),
        _ => {}
    }
    type Cutoffs = Vec<flux_hir::StructId>;

    struct Components<'a> {
        items: &'a ItemTree,
        sigs: &'a Signatures,
        projected: Option<&'a rustc_hash::FxHashSet<flux_hir::StructId>>,
        active: Vec<flux_hir::StructId>,
        expanding: rustc_hash::FxHashSet<(Ty, usize)>,
        visited: rustc_hash::FxHashMap<Ty, Vec<Cutoffs>>,
        out: Vec<Ty>,
    }

    impl Components<'_> {
        /// The ancestor declarations that stopped this walk. Other ancestors
        /// did not affect what it could discover.
        fn visit(&mut self, ty: Ty) -> Cutoffs {
            if let Some(covered) = self.visited.get(&ty).and_then(|contexts| {
                contexts
                    .iter()
                    .find(|cutoffs| cutoffs.iter().all(|id| self.active.contains(id)))
            }) {
                return covered.clone();
            }
            // At the same depth a nested walk has the same active prefix.
            // This also terminates a recursive coroutine witness without
            // treating the unfinished walk as context-independent.
            let path = (ty, self.active.len());
            if !self.expanding.insert(path) {
                return self.active.clone();
            }
            let blocked = self.walk(ty);
            self.expanding.remove(&path);
            let contexts = self.visited.entry(ty).or_default();
            contexts.retain(|old| !blocked.iter().all(|id| old.contains(id)));
            contexts.push(blocked.clone());
            blocked
        }

        fn extend(cutoffs: &mut Cutoffs, additional: Cutoffs) {
            for id in additional {
                if !cutoffs.contains(&id) {
                    cutoffs.push(id);
                }
            }
        }

        fn walk(&mut self, ty: Ty) -> Cutoffs {
            let mut blocked = Vec::new();
            let items = self.items;
            let sigs = self.sigs;
            match ty.kind() {
                TyKind::Param(_) | TyKind::Alias(_) => {
                    if !self.out.contains(&ty) {
                        self.out.push(ty);
                    }
                }
                TyKind::FnDef(def) => {
                    // Even a zero-sized function item captures its substitutions.
                    for arg in function_item_type_args(items, def) {
                        Self::extend(&mut blocked, self.visit(arg));
                    }
                }
                TyKind::FnPtr(sig) => {
                    if let Some(r) = sig.regions {
                        for &ty in r.types {
                            Self::extend(&mut blocked, self.visit(ty));
                        }
                    }
                }
                // A closure stores its captures. An array stores its elements.
                TyKind::Closure(_, args) => return self.visit(ClosureArgs::split(args).upvars),
                TyKind::Array(elem, _) => return self.visit(elem),
                TyKind::Adt(adt, args)
                    if flux_solve::is_lang_struct(items, adt.strukt, "coroutine")
                        && let Some(&capture) = args.first() =>
                {
                    // Async blocks receive no resume value. Their outlives
                    // components are the captures, even when locals survive
                    // suspension or the future's output has a shorter lifetime.
                    return self.visit(capture);
                }
                TyKind::Adt(..) if is_closed_nominal(items, ty) => {}
                TyKind::Adt(adt, args) => {
                    // Symbolic const arguments are also represented by Param.
                    for (&arg, parameter) in
                        args.iter().zip(&items.structs[adt.strukt].generics.params)
                    {
                        if !parameter.is_const() {
                            Self::extend(&mut blocked, self.visit(arg));
                        }
                    }
                    if self.projected.is_some_and(|p| p.contains(&adt.strukt))
                        && let Some(fields) = sigs.structs.get(adt.strukt)
                    {
                        if self.active.contains(&adt.strukt) {
                            Self::extend(&mut blocked, vec![adt.strukt]);
                        } else {
                            self.active.push(adt.strukt);
                            for &field in *fields {
                                let mut field_blocked = self.visit(field.subst(args));
                                // This declaration is active in its own fields
                                // every time, independently of the outer path.
                                field_blocked.retain(|&id| id != adt.strukt);
                                Self::extend(&mut blocked, field_blocked);
                            }
                            self.active.pop();
                        }
                    }
                }
                _ => {
                    if ty.has_params() || ty.has_aliases() {
                        for child in ty.children() {
                            Self::extend(&mut blocked, self.visit(child));
                        }
                    }
                }
            }
            blocked
        }
    }

    let mut components = Components {
        items,
        sigs,
        projected: include_projected_fields.then(|| structs_with_projections(sigs)),
        active: Vec::new(),
        expanding: Default::default(),
        visited: Default::default(),
        out: Vec::new(),
    };
    components.visit(ty);
    components.out
}

/// Admit only declarations whose complete required-method representation can be
/// reconstructed. Obligation checking and unsupported use-site guards remain
/// independent of this declaration boundary.
pub(crate) fn check_trait_admission(
    items: &ItemTree,
    sigs: &crate::Signatures,
    from: flux_hir::ItemCounts,
    diagnostics: &mut Vec<flux_hir::Diagnostic>,
) {
    for (id, t) in items.traits.iter().skip(from.traits as usize) {
        if t.generics.lifetimes.is_empty()
            || trait_profile::required_method_profile(items, diagnostics, sigs, id).is_ok()
            || trait_profile::lifetime_marker_profile(items, diagnostics, sigs, id)
            || trait_profile::family_method_profile(items, diagnostics, sigs, id)
        {
            continue;
        }
        let safe = trait_profile::safe_method_profile(items, diagnostics, sigs, id);
        let generic = trait_profile::generic_method_profile(items, diagnostics, sigs, id);
        if safe.is_ok() || generic.is_ok() {
            continue;
        }
        // Prints why each profile rejects a trait, for compiler development.
        if std::env::var_os("FLUX_TRACE_TRAIT_PROFILE").is_some() {
            eprintln!("trait {}: {safe:?} {generic:?}", t.name);
        }
        // The profiles also fail when the declaration has an error.
        if trait_profile::trait_diagnosed(items, diagnostics, id) {
            continue;
        }
        for l in &t.generics.lifetimes {
            diagnostics.push(flux_hir::Diagnostic {
                file: t.loc.file,
                range: l.range,
                message: "lifetime parameters on traits are not supported yet".to_owned(),
            });
        }
    }
}

/// Slots that explicit lifetime arguments can fix at a call. Owner lifetimes
/// and elided input borrows have their own sources.
pub fn named_call_lifetimes(
    items: &ItemTree,
    sigs: &Signatures,
    function: flux_hir::FunctionId,
) -> Option<Vec<u32>> {
    let slots = method_early_lifetimes(items, sigs, function)?;
    let declared = items.functions[function].generics.lifetimes.len();
    (declared != 0 && slots.len() == declared).then_some(slots)
}
