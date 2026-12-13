//! Body-level type resolution, written lifetime checks, and placeholder filling.

use super::*;

impl Ctx<'_> {
    pub(super) fn resolve_type_ref(&mut self, ty_ref: TypeRefId) -> Ty {
        self.resolve_body_type(ty_ref, false, false)
    }

    /// What names mean in types written in the body.
    pub(super) fn body_type_scope(&self) -> TypeScope<'_> {
        let (self_supertraits, self_inherited_types) = self.self_namespace.get_or_init(|| {
            let supertraits = flux_solve::traits::associated_self_bounds(
                self.sigs,
                self.self_trait,
                self.self_ty,
            );
            let proof = flux_solve::traits::RigidSolver::new(
                self.items,
                self.sigs,
                &self.param_env,
                &self.caller_projections,
                &self.unsized_params,
            );
            let inherited = flux_solve::traits::associated_self_types(
                self.items,
                self.sigs,
                &supertraits,
                Some(&proof),
            );
            (supertraits, inherited)
        });
        TypeScope {
            opaque_self: None,
            self_ty: self.self_ty,
            self_impl: self.owner_fn.and_then(|f| self.items.impl_of(f)),
            self_supertraits,
            self_inherited_types,
            generics: &self.generics,
            consts: &self.const_params,
            signature_of: None,
            in_fn_pointer: false,
            defer_projection_sizes: false,
            size_sigs: Some(self.sigs),
            in_trait_bound: false,
            in_associated_output_bound: false,
            bounds: &self.param_env,
            lifetime_bounds: &[],
            self_trait: self.self_trait,
            self_types: &[],
            defaults: Some(&self.sigs.trait_defaults),
            struct_fields: Some(&self.sigs.structs),
            lens: Some(&self.lens),
            function: None,
            unsized_params: &self.unsized_params,
        }
    }

    pub(super) fn resolve_body_type(
        &mut self,
        ty_ref: TypeRefId,
        local: bool,
        argument: bool,
    ) -> Ty {
        self.resolve_body_type_with(ty_ref, local, argument, false)
    }

    pub(super) fn resolve_body_type_with(
        &mut self,
        ty_ref: TypeRefId,
        local: bool,
        argument: bool,
        infer_path_lifetimes: bool,
    ) -> Ty {
        self.type_modules.insert(ty_ref, self.module);
        let range = self
            .source_map
            .types
            .get(ty_ref)
            .copied()
            .unwrap_or_default();
        let mut diagnostics = Vec::new();
        let ty = resolve_or_report_with(
            self.items,
            self.module,
            &self.body.types[ty_ref],
            self.body_type_scope(),
            range,
            &mut diagnostics,
            infer_path_lifetimes,
        );
        self.diagnostics.append(&mut diagnostics);
        self.check_written_lifetimes(ty_ref, ty, local, argument);
        let ty = self.fill_placeholders(ty, range);
        if (infer_path_lifetimes
            || (ty.has_infer()
                && matches!(&self.body.types[ty_ref], flux_hir::TypeRef::Path(path) if path.qself.is_some())))
            && let TyKind::Alias(alias) = ty.kind()
        {
            self.body_aliases.insert(ty_ref, alias);
        }
        if ty.has_aliases() {
            let body = self.body;
            self.require_alias_traits(ty, Some(&body.types[ty_ref]), range);
        }
        let ty = self.normalize(ty, range);
        self.register_wf(ty, range, true);
        ty
    }

    /// Checks the lifetimes written in type `ty_ref` of the body, which
    /// resolved to `ty`: each must be in scope, and a struct's as many
    /// as it has. Elided ones are inferred by the borrow checker; flux
    /// enforces explicit static and represented enclosing-binder annotations in MIR.
    pub(super) fn check_written_lifetimes(
        &mut self,
        ty_ref: TypeRefId,
        ty: Ty,
        local: bool,
        argument: bool,
    ) {
        let written = &self.body.types[ty_ref];
        let mut found = Vec::new();
        crate::regions::lifetimes_in(written, &mut found);
        if found.is_empty() {
            return;
        }
        let mut names: Vec<Option<Symbol>> = Vec::new();
        let mut declared = Vec::new();
        let owner = match self.owner_fn {
            Some(f) => self.items.functions[f].owner,
            None => match self.closure_owner {
                crate::ClosureOwner::Const(konst) => self.items.consts[konst].owner,
                crate::ClosureOwner::Function(_) => None,
            },
        };
        let owner_lifetimes = self
            .items
            .owner_generics(owner)
            .map_or(0, |g| g.lifetimes.len());
        for generics in self
            .items
            .owner_generics(owner)
            .into_iter()
            .chain(self.owner_fn.map(|f| &self.items.functions[f].generics))
        {
            names.extend(generics.lifetimes.iter().map(|l| Some(l.name)));
            declared.extend(
                generics
                    .lifetimes
                    .iter()
                    .map(|l| crate::regions::LifetimeName {
                        name: Some(l.name),
                        range: l.range,
                    }),
            );
        }
        // An impl self type may add anonymous owner regions after its named
        // lifetimes. Method lifetimes follow the complete owner prefix, not
        // just the number of lifetimes written in the impl's generic list.
        let metadata = self.owner_fn.and_then(|f| self.sigs.regions.fns.get(f));
        let represented_owner = metadata.is_some_and(|metadata| {
            let owner = metadata.owner as usize;
            owner >= owner_lifetimes
                && metadata.names.get(..owner_lifetimes) == Some(&declared[..owner_lifetimes])
                && metadata
                    .names
                    .get(owner..owner + declared.len() - owner_lifetimes)
                    == Some(&declared[owner_lifetimes..])
        });
        if represented_owner {
            names = metadata
                .unwrap()
                .names
                .iter()
                .map(|name| name.name)
                .collect();
        }
        let mut walker = self.body_walker();
        walker.names = names;
        walker.body = local || argument;
        walker.infer_objects = local || argument;
        walker.scope = TypeScope {
            self_ty: self.self_ty,
            self_impl: walker.scope.self_impl,
            generics: &self.generics,
            consts: &self.const_params,
            bounds: &self.param_env,
            defaults: Some(&self.sigs.trait_defaults),
            struct_fields: Some(&self.sigs.structs),
            ..TypeScope::default()
        };
        let regions = walker.regions(written, ty);
        let errors = std::mem::take(&mut walker.errors);
        // Local named rows already flow through let_regions into MIR's
        // annotation constraints, including closures whose annotations retain
        // the enclosing function's binder identity in MIR.
        let represented_local = local
            && represented_owner
            && metadata.is_some_and(|metadata| {
                regions.len() == crate::regions::slots(self.items, ty)
                    && regions.iter().all(|r| match *r {
                        crate::regions::Region::Erased | crate::regions::Region::Static => true,
                        crate::regions::Region::Param(index) => {
                            (index as usize) < metadata.names.len()
                        }
                        crate::regions::Region::Late(_) => false,
                    })
            });
        let unsupported = errors.is_empty()
            && !represented_local
            && regions.iter().any(|&r| {
                r != crate::regions::Region::Erased
                    && !(local && r == crate::regions::Region::Static)
            });
        for (range, message) in errors {
            self.error(range, message);
        }
        if unsupported
            && !argument
            && let Some(l) = found
                .iter()
                .find(|l| !l.is_anonymous() && !(local && l.is_static()))
        {
            self.error(
                l.range,
                "named lifetimes in types in bodies are not supported yet",
            );
        }
    }

    /// [`InferenceResult::expr_regions`], after reporting the lifetime
    /// arguments of expression paths that flux cannot relate to regions:
    /// on functions and methods themselves, on traits and in patterns, and
    /// on constants whose owner lifetimes cannot be erased.
    pub(super) fn constructor_regions(
        &mut self,
        calls: &ArenaMap<Expr, Instance>,
        consts: &ArenaMap<Expr, ConstInstance>,
        const_arg_regions: &ArenaMap<Expr, crate::regions::TypeArgRegions>,
    ) -> ArenaMap<Expr, Box<[crate::regions::Region]>> {
        const UNSUPPORTED: &str = "lifetime arguments in expressions are not supported yet";
        let body = self.body;
        let mut call_of = FxHashMap::default();
        for (expr, data) in body.exprs.iter() {
            if let Expr::Call { callee, .. } = data {
                call_of.insert(*callee, expr);
            }
        }
        let mut out = ArenaMap::new();
        for (expr, generics) in body.generic_args.iter() {
            let (item, ty) = (generics.item.as_ref(), generics.ty.as_ref());
            let named_call = item.is_some_and(|item| !item.lifetimes.is_empty())
                && (call_of.contains_key(&expr)
                    || matches!(body.exprs[expr], Expr::MethodCall { .. }))
                && calls.get(expr).is_some_and(|instance| {
                    crate::regions::named_call_lifetimes(self.items, self.sigs, instance.function)
                        .is_some()
                });
            // Which of the path's argument lists are related to regions, as
            // the constructor's type or an inherent function's self type.
            let (item_ok, ty_ok) = match body.exprs[expr] {
                Expr::Record { .. } | Expr::Path(Res::Struct(_) | Res::Variant(..))
                    if !generics.self_type =>
                {
                    // `instantiate_adt` takes the item's, else the type's.
                    let written = item.or(ty);
                    let constructor_ty = generics.qualified_constructor.or(generics.alias);
                    let value = match body.exprs[expr] {
                        Expr::Record { .. } => Some(expr),
                        _ => call_of.get(&expr).copied().or_else(|| {
                            let ty = self.expr_types.get(expr).copied();
                            ty.filter(|t| matches!(t.kind(), TyKind::Adt(..)))
                                .map(|_| expr)
                        }),
                    };
                    let value_ty = value.and_then(|v| self.expr_types.get(v).copied());
                    if let (Some(value), Some(value_ty)) = (value, value_ty) {
                        let regions = if let Some(constructor_ty) = constructor_ty {
                            // `Alias::Variant(..)` infers the arguments it leaves out.
                            self.written_type_regions_in(constructor_ty, value_ty, None, true)
                        } else {
                            written.and_then(|written| self.written_adt_regions(written, value_ty))
                        };
                        if let Some(regions) = regions
                            && regions.iter().any(|r| *r != crate::regions::Region::Erased)
                        {
                            out.insert(value, regions);
                        }
                    } else if value.is_none() {
                        let mut lifetimes =
                            written.map_or_else(Vec::new, |w| self.written_lifetimes(w));
                        if let Some(constructor_ty) = constructor_ty {
                            crate::regions::lifetimes_in(
                                &body.types[constructor_ty],
                                &mut lifetimes,
                            );
                        }
                        if lifetimes.iter().any(|l| !l.is_anonymous()) {
                            let message = "lifetimes in function item values are not supported yet";
                            self.report_walker_errors(vec![(self.range(expr), message.to_owned())]);
                        }
                    }
                    (item.is_some(), item.is_none())
                }
                // The self type's are in `call_regions`.
                Expr::Path(Res::Function(_)) => (
                    named_call,
                    calls
                        .get(expr)
                        .is_some_and(|i| self.items.impl_of(i.function).is_some()),
                ),
                Expr::MethodCall { .. } => (named_call, false),
                // Written in the path's type, which `call_regions` has, or
                // reported where it is resolved.
                Expr::Path(Res::Assoc { trait_: None, .. }) => (named_call, true),
                Expr::Path(Res::Assoc { .. }) if const_arg_regions.get(expr).is_some() => {
                    (false, true)
                }
                // The trait's, which `call_regions` has at a call of one of
                // its functions.
                Expr::Path(Res::Assoc {
                    trait_: Some(t), ..
                }) if calls.get(expr).is_some_and(|i| {
                    self.items.functions[i.function].owner == Some(flux_hir::Owner::Trait(t))
                }) =>
                {
                    (named_call, true)
                }
                Expr::Path(Res::Assoc { .. }) => (named_call, false),
                _ => (false, false),
            };
            for (args, ok) in [(item, item_ok), (ty, ty_ok)] {
                if let Some(args) = args
                    && !ok
                    && let (Some(first), Some(last)) =
                        (args.lifetimes.first(), args.lifetimes.last())
                {
                    self.error(
                        TextRange::new(first.range.start(), last.range.end()),
                        UNSUPPORTED,
                    );
                }
            }
            // A by-name constant's owner arguments have no region rows.
            if let Expr::Path(Res::Const(_)) = body.exprs[expr]
                && let Some(ty) = ty
            {
                let mut found = Vec::new();
                for &t in &ty.types {
                    crate::regions::lifetimes_in(&body.types[t], &mut found);
                }
                if let Some(l) = found.iter().find(|l| !l.is_anonymous()) {
                    self.error(
                        l.range,
                        "named lifetimes in types in bodies are not supported yet",
                    );
                }
            }
        }
        for (expr, data) in body.exprs.iter() {
            if let Expr::Record {
                target: RecordTarget::Associated(written),
                ..
            } = data
                && let Some(&ty) = self.expr_types.get(expr)
                && !ty.has_error()
                && crate::regions::slots(self.items, ty) != 0
            {
                let range = self
                    .source_map
                    .types
                    .get(*written)
                    .copied()
                    .unwrap_or_default();
                if let Some(row) = self.self_family_record_regions(*written, ty) {
                    if row.iter().any(|&r| r != crate::regions::Region::Erased) {
                        out.insert(expr, row);
                    }
                } else {
                    self.error(
                        range,
                        "lifetimes in associated record constructors are not supported yet",
                    );
                }
            }
            // Constant operands carry static regions. Check the written
            // owner before allowing an associated constant to use that model.
            if let Expr::Path(Res::Assoc {
                ty: Some(written), ..
            }) = data
                && calls.get(expr).is_none()
                && const_arg_regions.get(expr).is_none()
            {
                let mut found = Vec::new();
                crate::regions::lifetimes_in(&body.types[*written], &mut found);
                if let Some(l) = found.iter().find(|l| !l.is_anonymous())
                    && !consts.get(expr).is_some_and(|instance| {
                        self.constant_owner_regions_hold(*written, *instance, &found)
                    })
                {
                    self.error(
                        l.range,
                        "named lifetimes in types in bodies are not supported yet",
                    );
                }
            }
        }
        for (_, generics) in body.pat_generic_args.iter() {
            for args in [&generics.item, &generics.ty].into_iter().flatten() {
                if let (Some(first), Some(last)) = (args.lifetimes.first(), args.lifetimes.last()) {
                    self.error(
                        TextRange::new(first.range.start(), last.range.end()),
                        "lifetime arguments in patterns are not supported yet",
                    );
                }
            }
        }
        out
    }

    /// Transfer the selected family's lifetimes to the record. An inherited
    /// family needs a definite impl whose header has no unresolved inputs.
    pub(super) fn self_family_record_regions(
        &self,
        written: TypeRefId,
        ty: Ty,
    ) -> Option<Box<[crate::regions::Region]>> {
        use crate::regions::Region;
        let function = self.owner_fn?;
        let enclosing = self.items.impl_of(function)?;
        let &alias = self.body_aliases.get(written)?;
        let flux_hir::TypeRef::Path(path) = &self.body.types[written] else {
            return None;
        };
        let &[prefix, name] = path.segments.as_ref() else {
            return None;
        };
        if prefix != flux_intern::kw::SelfUpper
            || path.qself.is_some()
            || path.anchor != flux_hir::PathAnchor::Plain
        {
            return None;
        }
        if name != alias.name || !alias.family_args.is_empty() {
            return None;
        }
        let imp = if self.items.impls[enclosing].trait_ == Some(alias.trait_) {
            enclosing
        } else {
            if alias.owner_lifetimes != 0
                || !alias.args.iter().all(|&ty| {
                    !ty.has_infer() && crate::regions::is_closed_region_free(self.items, ty)
                })
            {
                return None;
            }
            let proof = flux_solve::traits::RigidSolver::new(self.items, self.sigs, &[], &[], &[]);
            let (imp, args) = proof.select_impl(flux_solve::traits::alias_predicate(alias))?;
            let rows = self.sigs.regions.impls.get(imp)?;
            if !args.is_empty()
                || !rows.names.is_empty()
                || !rows.bounds.is_empty()
                || !rows.projection_bounds.is_empty()
                || rows.bound_selfs.iter().any(|row| !row.is_empty())
                || rows.bound_traits.iter().any(|row| {
                    row.bound != 0
                        || !row.lifetimes.is_empty()
                        || row.args.iter().any(|row| !row.is_empty())
                })
            {
                return None;
            }
            imp
        };
        let metadata = self.sigs.regions.impls.get(imp)?;
        let args = path.args(1);
        let declaration = self.sigs.regions.traits.get(alias.trait_)?;
        let (_, declaration) = declaration.families.iter().find(|(n, _)| *n == name)?;
        let (_, family) = metadata.families.iter().find(|(n, _)| *n == name)?;
        let &(_, output) = self
            .sigs
            .impl_types
            .get(imp)?
            .iter()
            .find(|(n, _)| *n == name)?;
        let definition = self.items.impls[imp]
            .types
            .iter()
            .find(|ty| ty.name == name)?;
        let signature = self.sigs.regions.fns.get(function)?;
        if !definition.generics.params.is_empty()
            || args.is_some_and(|args| !args.types.is_empty())
            || alias.family_lifetimes as usize != definition.generics.lifetimes.len()
            || !declaration.outlives.is_empty()
            || !family.outlives.is_empty()
            || !family.selections.is_empty()
            || output != ty
            || family.value.len() != crate::regions::slots(self.items, ty)
            || family.owner as usize != metadata.names.len()
            || signature.names.get(..family.owner as usize) != Some(metadata.names.as_ref())
        {
            return None;
        }
        let mut walker = self.body_walker();
        let local: Vec<_> = match args {
            Some(args) if !args.lifetimes.is_empty() => args
                .lifetimes
                .iter()
                .map(|&arg| walker.named(arg))
                .collect(),
            _ => vec![Region::Erased; alias.family_lifetimes as usize],
        };
        if !walker.errors.is_empty() {
            return None;
        }
        family
            .value
            .iter()
            .map(|&region| match region {
                Region::Static => Some(Region::Static),
                Region::Param(index) if index < family.owner => Some(region),
                Region::Param(index) => {
                    let chosen = local.get((index - family.owner) as usize).copied()?;
                    // Fresh annotation slots are independent. A repeated
                    // family lifetime needs one shared choice.
                    (chosen != Region::Erased
                        || family.value.iter().filter(|&&r| r == region).count() == 1)
                        .then_some(chosen)
                }
                Region::Erased | Region::Late(_) => None,
            })
            .collect()
    }

    /// Check a written constant owner before lowering the result as a
    /// constant operand with static regions.
    pub(super) fn constant_owner_regions_hold(
        &self,
        written: TypeRefId,
        instance: ConstInstance,
        lifetimes: &[LifetimeRef],
    ) -> bool {
        use crate::regions::{Outlives, Region};
        let (imp, impl_args, owner, predicate) = match self.items.consts[instance.konst].owner {
            Some(flux_hir::Owner::Impl(imp)) => {
                let Some(&template) = self.sigs.impls.get(imp) else {
                    return false;
                };
                (imp, instance.args, template.subst(instance.args), None)
            }
            Some(flux_hir::Owner::Trait(trait_)) => {
                let trait_data = &self.items.traits[trait_];
                let Some(trait_sig) = self.sigs.traits.get(trait_) else {
                    return false;
                };
                if !trait_sig.header_projections.is_empty()
                    || !trait_sig.supertraits.is_empty()
                    || self
                        .sigs
                        .trait_predicates
                        .get(trait_)
                        .is_some_and(|p| !p.is_empty())
                    || instance.args.len() != 1 + trait_data.generics.len()
                    || !instance.args[1..].iter().copied().all(|ty| {
                        crate::regions::slots(self.items, ty) == 0
                            && self.closed_const_owner_type(ty)
                    })
                {
                    return false;
                }
                let goal = flux_solve::traits::trait_self_predicate(self.items, trait_)
                    .subst(instance.args);
                let Some((imp, args)) = flux_solve::traits::select_definite_impl_in(
                    self.items,
                    self.sigs,
                    goal,
                    &self.unsized_params,
                ) else {
                    return false;
                };
                (imp, Ty::list(&args), goal.self_ty, Some(goal))
            }
            None => return false,
        };
        let Some(block) = self.sigs.regions.impls.get(imp) else {
            return false;
        };
        let represented = |&region| match region {
            Region::Static => true,
            Region::Param(index) => (index as usize) < block.names.len(),
            Region::Erased | Region::Late(_) => false,
        };
        if block.self_ty.len() != crate::regions::slots(self.items, self.sigs.impls[imp])
            || !block.self_ty.iter().all(represented)
            || (predicate.is_none() && !block.trait_lifetimes.is_empty())
            || block.trait_args.iter().any(|row| !row.is_empty())
            || block.header_selections.iter().any(|row| !row.is_empty())
            || !block.projection_bounds.is_empty()
            || !crate::regions::closed_impl_predicates_hold(self.items, self.sigs, imp, impl_args)
            || self
                .sigs
                .impl_projections
                .get(imp)
                .is_some_and(|p| !p.is_empty())
        {
            return false;
        }
        if !matches!(owner.kind(), TyKind::Adt(..) | TyKind::Ref(..))
            || !self.closed_const_owner_type(owner)
        {
            return false;
        }

        let mut walker = self.body_walker();
        let constant_impl = match self.closure_owner {
            crate::ClosureOwner::Const(konst) => self.items.consts[konst]
                .owner
                .and_then(flux_hir::Owner::as_impl)
                .and_then(|imp| self.sigs.regions.impls.get(imp)),
            crate::ClosureOwner::Function(_) => None,
        };
        if let Some(caller) = constant_impl {
            walker.names = caller.names.iter().map(|n| n.name).collect();
        }
        walker.infer_unknown_owners = false;
        walker.expand_alias_selections = true;
        walker.selections = Some(Vec::new());
        walker.module = self
            .type_modules
            .get(written)
            .copied()
            .unwrap_or(self.module);
        let row = walker.regions(&self.body.types[written], owner);
        if row.is_empty()
            || !row
                .iter()
                .all(|r| matches!(r, Region::Static | Region::Param(_)))
            || !walker.errors.is_empty()
            || !walker.selected_inputs.is_empty()
            || walker.selections.is_some_and(|s| !s.is_empty())
        {
            return false;
        }
        if block.bounds.is_empty()
            && block.trait_lifetimes.is_empty()
            && row.iter().all(|&r| r == Region::Static)
            && lifetimes.iter().all(|l| l.is_static() || l.is_anonymous())
        {
            return true;
        }
        if row.len() != block.self_ty.len() || !self.constant_result_is_static(instance) {
            return false;
        }

        let assumptions = self
            .owner_fn
            .and_then(|f| self.sigs.regions.fns.get(f))
            .map(|f| &*f.outlives)
            .or_else(|| constant_impl.map(|i| &*i.outlives))
            .unwrap_or_default();
        let outlives = |a, b| {
            matches!(a, Region::Static | Region::Param(_))
                && matches!(b, Region::Static | Region::Param(_))
                && crate::regions::outlives_known(Outlives::Region(a, b), assumptions)
        };
        let mut bindings = vec![None; block.names.len()];
        for (&declared, &written) in block.self_ty.iter().zip(&row) {
            let required = match declared {
                Region::Param(i) => *bindings[i as usize].get_or_insert(written),
                r => r,
            };
            if !outlives(written, required) || !outlives(required, written) {
                return false;
            }
        }
        let map = |r| match r {
            Region::Param(i) => bindings.get(i as usize).copied().flatten(),
            Region::Static => Some(r),
            _ => None,
        };
        if !block.bounds.iter().all(|bound| {
            matches!(*bound, Outlives::Region(a, b)
                if map(a).zip(map(b)).is_some_and(|(a, b)| outlives(a, b)))
        }) {
            return false;
        }
        let requirements = if let Some(predicate) = predicate {
            // The selected impl's trait lifetimes must follow from the
            // written Self occurrence. A lifetime absent from that
            // occurrence cannot be inferred from an erased constant value.
            let Some(trait_lifetimes) = block
                .trait_lifetimes
                .iter()
                .copied()
                .map(map)
                .collect::<Option<Box<_>>>()
            else {
                return false;
            };
            let regions = crate::regions::TraitRefRegions {
                lifetimes: trait_lifetimes,
                args: vec![Box::default(); predicate.trait_ref.args.len()].into(),
                ..Default::default()
            };
            let Some(requirements) = crate::regions::trait_requirements(
                self.items, self.sigs, &predicate, &row, &regions,
            ) else {
                return false;
            };
            requirements
        } else {
            let mut requirements = Vec::new();
            crate::regions::implied_outlives_with_static(
                self.items,
                self.sigs,
                owner,
                &row,
                Some(Region::Static),
                &mut requirements,
            );
            requirements
        };
        requirements
            .iter()
            .all(|requirement| matches!(*requirement, Outlives::Region(a, b) if outlives(a, b)))
    }

    /// Both the trait contract and the chosen definition must have a static
    /// result. Substitution must preserve the declared result's region slots.
    pub(super) fn constant_result_is_static(&self, instance: ConstInstance) -> bool {
        let selected = flux_solve::traits::resolve_const(self.items, self.sigs, instance);
        [instance, selected].into_iter().all(|instance| {
            let Some(&template) = self.sigs.consts.get(instance.konst) else {
                return false;
            };
            let ty = template.subst(instance.args);
            self.closed_const_owner_type(ty)
                && self
                    .sigs
                    .regions
                    .consts
                    .get(instance.konst)
                    .is_some_and(|row| {
                        row.len() == crate::regions::slots(self.items, ty)
                            && row.iter().all(|r| *r == crate::regions::Region::Static)
                    })
        })
    }

    /// Check the type constructors for obligations that the erased
    /// well-formedness check cannot decide. All region slots are checked
    /// separately against the written type.
    pub(super) fn closed_const_owner_type(&self, ty: Ty) -> bool {
        match ty.kind() {
            TyKind::Adt(adt, args) => {
                if self
                    .sigs
                    .struct_predicates
                    .get(adt.strukt)
                    .is_some_and(|p| !p.is_empty())
                    || self
                        .sigs
                        .struct_projections
                        .get(adt.strukt)
                        .is_some_and(|p| !p.is_empty())
                {
                    return false;
                }
                let params = &self.items.structs[adt.strukt].generics.params;
                return args.len() == params.len()
                    && args.iter().zip(params).all(|(&arg, param)| {
                        if param.is_const() {
                            // A symbolic const argument selects a value, but
                            // contributes no type or lifetime obligation.
                            matches!(arg.kind(), TyKind::Param(_) | TyKind::Value(_))
                        } else {
                            self.closed_const_owner_type(arg)
                        }
                    });
            }
            TyKind::Dynamic(object) => {
                if crate::fn_trait_kind(self.items, object.trait_).is_none()
                    || ty
                        .children()
                        .any(|ty| crate::regions::slots(self.items, ty) != 0)
                {
                    return false;
                }
            }
            TyKind::Alias(_)
            | TyKind::Closure(..)
            | TyKind::Error
            | TyKind::FnDef(_)
            | TyKind::Infer(_)
            | TyKind::Opaque(_)
            | TyKind::Param(_) => return false,
            _ => {}
        }
        ty.children()
            .all(|child| self.closed_const_owner_type(child))
    }

    /// A walker of the body's written types, whose lifetimes are those of
    /// the function the body is of.
    pub(super) fn body_walker(&self) -> crate::regions::Walker<'_> {
        let signature = self.owner_fn.and_then(|f| self.sigs.regions.fns.get(f));
        let names = signature.map_or_else(Vec::new, |r| r.names.iter().map(|n| n.name).collect());
        let mut walker = crate::regions::Walker::new(self.items, self.module, names);
        walker.body = true;
        walker.signatures = Some(self.sigs);
        walker.caller_projections = &self.caller_projections;
        walker.caller_outlives = signature
            .map(|r| r.outlives.as_ref())
            .or_else(|| {
                let crate::ClosureOwner::Const(id) = self.closure_owner else {
                    return None;
                };
                match self.items.consts[id].owner? {
                    flux_hir::Owner::Impl(owner) => self
                        .sigs
                        .regions
                        .impls
                        .get(owner)
                        .map(|r| r.outlives.as_ref()),
                    flux_hir::Owner::Trait(owner) => self
                        .sigs
                        .regions
                        .traits
                        .get(owner)
                        .map(|r| r.outlives.as_ref()),
                }
            })
            .unwrap_or_default();
        walker.infer_objects = true;
        walker.infer_unknown_owners = true;
        let owner_impl = self.owner_fn.and_then(|f| self.items.impl_of(f));
        walker.self_regions = owner_impl
            .and_then(|imp| self.sigs.regions.impls.get(imp))
            .map(|r| &*r.self_ty);
        if let Some(imp) = owner_impl
            && let Some(regions) = self.sigs.regions.impls.get(imp)
        {
            walker.self_types = &regions.types;
            walker.self_projection_owner = self
                .sigs
                .impl_traits
                .get(imp)
                .map(|tr| (tr.trait_, regions.trait_lifetimes.clone()));
        } else if let Some(f) = self.owner_fn
            && let Some(flux_hir::Owner::Trait(owner)) = self.items.functions[f].owner
            && let Some(regions) = self.sigs.regions.fns.get(f)
        {
            walker.self_projection_owner = Some((
                owner,
                (0..regions.owner)
                    .map(crate::regions::Region::Param)
                    .collect(),
            ));
        }
        walker.scope = TypeScope {
            self_ty: self.self_ty,
            self_impl: owner_impl,
            self_trait: self.self_trait,
            self_types: owner_impl
                .and_then(|imp| self.sigs.impl_types.get(imp))
                .map_or(&[], |types| types.as_ref()),
            generics: &self.generics,
            consts: &self.const_params,
            bounds: &self.param_env,
            defaults: Some(&self.sigs.trait_defaults),
            struct_fields: Some(&self.sigs.structs),
            ..TypeScope::default()
        };
        walker
    }

    /// Reports the walker's `errors` that are not reported yet.
    pub(super) fn report_walker_errors(&mut self, errors: Vec<(TextRange, String)>) {
        for (range, message) in errors {
            if !self
                .diagnostics
                .iter()
                .any(|d| d.range == range && d.message == message)
            {
                self.error(range, message);
            }
        }
    }

    /// Outside a function, a named lifetime in an expression's path has no
    /// region the borrow checker knows: reported, and true, if `found` has one.
    pub(super) fn unrepresented_lifetimes(&mut self, found: &[flux_hir::LifetimeRef]) -> bool {
        if self.owner_fn.is_some() {
            return false;
        }
        let Some(l) = found.iter().find(|l| !l.is_anonymous() && !l.is_static()) else {
            return false;
        };
        self.error(
            l.range,
            "lifetime arguments in expressions are not supported yet",
        );
        true
    }

    /// The regions of the lifetime arguments `written` for trait `t`, as
    /// many as it has: inferred if none is written.
    pub(super) fn written_trait_lifetimes(
        &mut self,
        t: flux_hir::TraitId,
        written: &SegmentArgs,
    ) -> Option<Box<[crate::regions::Region]>> {
        let got = written.lifetimes.len();
        if got == 0 || self.unrepresented_lifetimes(&written.lifetimes) {
            return None;
        }
        let want = self.items.traits[t].generics.lifetimes.len();
        if got != want {
            let verb = if got == 1 { "was" } else { "were" };
            let plural = |n: usize| if n == 1 { "" } else { "s" };
            self.error(
                written.segment,
                format!(
                    "trait takes {want} lifetime argument{} but {got} lifetime argument{} {verb} supplied",
                    plural(want),
                    plural(got)
                ),
            );
            return None;
        }
        let mut walker = self.body_walker();
        let regions = written.lifetimes.iter().map(|&l| walker.named(l)).collect();
        let errors = walker.errors;
        self.report_walker_errors(errors);
        Some(regions)
    }

    pub(super) fn constant_arg_regions(
        &mut self,
        expr: ExprId,
        instance: ConstInstance,
    ) -> Option<crate::regions::TypeArgRegions> {
        let owner = match self.items.consts[instance.konst].owner? {
            flux_hir::Owner::Trait(owner) => owner,
            flux_hir::Owner::Impl(imp) if self.items.impls[imp].trait_ref.is_none() => {
                let Expr::Path(Res::Assoc {
                    ty: Some(written),
                    trait_: None,
                    ..
                }) = self.body.exprs[expr]
                else {
                    return None;
                };
                let mut lifetimes = Vec::new();
                crate::regions::lifetimes_in(&self.body.types[written], &mut lifetimes);
                if lifetimes
                    .iter()
                    .all(|lifetime| lifetime.is_anonymous() || lifetime.is_static())
                {
                    return None;
                }
                let owner = self.sigs.impls.get(imp)?.subst(instance.args);
                let row = self.written_associated_receiver_regions(expr, written, owner, None)?;
                if row.is_empty() || row.iter().all(|r| *r == crate::regions::Region::Erased) {
                    return None;
                }
                return Some(vec![(crate::regions::IMPL_SELF_ARG, row)]);
            }
            flux_hir::Owner::Impl(_) => return None,
        };
        let carries_regions = !self.items.traits[owner].generics.lifetimes.is_empty()
            || instance
                .args
                .iter()
                .any(|&ty| crate::regions::slots(self.items, ty) != 0);
        if !carries_regions {
            return None;
        }
        let const_impl = match self.closure_owner {
            crate::ClosureOwner::Const(id) => self.items.consts[id]
                .owner
                .and_then(flux_hir::Owner::as_impl),
            crate::ClosureOwner::Function(_) => None,
        };
        let mut tables = Vec::new();
        if let Expr::Path(Res::Assoc { ty, trait_, .. }) = self.body.exprs[expr] {
            if let Some(written) = ty
                && let Some(&self_ty) = instance.args.first()
                && let Some(row) =
                    self.written_associated_receiver_regions(expr, written, self_ty, const_impl)
            {
                tables.push((0, row));
            }
            if trait_ == Some(owner)
                && let Some(written) = self.body.generic_args.get(expr).and_then(|g| g.ty.as_ref())
            {
                for (index, (&ty, &written)) in
                    instance.args[1..].iter().zip(&written.types).enumerate()
                {
                    if let Some(row) = self.written_type_regions_in(written, ty, const_impl, false)
                    {
                        tables.push((index as u32 + 1, row));
                    }
                }
                if let Some(row) = self.written_trait_lifetimes(owner, written) {
                    tables.push((crate::regions::TRAIT_LIFETIMES_ARG, row));
                }
            }
        }
        tables.retain(|(_, row)| row.iter().any(|r| *r != crate::regions::Region::Erased));
        Some(tables)
    }

    /// The lifetimes written in generic arguments `written`, `'_` aside.
    pub(super) fn written_lifetimes(&self, written: &SegmentArgs) -> Vec<flux_hir::LifetimeRef> {
        let mut found = written.lifetimes.to_vec();
        for &t in &written.types {
            crate::regions::lifetimes_in(&self.body.types[t], &mut found);
        }
        found.retain(|l| !l.is_anonymous());
        found
    }

    pub(super) fn inferred_body_alias(&mut self, written: TypeRefId) -> Option<crate::AliasTy> {
        let alias = *self.body_aliases.get(written)?;
        let known = self.known(Ty::alias(alias));
        if known.has_infer() {
            return None;
        }
        match known.kind() {
            TyKind::Alias(alias) => Some(alias),
            _ => None,
        }
    }

    /// Convert the written self type's regions into the function item's
    /// owner and type argument slots. The self type can reorder or repeat them.
    pub(super) fn function_item_self_regions(
        &self,
        def: crate::FnDefTy,
        written: &[crate::regions::Region],
        row: &mut [crate::regions::Region],
    ) -> Option<()> {
        use crate::regions::{Region, instantiate, slots};

        #[derive(Clone, Copy)]
        enum Slot {
            Item(usize),
            Static,
            Untracked,
        }

        let imp = self.items.impl_of(def.function)?;
        let self_ty = *self.sigs.impls.get(imp)?;
        let regions = self.sigs.regions.impls.get(imp)?;
        let owner = def.owner_lifetimes as usize;
        let mut starts = Vec::with_capacity(def.args.len() + 1);
        starts.push(def.fixed_region_count());
        for &arg in def.args {
            starts.push(starts.last()? + slots(self.items, arg));
        }
        let mut self_slots = Vec::new();
        instantiate(
            self.items,
            self_ty,
            &regions.self_ty,
            &mut |region| match region {
                Region::Param(i) if (i as usize) < owner => Slot::Item(i as usize),
                Region::Static => Slot::Static,
                _ => Slot::Untracked,
            },
            &|index| {
                let index = index as usize;
                starts
                    .get(index)
                    .zip(starts.get(index + 1))
                    .map_or_else(Vec::new, |(&start, &end)| {
                        (start..end).map(Slot::Item).collect()
                    })
            },
            &mut self_slots,
        );
        if self_slots.len() != written.len() {
            return None;
        }
        for (slot, &region) in self_slots.into_iter().zip(written) {
            if region == Region::Erased {
                continue;
            }
            match slot {
                Slot::Item(i) if matches!(row[i], Region::Erased) || row[i] == region => {
                    row[i] = region;
                }
                Slot::Static if region == Region::Static => {}
                _ => return None,
            }
        }
        Some(())
    }

    /// The slots of `ty`, the body's type `written` resolved.
    pub(super) fn written_type_regions(
        &mut self,
        written: TypeRefId,
        ty: Ty,
    ) -> Option<Box<[crate::regions::Region]>> {
        self.written_type_regions_in(written, ty, None, false)
    }

    pub(super) fn written_associated_receiver_regions(
        &mut self,
        expr: ExprId,
        written: TypeRefId,
        ty: Ty,
        const_impl: Option<flux_hir::ImplId>,
    ) -> Option<Box<[crate::regions::Region]>> {
        let qualified = self
            .body
            .generic_args
            .get(expr)
            .is_some_and(|args| args.qualified);
        self.written_type_regions_in(written, ty, const_impl, !qualified)
    }

    pub(super) fn written_type_regions_in(
        &mut self,
        written: TypeRefId,
        ty: Ty,
        const_impl: Option<flux_hir::ImplId>,
        infer_root_type_arguments: bool,
    ) -> Option<Box<[crate::regions::Region]>> {
        let mut found = Vec::new();
        crate::regions::lifetimes_in(&self.body.types[written], &mut found);
        let const_header = const_impl
            .or_else(|| {
                let crate::ClosureOwner::Const(id) = self.closure_owner else {
                    return None;
                };
                self.items.consts[id]
                    .owner
                    .and_then(flux_hir::Owner::as_impl)
            })
            .and_then(|imp| self.sigs.regions.impls.get(imp));
        if const_header.is_none() && self.unrepresented_lifetimes(&found) {
            return None;
        }
        let inferred = self.inferred_body_alias(written);
        let mut walker = self.body_walker();
        walker.infer_root_type_arguments = infer_root_type_arguments;
        if let Some(header) = const_header {
            walker.names = header.names.iter().map(|n| n.name).collect();
            walker.self_regions = Some(&header.self_ty);
            walker.self_types = &header.types;
        }
        if ty.has_aliases()
            && let Some(function) = self.owner_fn
        {
            let declaration = &self.items.functions[function];
            walker.module = declaration.loc.module;
            if let Some(generics) = self.items.owner_generics(declaration.owner) {
                walker.add_projection_bounds(generics);
            }
            walker.add_projection_bounds(&declaration.generics);
        }
        walker.inferred_root_alias = inferred;
        walker.module = self
            .type_modules
            .get(written)
            .copied()
            .unwrap_or(self.module);
        let regions = walker.regions(&self.body.types[written], ty);
        let errors = walker.errors;
        self.report_walker_errors(errors);
        Some(regions)
    }

    /// The slots of `ty`, a struct or enum named in an expression's path
    /// with the generic arguments `written`: `S<'a, &'b T>` in
    /// `S::<'a, &'b T> { .. }` or `S::<'a, &'b T>::f`. Type arguments
    /// left out, and `'_`, are inferred.
    pub(super) fn written_adt_regions(
        &mut self,
        written: &SegmentArgs,
        ty: Ty,
    ) -> Option<Box<[crate::regions::Region]>> {
        let found = self.written_lifetimes(written);
        if (found.is_empty() && written.lifetimes.is_empty())
            || self.unrepresented_lifetimes(&found)
        {
            return None;
        }
        let TyKind::Adt(adt, args) = ty.kind() else {
            if ty != Ty::ERROR
                && let Some(&l) = found.first().or(written.lifetimes.first())
            {
                self.error(
                    l.range,
                    "lifetime arguments in expressions are not supported yet",
                );
            }
            return None;
        };
        let def = &self.items.structs[adt.strukt];
        let want = def.generics.lifetimes.len();
        let kind = if def.is_enum() { "enum" } else { "struct" };
        let mut walker = self.body_walker();
        let mut out = Vec::new();
        let got = written.lifetimes.len();
        if got != 0 && got != want {
            let verb = if got == 1 { "was" } else { "were" };
            let plural = |n: usize| if n == 1 { "" } else { "s" };
            walker.errors.push((
                written.segment,
                format!(
                    "{kind} takes {want} lifetime argument{} but {got} lifetime argument{} {verb} supplied",
                    plural(want),
                    plural(got)
                ),
            ));
        }
        if got == want {
            for &l in &written.lifetimes {
                out.push(walker.named(l));
            }
        } else {
            out.extend(std::iter::repeat_n(crate::regions::Region::Erased, want));
        }
        for (i, &arg) in args.iter().enumerate() {
            let n = crate::regions::slots(self.items, arg);
            match written.types.get(i) {
                Some(&t) if n > 0 => out.extend(walker.regions(&self.body.types[t], arg)),
                _ => out.extend(std::iter::repeat_n(crate::regions::Region::Erased, n)),
            }
        }
        let errors = walker.errors;
        self.report_walker_errors(errors);
        Some(out.into())
    }

    /// `ty` with each `_` in it a new variable.
    pub(super) fn fill_placeholders(&mut self, ty: Ty, origin: TextRange) -> Ty {
        if !ty.has_infer() {
            return ty;
        }
        match ty.kind() {
            TyKind::Infer(_) => self.new_var(false, origin),
            TyKind::FnPtr(signature) if signature.regions.is_some() => {
                self.fill_pointer_placeholders(signature, origin)
            }
            TyKind::Dynamic(object) if let Some(signature) = object.callable_signature() => {
                // The callable recipe and its trait arguments repeat the
                // same written types, including the single Output wildcard.
                let callable = self.fill_pointer_placeholders(signature, origin);
                let TyKind::FnPtr(signature) = callable.kind() else {
                    return callable;
                };
                Ty::new(TyKind::Dynamic(crate::DynTy {
                    args: Ty::list(&[Ty::tuple(signature.params())]),
                    assoc_tys: Ty::list(&[signature.ret()]),
                    callable: Some(callable),
                    ..object
                }))
            }
            _ => ty.map_children(|t| self.fill_placeholders(t, origin)),
        }
    }

    /// A pointer's recipe and signature share each captured wildcard. Filling
    /// them independently would leave extra, unconstrained inference variables.
    pub(super) fn fill_pointer_placeholders(
        &mut self,
        signature: crate::FnSigTy,
        origin: TextRange,
    ) -> Ty {
        fn rebuild(
            cx: &mut Ctx<'_>,
            ty: Ty,
            recipe: (&[crate::FnRegion], &mut usize),
            captures: (&[Ty], &[Ty]),
            projections: (
                &[crate::FnProjection],
                &[(crate::AliasTy, Vec<crate::FnRegion>)],
            ),
            origin: TextRange,
        ) -> Ty {
            let (row, next) = recipe;
            if let Some(crate::FnRegion::Projection(index)) = row.get(*next)
                && projections
                    .0
                    .get(*index as usize)
                    .is_some_and(|p| Ty::alias(p.alias) == ty)
            {
                *next += 1;
                return Ty::alias(projections.1[*index as usize].0);
            }
            if let Some(crate::FnRegion::Type(index)) = row.get(*next)
                && captures.0.get(*index as usize) == Some(&ty)
            {
                *next += 1;
                return captures.1[*index as usize];
            }
            match ty.kind() {
                TyKind::Ref(mutable, inner) => {
                    *next += 1;
                    Ty::new(TyKind::Ref(
                        mutable,
                        rebuild(cx, inner, (row, next), captures, projections, origin),
                    ))
                }
                TyKind::Adt(adt, args) => {
                    *next += cx.items.structs[adt.strukt].generics.lifetimes.len();
                    Ty::new(TyKind::Adt(
                        adt,
                        crate::ty::map_list(args, |ty| {
                            rebuild(cx, ty, (row, next), captures, projections, origin)
                        }),
                    ))
                }
                TyKind::Array(inner, length) => Ty::array_of(
                    rebuild(cx, inner, (row, next), captures, projections, origin),
                    cx.fill_placeholders(length, origin),
                ),
                TyKind::Dynamic(object) => {
                    *next += crate::regions::object_own_slots(cx.items, object);
                    let rebuilt = object
                        .map(|ty| rebuild(cx, ty, (row, next), captures, projections, origin));
                    // A callable object's wildcards are in its own recipe.
                    if ty.has_infer() && object.callable_signature().is_some() {
                        return cx.fill_placeholders(ty, origin);
                    }
                    Ty::new(TyKind::Dynamic(rebuilt))
                }
                // A wildcard the recipe does not capture.
                TyKind::Infer(_) => cx.new_var(false, origin),
                _ => ty
                    .map_children(|ty| rebuild(cx, ty, (row, next), captures, projections, origin)),
            }
        }
        let recipe = signature
            .regions
            .expect("pointer recipe checked before filling wildcards");
        let captures: Vec<_> = recipe
            .types
            .iter()
            .map(|&ty| self.fill_placeholders(ty, origin))
            .collect();
        fn replace_captured(ty: Ty, before: &[Ty], after: &[Ty]) -> Ty {
            if let Some(index) = before.iter().position(|&old| old == ty) {
                after[index]
            } else {
                ty.map_children(|child| replace_captured(child, before, after))
            }
        }
        let projections: Vec<_> = recipe
            .projections
            .iter()
            .map(|p| {
                (
                    p.alias
                        .map_args(|arg| replace_captured(arg, recipe.types, &captures)),
                    p.inputs.to_vec(),
                )
            })
            .collect();
        let types: Vec<_> = signature
            .inputs_output
            .iter()
            .zip(recipe.inputs_output)
            .map(|(&ty, row)| {
                rebuild(
                    self,
                    ty,
                    (row, &mut 0),
                    (recipe.types, &captures),
                    (recipe.projections, &projections),
                    origin,
                )
            })
            .collect();
        let rows: Vec<_> = recipe
            .inputs_output
            .iter()
            .map(|row| row.to_vec())
            .collect();
        Ty::new(TyKind::FnPtr(crate::FnSigTy {
            inputs_output: Ty::list(&types),
            regions: Some(crate::FnPtrRegions::intern_with_projections(
                recipe.bound,
                recipe.free,
                &rows,
                &captures,
                &projections,
            )),
            ..signature
        }))
    }

    // Generic items.
}
