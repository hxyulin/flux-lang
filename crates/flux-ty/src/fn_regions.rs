//! Canonical region recipes for bare function-pointer types.
use crate::{FnPtrRegions, FnRegion, Ty, TyKind};
use flux_hir::{ImplId, ItemTree, LifetimeRef, ModuleId, Path, TypeRef};
use flux_intern::Symbol;
use flux_syntax::TextRange;
use rustc_hash::FxHashMap;
use std::rc::Rc;

pub(crate) struct Description {
    pub regions: &'static FnPtrRegions,
    pub free: Vec<LifetimeRef>,
    pub captures: Vec<(TypeRef, Ty)>,
    constraining_free: Vec<u32>,
}

type NestedDescriptions = FxHashMap<(TypeRef, crate::FnSigTy), Rc<Description>>;

#[derive(Clone, Copy)]
pub(crate) struct Scope<'a> {
    pub module: ModuleId,
    pub self_impl: Option<ImplId>,
    pub defaults: Option<&'a crate::traits::TraitDefaults>,
}

pub(crate) fn projection_impl<'a>(
    items: &'a ItemTree,
    self_impl: Option<ImplId>,
    path: &Path,
    alias: crate::AliasTy,
) -> Option<&'a flux_hir::Impl> {
    if path.qself.is_some() || path.segments.first() != Some(&flux_intern::kw::SelfUpper) {
        return None;
    }
    let imp = &items.impls[self_impl?];
    (imp.trait_ == Some(alias.trait_)).then_some(imp)
}

struct Builder<'a> {
    items: &'a ItemTree,
    scope: Scope<'a>,
    names: Vec<(Symbol, Option<u32>)>,
    bound: u32,
    free: Vec<LifetimeRef>,
    captures: Vec<(TypeRef, Ty)>,
    projections: Vec<(crate::AliasTy, Vec<FnRegion>)>,
    inputs: Vec<FnRegion>,
    /// The lifetimes written or elided in each parameter, each once per
    /// parameter: an elided output lifetime is the only one, if known.
    elision: Vec<Option<FnRegion>>,
    nested_constraints: Vec<FnRegion>,
    nested: &'a mut NestedDescriptions,
    output: bool,
    enclosing: Option<FnRegion>,
    elision_only: bool,
    in_impl_header: bool,
    errors: &'a mut Vec<(TextRange, String)>,
}

pub(crate) fn describe(
    items: &ItemTree,
    scope: Scope<'_>,
    names: &[Symbol],
    params: &[TypeRef],
    ret: &TypeRef,
    signature: crate::FnSigTy,
    errors: &mut Vec<(TextRange, String)>,
) -> Description {
    describe_with_nested(
        items,
        scope,
        names,
        params,
        ret,
        signature,
        errors,
        &mut NestedDescriptions::default(),
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "shares nested recipes across the two walks"
)]
fn describe_with_nested(
    items: &ItemTree,
    scope: Scope<'_>,
    names: &[Symbol],
    params: &[TypeRef],
    ret: &TypeRef,
    signature: crate::FnSigTy,
    errors: &mut Vec<(TextRange, String)>,
    nested: &mut NestedDescriptions,
) -> Description {
    let mut cx = Builder {
        items,
        scope,
        names: names.iter().map(|&n| (n, None)).collect(),
        bound: 0,
        free: Vec::new(),
        captures: Vec::new(),
        projections: Vec::new(),
        inputs: Vec::new(),
        elision: Vec::new(),
        nested_constraints: Vec::new(),
        nested,
        output: false,
        enclosing: None,
        elision_only: false,
        in_impl_header: false,
        errors,
    };
    let mut rows = Vec::new();
    for (written, &ty) in params.iter().zip(signature.params()) {
        let candidates = cx.elision_regions(written, ty);
        let first = cx.bound;
        let row = cx.walk(written, ty);
        cx.elision_candidates(written, first);
        for &region in &candidates {
            if !matches!(region, FnRegion::Type(_) | FnRegion::Projection(_))
                && !cx.inputs.contains(&region)
            {
                cx.inputs.push(region);
            }
        }
        rows.push(row);
    }
    cx.output = true;
    // Nested pointers can constrain named lifetimes but supply no candidates
    // for elision in the enclosing pointer.
    let nested_input_count = cx.nested_constraints.len();
    let output_candidates = if signature.regions.is_some_and(|r| r.free != 0) {
        cx.elision_regions(ret, signature.ret())
    } else {
        Vec::new()
    };
    rows.push(cx.walk(ret, signature.ret()));
    fn unconstrained(
        region: FnRegion,
        projections: &[(crate::AliasTy, Vec<FnRegion>)],
        inputs: &[FnRegion],
        nested_inputs: &[FnRegion],
        depth: u32,
    ) -> bool {
        if depth > 64 {
            return true;
        }
        match region {
            FnRegion::Bound(_) => !inputs.contains(&region) && !nested_inputs.contains(&region),
            FnRegion::Projection(i) => projections.get(i as usize).is_none_or(|(_, row)| {
                row.iter()
                    .any(|&r| unconstrained(r, projections, inputs, nested_inputs, depth + 1))
            }),
            _ => false,
        }
    }
    if rows.last().is_some_and(|row| {
        row.iter().any(|&r| {
            unconstrained(
                r,
                &cx.projections,
                &cx.inputs,
                &cx.nested_constraints[..nested_input_count],
                0,
            )
        })
    }) {
        // Only a named binder lifetime can be missing from the inputs.
        let mut written = Vec::new();
        crate::regions::lifetimes_in(ret, &mut written);
        let range = written
            .iter()
            .find(|l| names.contains(&l.name))
            .map(|l| l.range);
        cx.errors.push((
            range.unwrap_or_default(),
            "return lifetime is not constrained by the function inputs".into(),
        ));
    }
    let types: Vec<_> = cx.captures.iter().map(|(_, ty)| *ty).collect();
    let regions = FnPtrRegions::intern_with_projections(
        cx.bound,
        cx.free.len() as u32,
        &rows,
        &types,
        &cx.projections,
    );
    Description {
        regions,
        free: cx.free,
        captures: cx.captures,
        constraining_free: cx
            .inputs
            .into_iter()
            .chain(output_candidates)
            .chain(cx.nested_constraints)
            .filter_map(|region| match region {
                FnRegion::Free(i) => Some(i),
                _ => None,
            })
            .collect(),
    }
}

impl Builder<'_> {
    fn lifetime(&mut self, lifetime: Option<LifetimeRef>, at: TextRange) -> FnRegion {
        if let Some(lifetime) = lifetime.filter(|l| !l.is_anonymous()) {
            if lifetime.is_static() {
                return FnRegion::Static;
            }
            if let Some(index) = self
                .names
                .iter()
                .position(|(name, _)| *name == lifetime.name)
            {
                let bound = match self.names[index].1 {
                    Some(bound) => bound,
                    None => {
                        let next = self.bound;
                        self.bound += 1;
                        self.names[index].1 = Some(next);
                        next
                    }
                };
                return FnRegion::Bound(bound);
            }
            let index = match self.free.iter().position(|l| l.name == lifetime.name) {
                Some(i) => i,
                None => {
                    self.free.push(lifetime);
                    self.free.len() - 1
                }
            };
            return FnRegion::Free(index as u32);
        }
        if self.in_impl_header {
            self.errors.push((
                at,
                "elided impl header lifetimes in function pointers are not supported yet".into(),
            ));
            return FnRegion::Static;
        }
        if self.output {
            if let [Some(region)] = *self.elision {
                return region;
            }
            self.errors.push((at, "missing lifetime specifier".into()));
            // The error prevents admission; this placeholder is never a proof.
            return FnRegion::Static;
        }
        let next = self.bound;
        self.bound += 1;
        FnRegion::Bound(next)
    }

    /// The recipe of `ty`, written as alias `id` with the arguments of
    /// `path`: the alias's own region table with its lifetimes as written
    /// here (an elided one is one lifetime, as rustc has it) and its type
    /// parameters' recipes as their arguments'. `None` for an alias whose
    /// table or arguments this cannot map.
    fn alias(
        &mut self,
        path: &flux_hir::Path,
        id: flux_hir::TypeAliasId,
        ty: Ty,
    ) -> Option<Vec<FnRegion>> {
        use crate::regions::Region;
        let def = &self.items.type_aliases[id];
        let want = def.generics.lifetimes.len();
        let mut errors = Vec::new();
        let table = crate::regions::alias_regions(self.items, id, self.scope.defaults, &mut errors);
        let alias_ty = table.ty?;
        if !errors.is_empty()
            || table.regions.iter().any(|r| match *r {
                Region::Param(i) => i as usize >= want,
                Region::Static => false,
                Region::Erased | Region::Late(_) => true,
            })
        {
            return None;
        }
        let last = path.segments.len().saturating_sub(1);
        let args = path.args(last);
        let written: &[LifetimeRef] = args.map_or(&[], |a| &a.lifetimes);
        if !written.is_empty() && written.len() != want {
            return None;
        }
        let at = path.range(last, TextRange::default());
        let lifetimes: Vec<FnRegion> = (0..want)
            .map(|i| self.lifetime(written.get(i).copied(), at))
            .collect();
        // The instance's type arguments, matched against the alias's type.
        fn arguments(generic: Ty, instance: Ty, out: &mut Vec<Option<Ty>>) {
            if let TyKind::Param(p) = generic.kind() {
                let i = p.index as usize;
                if out.len() <= i {
                    out.resize(i + 1, None);
                }
                out[i] = Some(instance);
            } else {
                for (g, t) in generic.children().zip(instance.children()) {
                    arguments(g, t, out);
                }
            }
        }
        let mut resolved = Vec::new();
        arguments(alias_ty, ty, &mut resolved);
        let resolved_args: Vec<_> = resolved
            .iter()
            .map(|arg| arg.unwrap_or(Ty::ERROR))
            .collect();
        let mut types = Vec::new();
        for i in 0..def.generics.params.len() {
            let Some(arg) = resolved.get(i).copied().flatten() else {
                types.push(Vec::new());
                continue;
            };
            match args.and_then(|a| a.types.get(i)) {
                Some(written) => types.push(self.walk(written, arg)),
                // A default's lifetimes are its declaration's.
                None if crate::regions::slots(self.items, arg) == 0
                    && !arg.has_params()
                    && !arg.has_infer()
                    && !arg.has_aliases() =>
                {
                    types.push(Vec::new())
                }
                None => types.push(self.default_argument(
                    def.loc.module,
                    &def.generics,
                    &resolved_args,
                    i,
                    &lifetimes,
                    &types,
                )?),
            }
        }
        let mut map = |r: Region| match r {
            Region::Param(i) => lifetimes[i as usize],
            _ => FnRegion::Static,
        };
        let args = |j: u32| types.get(j as usize).cloned().unwrap_or_default();
        let mut out = Vec::new();
        crate::regions::instantiate(
            self.items,
            alias_ty,
            &table.regions,
            &mut map,
            &args,
            &mut out,
        );
        Some(out)
    }

    fn projection(
        &mut self,
        path: &flux_hir::Path,
        alias: crate::AliasTy,
    ) -> Option<Vec<FnRegion>> {
        let written_impl = projection_impl(self.items, self.scope.self_impl, path, alias);
        let (owner, self_ty, module) = if let Some(qself) = &path.qself {
            (qself.trait_.as_ref()?, &qself.ty, self.scope.module)
        } else {
            let imp = written_impl?;
            (&imp.trait_ref.as_ref()?.path, &imp.self_ty, imp.module)
        };
        if self
            .items
            .resolve_trait(
                module,
                &flux_hir::Bound {
                    path: owner.clone(),
                    bound_lifetimes: Box::default(),
                    range: TextRange::default(),
                },
            )
            .0
            != Some(alias.trait_)
        {
            return None;
        }
        let owner_args = owner.args(owner.segments.len().saturating_sub(1));
        let lifetimes = owner_args.map_or(&[][..], |a| &a.lifetimes);
        if lifetimes.len() != alias.owner_lifetimes as usize {
            return None;
        }
        let mut inputs = Vec::new();
        let old_header = self.in_impl_header;
        let old_module = self.scope.module;
        self.in_impl_header |= written_impl.is_some();
        self.scope.module = module;
        for &lifetime in lifetimes {
            inputs.push(self.lifetime(Some(lifetime), lifetime.range));
        }
        inputs.extend(self.walk(self_ty, alias.args[0]));
        let mut represented = true;
        for (index, &ty) in alias.args.iter().skip(1).enumerate() {
            if let Some(written) = owner_args.and_then(|a| a.types.get(index)) {
                inputs.extend(self.walk(written, ty));
            } else if ty.has_params()
                || ty.has_aliases()
                || crate::regions::slots(self.items, ty) != 0
            {
                represented = false;
                break;
            }
        }
        self.in_impl_header = old_header;
        self.scope.module = old_module;
        if !represented {
            return None;
        }
        let family_args = path.args(path.segments.len().saturating_sub(1));
        let lifetimes = family_args.map_or(&[][..], |a| &a.lifetimes);
        if lifetimes.len() != alias.family_lifetimes as usize {
            return None;
        }
        for &lifetime in lifetimes {
            inputs.push(self.lifetime(Some(lifetime), lifetime.range));
        }
        for (index, &ty) in alias.family_args.iter().enumerate() {
            inputs.extend(self.walk(family_args?.types.get(index)?, ty));
        }
        let index = match self
            .projections
            .iter()
            .position(|(old, row)| *old == alias && *row == inputs)
        {
            Some(index) => index,
            None => {
                let index = self.projections.len();
                self.projections.push((alias, inputs));
                index
            }
        };
        Some(vec![FnRegion::Projection(index as u32)])
    }

    fn needs_capture(&self, ty: Ty) -> bool {
        ty.has_params()
            || ty.has_infer()
            || ty.has_aliases()
            || crate::regions::slots(self.items, ty) != 0
    }

    fn capture(&mut self, written: &TypeRef, ty: Ty) -> Vec<FnRegion> {
        if !self.needs_capture(ty) {
            return Vec::new();
        }
        // Repeated occurrences of one type parameter share its stored regions.
        // Distinct parameters must remain separate even after substitution.
        if matches!(ty.kind(), TyKind::Param(_))
            && let Some(index) = self
                .captures
                .iter()
                .position(|(_, captured)| *captured == ty)
        {
            return vec![FnRegion::Type(index as u32)];
        }
        let index = self.captures.len();
        self.captures.push((written.clone(), ty));
        vec![FnRegion::Type(index as u32)]
    }

    fn default_argument(
        &self,
        module: flux_hir::ModuleId,
        generics: &flux_hir::Generics,
        args: &[Ty],
        index: usize,
        lifetimes: &[FnRegion],
        types: &[Vec<FnRegion>],
    ) -> Option<Vec<FnRegion>> {
        use crate::regions::Region;
        let param = generics.params.get(index)?;
        let (written, range) = param.default.as_ref()?;
        if param.is_const() {
            return None;
        }
        let mut errors = Vec::new();
        let (generic, table, _) = crate::regions::default_region_recipe(
            self.items,
            module,
            generics,
            written,
            *range,
            crate::TypeScope::default(),
            &mut errors,
        );
        if !errors.is_empty()
            || generic.subst(&args[..index]) != args[index]
            || table.iter().any(|region| match *region {
                Region::Static => false,
                Region::Param(i) => i as usize >= lifetimes.len(),
                Region::Erased | Region::Late(_) => true,
            })
        {
            return None;
        }
        let mut map = |region| match region {
            Region::Param(i) => lifetimes[i as usize],
            _ => FnRegion::Static,
        };
        let source = |i: u32| types.get(i as usize).cloned().unwrap_or_default();
        let mut out = Vec::new();
        crate::regions::instantiate(self.items, generic, &table, &mut map, &source, &mut out);
        Some(out)
    }

    /// Add the candidates of the parameter just walked, whose own bound
    /// lifetimes start at `first`.
    fn elision_candidates(&mut self, written: &TypeRef, first: u32) {
        let elided = |bound: &u32| self.names.iter().all(|(_, named)| *named != Some(*bound));
        let mut own: Vec<_> = (first..self.bound)
            .filter(elided)
            .map(|bound| Some(FnRegion::Bound(bound)))
            .collect();
        let mut named = Vec::new();
        crate::regions::written_lifetimes(written, false, &mut named);
        for lifetime in named.into_iter().filter(|l| !l.is_anonymous()) {
            let region = if lifetime.is_static() {
                Some(FnRegion::Static)
            } else if let Some((_, bound)) =
                self.names.iter().find(|(name, _)| *name == lifetime.name)
            {
                bound.map(FnRegion::Bound)
            } else {
                let free = self.free.iter().position(|l| l.name == lifetime.name);
                free.map(|i| FnRegion::Free(i as u32))
            };
            if !own.contains(&region) {
                own.push(region);
            }
        }
        self.elision.extend(own);
    }

    fn elision_regions(&mut self, written: &TypeRef, ty: Ty) -> Vec<FnRegion> {
        let mut errors = Vec::new();
        let mut view = Builder {
            items: self.items,
            scope: self.scope,
            names: self.names.clone(),
            bound: self.bound,
            free: self.free.clone(),
            captures: self.captures.clone(),
            projections: self.projections.clone(),
            inputs: self.inputs.clone(),
            elision: self.elision.clone(),
            nested_constraints: Vec::new(),
            nested: self.nested,
            output: self.output,
            enclosing: self.enclosing,
            elision_only: true,
            in_impl_header: self.in_impl_header,
            errors: &mut errors,
        };
        view.walk(written, ty)
    }

    fn walk(&mut self, written: &TypeRef, ty: Ty) -> Vec<FnRegion> {
        // Only an immediately enclosing reference supplies the default object
        // lifetime. Containers establish a new defaulting context.
        let enclosing = self.enclosing.take();
        if let TypeRef::Path(path) = written
            && path.as_name() == Some(flux_intern::kw::SelfUpper)
        {
            // Self carries the enclosing item's regions outside this binder.
            // A pointer stored in the type itself captures them too.
            return self.capture(written, ty);
        }
        if let TypeRef::Path(path) = written
            && let Ok(flux_hir::def_map::Resolved::Def(flux_hir::def_map::Def::TypeAlias(id))) =
                self.items
                    .resolve(self.scope.module, path, flux_hir::def_map::Ns::Types)
        {
            if crate::regions::slots(self.items, ty) == 0 {
                return self.capture(written, ty);
            }
            if let Some(row) = self.alias(path, id, ty) {
                return row;
            }
            self.errors.push((
                path.range(path.segments.len().saturating_sub(1), TextRange::default()),
                "region-bearing aliases inside function pointers are not supported yet".into(),
            ));
            return self.capture(written, ty);
        }
        match (written, ty.kind()) {
            (
                TypeRef::Ref {
                    lifetime,
                    amp,
                    pointee,
                    ..
                },
                TyKind::Ref(_, inner),
            ) => {
                let region = self.lifetime(*lifetime, *amp);
                let previous = self.enclosing.replace(region);
                let mut row = vec![region];
                row.extend(self.walk(pointee, inner));
                self.enclosing = previous;
                row
            }
            (TypeRef::Dyn(d), TyKind::Dynamic(dynamic)) => {
                use crate::regions::Region;
                let default = match d.lifetime {
                    None if !self.elision_only => {
                        crate::regions::object_default_lifetime(self.items, dynamic.trait_)
                    }
                    _ => Ok(None),
                };
                let region = match d.lifetime {
                    Some(l) => Some(self.lifetime(Some(l), l.range)),
                    None if self.elision_only => None,
                    None => Some(match default {
                        Ok(Some(Region::Static)) => FnRegion::Static,
                        _ => enclosing.unwrap_or(FnRegion::Static),
                    }),
                };
                let mut row: Vec<_> = region.into_iter().collect();
                if crate::fn_trait_kind(self.items, dynamic.trait_).is_some() {
                    if let Some(callable) = dynamic.callable
                        && let Some(written) = d.bounds.iter().find_map(|bound| {
                            (self.items.resolve_trait(self.scope.module, bound).0
                                == Some(dynamic.trait_))
                            .then(|| {
                                crate::objects::callable_type_ref(
                                    &bound.path,
                                    &bound.bound_lifetimes,
                                )
                            })
                            .flatten()
                        })
                    {
                        // A callable's argument and result rows belong to its
                        // own signature, like those of a nested pointer.
                        row.extend(self.walk(&written, callable));
                        return row;
                    }
                    // Parenthesized call traits with only independent bound
                    // input regions have no recipe and add no outer slots.
                    let bound_inputs = dynamic.callable.is_none()
                        && d.bounds.iter().any(|bound| {
                            bound
                                .path
                                .args(bound.path.segments.len().saturating_sub(1))
                                .is_some_and(|args| args.parenthesized)
                        });
                    if !bound_inputs
                        && dynamic.args.iter().chain(dynamic.assoc_tys).any(|&ty| {
                            ty.has_params() || crate::regions::slots(self.items, ty) != 0
                        })
                    {
                        self.errors.push((d.range,
                            "callable trait object argument regions inside function pointers are not supported yet".into()));
                    }
                    return row;
                }
                // Match the ordinary object region layout: the object bound,
                // principal arguments, then equalities in declaring-trait order.
                if let Some(bound) = d.bounds.iter().find(|bound| {
                    self.items.resolve_trait(self.scope.module, bound).0 == Some(dynamic.trait_)
                }) {
                    let args = bound.path.args(bound.path.segments.len().saturating_sub(1));
                    if dynamic.quantified.is_none() {
                        let count = self.items.traits[dynamic.trait_].generics.lifetimes.len();
                        for index in 0..count {
                            let written = args.and_then(|args| args.lifetimes.get(index)).copied();
                            row.push(self.lifetime(written, bound.range));
                        }
                        match default {
                            Ok(Some(Region::Param(i))) => row[0] = row[1 + i as usize],
                            Err(()) => self
                                .errors
                                .push((d.range, "ambiguous object lifetime bound".into())),
                            Ok(_) => {}
                        }
                    }
                    for (index, &ty) in dynamic.args.iter().enumerate() {
                        let written = args.and_then(|args| args.types.get(index));
                        row.extend(self.object_argument(written, ty, bound.range));
                    }
                    for (&name, &ty) in dynamic.assoc_names.iter().zip(dynamic.assoc_tys) {
                        let written = args
                            .and_then(|args| {
                                args.bindings.iter().find(|binding| binding.name == name)
                            })
                            .map(|binding| &binding.ty);
                        row.extend(self.object_argument(written, ty, bound.range));
                    }
                }
                row
            }
            (TypeRef::Ptr { pointee, .. }, TyKind::RawPtr(_, inner)) => self.walk(pointee, inner),
            (TypeRef::Array { elem, .. }, TyKind::Array(inner, _))
            | (TypeRef::Slice(elem), TyKind::Slice(inner)) => self.walk(elem, inner),
            (TypeRef::Tuple(written), TyKind::Tuple(types)) => {
                let mut row = Vec::new();
                for (written, &ty) in written.iter().zip(types) {
                    row.extend(self.walk(written, ty));
                }
                row
            }
            (TypeRef::Path(path), TyKind::Alias(alias))
                if crate::regions::has_projection_inputs(self.items, alias) =>
            {
                if let Some(row) = self.projection(path, alias) {
                    return row;
                }
                self.errors.push((
                    path.range(0, TextRange::default()),
                    "function pointer projection inputs are not represented".into(),
                ));
                Vec::new()
            }
            (TypeRef::Path(path), TyKind::Adt(adt, args)) => {
                let def = &self.items.structs[adt.strukt];
                let root = def.generics.lifetimes.len();
                let last = path.segments.len().saturating_sub(1);
                let written_args = path.args(last);
                let has_omitted = written_args.map_or(0, |a| a.types.len()) < args.len();
                let mut row = Vec::new();
                for i in 0..root {
                    let lifetime = written_args.and_then(|a| a.lifetimes.get(i)).copied();
                    row.push(self.lifetime(lifetime, path.range(last, TextRange::default())));
                }
                let mut types = Vec::new();
                for (i, &arg) in args.iter().enumerate() {
                    let regions = if let Some(written) = written_args.and_then(|a| a.types.get(i)) {
                        self.walk(written, arg)
                    } else if self.elision_only || !self.needs_capture(arg) {
                        // An omitted type argument supplies no input elision candidates.
                        Vec::new()
                    } else if let Some(regions) = self.default_argument(
                        def.loc.module,
                        &def.generics,
                        args,
                        i,
                        &row[..root],
                        &types,
                    ) {
                        regions
                    } else {
                        if crate::regions::slots(self.items, arg) != 0 {
                            self.errors.push((path.range(last, TextRange::default()),
                                "region-bearing defaults inside function pointers are not supported yet".into()));
                        }
                        self.capture(written, arg)
                    };
                    row.extend_from_slice(&regions);
                    if has_omitted {
                        types.push(regions);
                    }
                }
                row
            }
            (
                TypeRef::FnPtr {
                    bound_lifetimes,
                    params,
                    ret,
                    ..
                },
                TyKind::FnPtr(sig),
            ) => {
                if sig.regions.is_none_or(|r| r.free == 0) {
                    // Preserve the group used to substitute generic regions.
                    return self.capture(written, ty);
                }
                // Reuse the recipe between the elision and region walks. The
                // inner signature has already been checked by type resolution.
                let key = (written.clone(), sig);
                let nested = if let Some(description) = self.nested.get(&key) {
                    Rc::clone(description)
                } else {
                    let description = Rc::new(describe_with_nested(
                        self.items,
                        self.scope,
                        bound_lifetimes,
                        params,
                        ret,
                        sig,
                        &mut Vec::new(),
                        self.nested,
                    ));
                    self.nested.insert(key, Rc::clone(&description));
                    description
                };
                let mut row: Vec<_> = nested
                    .free
                    .iter()
                    .map(|&lifetime| self.lifetime(Some(lifetime), lifetime.range))
                    .collect();
                if self.elision_only {
                    // Allocate the same indices as the region walk.
                    return Vec::new();
                }
                self.nested_constraints
                    .extend(nested.constraining_free.iter().map(|&i| row[i as usize]));
                for (written, ty) in &nested.captures {
                    row.extend(self.capture(written, *ty));
                }
                row
            }
            _ => self.capture(written, ty),
        }
    }

    fn object_argument(
        &mut self,
        written: Option<&TypeRef>,
        ty: Ty,
        at: TextRange,
    ) -> Vec<FnRegion> {
        if let Some(written) = written {
            return self.walk(written, ty);
        }
        if ty.has_params()
            || ty.has_aliases()
            || ty.has_infer()
            || crate::regions::slots(self.items, ty) != 0
        {
            self.errors.push((at,
                "inherited trait object argument regions inside function pointers are not supported yet".into()));
        }
        Vec::new()
    }
}

/// Variance of the value's free regions and captured type groups. Bound
/// lifetimes are not value slots and must never consume an outer declaration's
/// region table while computing the variance of a field containing a pointer.
pub fn variances(
    items: &ItemTree,
    sigs: &crate::Signatures,
    sig: crate::FnSigTy,
) -> Option<(Vec<crate::regions::Variance>, Vec<crate::regions::Variance>)> {
    use crate::regions::{PartVariances, SlotPart, Variance as V, slot_parts};
    struct Walk<'a> {
        items: &'a ItemTree,
        sigs: &'a crate::Signatures,
        r: &'a FnPtrRegions,
        free: Vec<V>,
        types: Vec<V>,
    }
    impl Walk<'_> {
        fn slot(&mut self, row: &[FnRegion], at: &mut usize, variance: V) -> Option<()> {
            let term = row.get(*at)?;
            *at += 1;
            match *term {
                FnRegion::Free(i) => {
                    let slot = self.free.get_mut(i as usize)?;
                    *slot = slot.join(variance);
                }
                FnRegion::Bound(_) | FnRegion::Static => {}
                FnRegion::Type(_) | FnRegion::Projection(_) => return None,
            }
            Some(())
        }
        fn projection(&mut self, index: u32, depth: u32) -> Option<()> {
            if depth > 64 {
                return None;
            }
            let inputs = self.r.projections.get(index as usize)?.inputs;
            for &input in inputs {
                match input {
                    FnRegion::Free(i) => *self.free.get_mut(i as usize)? = V::Invariant,
                    FnRegion::Type(i) => *self.types.get_mut(i as usize)? = V::Invariant,
                    FnRegion::Projection(i) => self.projection(i, depth + 1)?,
                    FnRegion::Bound(_) | FnRegion::Static => {}
                }
            }
            Some(())
        }
        fn go(&mut self, ty: Ty, row: &[FnRegion], at: &mut usize, variance: V) -> Option<()> {
            if let Some(&FnRegion::Projection(i)) = row.get(*at) {
                let alias = self.r.projections.get(i as usize)?.alias;
                let original = Ty::alias(alias);
                if ty == original
                    || ty == flux_solve::traits::normalize(self.items, self.sigs, &[], original)
                {
                    self.projection(i, 0)?;
                    *at += 1;
                    return Some(());
                }
            }
            if let Some(&FnRegion::Type(i)) = row.get(*at)
                && self.r.types.get(i as usize) == Some(&ty)
            {
                self.types[i as usize] = self.types[i as usize].join(variance);
                *at += 1;
                return Some(());
            }
            if matches!(
                ty.kind(),
                TyKind::Alias(_) | TyKind::Opaque(_) | TyKind::Closure(..) | TyKind::FnDef(_)
            ) {
                return (crate::regions::slots(self.items, ty) == 0).then_some(());
            }
            let mut inner = PartVariances::of(self.items, self.sigs, ty)?;
            let mut result = Some(());
            slot_parts(self.items, ty, |part| {
                if result.is_none() {
                    return;
                }
                result = match part {
                    SlotPart::Own(own) => {
                        (0..own).try_for_each(|_| self.slot(row, at, variance.xform(inner.next())))
                    }
                    SlotPart::Type(ty) => self.go(ty, row, at, variance.xform(inner.next())),
                };
            });
            result
        }
    }
    let r = sig.regions?;
    if sig.inputs_output.len() != r.inputs_output.len() {
        return None;
    }
    let mut cx = Walk {
        items,
        sigs,
        r,
        free: vec![V::Bivariant; r.free as usize],
        types: vec![V::Bivariant; r.types.len()],
    };
    for (i, (&ty, row)) in sig.inputs_output.iter().zip(r.inputs_output).enumerate() {
        let mut at = 0;
        cx.go(
            ty,
            row,
            &mut at,
            if i < sig.params().len() {
                V::Contravariant
            } else {
                V::Covariant
            },
        )?;
        if at != row.len() {
            return None;
        }
    }
    Some((cx.free, cx.types))
}
