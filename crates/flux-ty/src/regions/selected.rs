//! Region substitution for a concrete associated type selected at its written occurrence.
use super::*;

/// Normalize only occurrences whose written qualified Self can supply a row.
/// Family projections retain their existing captured-input representation.
pub(super) fn field_type(items: &ItemTree, sigs: &Signatures, written: &TypeRef, ty: Ty) -> Ty {
    match (written, ty.kind()) {
        (TypeRef::Path(path), TyKind::Alias(alias))
            if path.qself.is_some() && !has_declared_projection_inputs(alias) =>
        {
            let output = flux_solve::traits::normalize(items, sigs, &[], ty);
            if output.has_aliases() { ty } else { output }
        }
        (TypeRef::Ptr { pointee, .. }, TyKind::RawPtr(..))
        | (TypeRef::Array { elem: pointee, .. }, TyKind::Array(..))
        | (TypeRef::Slice(pointee), TyKind::Slice(_)) => {
            ty.map_children(|child| field_type(items, sigs, pointee, child))
        }
        (TypeRef::Tuple(elements), TyKind::Tuple(_)) => {
            let mut elements = elements.iter();
            ty.map_children(|child| {
                elements
                    .next()
                    .map_or(child, |written| field_type(items, sigs, written, child))
            })
        }
        (TypeRef::Path(path), TyKind::Adt(..)) => {
            let mut arguments = path
                .args(path.segments.len().saturating_sub(1))
                .into_iter()
                .flat_map(|args| args.types.iter());
            ty.map_children(|child| {
                arguments
                    .next()
                    .map_or(child, |written| field_type(items, sigs, written, child))
            })
        }
        // An outer reference adds an output-outlives obligation on the
        // projection itself. Keep that original subject until declaration
        // checking can prove it, rather than infer it from the normalized RHS.
        _ => ty,
    }
}

/// Fully concrete, region-free occurrences need no syntax-to-output row.
/// Their owner and family requirements still need independent type proofs;
/// lifetime-dependent selected headers retain the ordinary occurrence path.
pub(super) fn closed_type_projection(
    items: &ItemTree,
    sigs: &Signatures,
    alias: crate::AliasTy,
    output: Ty,
) -> bool {
    let closed = |ty: Ty| !ty.has_infer() && is_closed_region_free(items, ty);
    if alias.owner_lifetimes != 0
        || !alias
            .args
            .iter()
            .chain(alias.family_args)
            .copied()
            .all(closed)
        || !closed(output)
    {
        return false;
    }
    let proof = flux_solve::traits::RigidSolver::new(items, sigs, &[], &[], &[]);
    let Some((imp, impl_args)) = proof.select_impl(flux_solve::traits::alias_predicate(alias))
    else {
        return false;
    };
    let Some(metadata) = sigs.regions.impls.get(imp) else {
        return false;
    };
    let row_free = |rows: &TraitRefRegions| {
        rows.bound == 0 && rows.lifetimes.is_empty() && rows.args.iter().all(|row| row.is_empty())
    };
    if !metadata.names.is_empty()
        || !metadata.bounds.is_empty()
        || !metadata.projection_bounds.is_empty()
        || metadata.bound_selfs.iter().any(|row| !row.is_empty())
        || !metadata.bound_traits.iter().all(row_free)
    {
        return false;
    }
    let declaration = sigs
        .regions
        .traits
        .get(alias.trait_)
        .and_then(|regions| {
            regions
                .families
                .iter()
                .find(|(name, _)| *name == alias.name)
        })
        .map(|(_, family)| family);
    let implementation = metadata
        .families
        .iter()
        .find(|(name, _)| *name == alias.name)
        .map(|(_, family)| family);
    if alias.family_lifetimes != 0 && (declaration.is_none() || implementation.is_none()) {
        return false;
    }
    let mut selected_args = impl_args;
    selected_args.extend_from_slice(alias.family_args);
    let declaration_args = alias.template_args();
    for (family, args) in declaration
        .map(|family| (family, declaration_args.as_slice()))
        .into_iter()
        .chain(implementation.map(|family| (family, selected_args.as_slice())))
    {
        // A closed type is static, so Self:'a and T:'a hold for every exact
        // family lifetime occurrence. Nontrivial lifetime relations and
        // lifetime-dependent membership still need their original row proof.
        if family.owner != 0
            || family.names.len() != alias.family_lifetimes as usize
            || !family.value.is_empty()
            || family.bound_selfs.iter().any(|row| !row.is_empty())
            || !family.bound_traits.iter().all(row_free)
            || family.projections.iter().any(|row| !row.is_empty())
            || family.selections.iter().any(|selection| {
                !selection.lifetimes.is_empty()
                    || selection.args.iter().any(|row| !row.is_empty())
                    || selection.alias.owner_lifetimes != 0
                    || selection.alias.family_lifetimes != 0
            })
            || !family.outlives.iter().all(|bound| match *bound {
                Outlives::Region(a, b) => a == b || a == Region::Static,
                Outlives::Type(ty, _) => closed(ty.subst(args)),
            })
        {
            return false;
        }
    }
    let requirements = flux_solve::traits::family_requirements(items, sigs, alias);
    requirements
        .predicates
        .iter()
        .all(|&predicate| proof.holds(predicate, &mut Vec::new()))
        && requirements.projections.iter().all(|&projection| {
            let lhs = proof.normalize_ty(Ty::alias(projection.alias), None);
            let rhs = proof.normalize_rhs(projection);
            !lhs.has_error() && !rhs.has_error() && lhs == rhs
        })
        && proof.normalize_ty(Ty::alias(alias), None) == output
}

/// A generic projection may change type without changing a represented row.
/// Prove every selected edge independently; erased equality alone is not proof
/// that a selected impl's lifetime requirements hold.
pub(super) fn generic_zero_row_projection(
    items: &ItemTree,
    sigs: &Signatures,
    alias: crate::AliasTy,
    output: Ty,
    scope: TypeScope<'_>,
    caller: &[crate::Projection],
) -> bool {
    let proof = flux_solve::traits::RigidSolver::new(
        items,
        sigs,
        scope.bounds,
        caller,
        scope.unsized_params,
    )
    .with_abstract_outputs(scope.bounds);
    let mut check = ZeroRowSelection {
        items,
        sigs,
        env: scope.bounds,
        proof,
        aliases: Vec::new(),
        goals: Vec::new(),
    };
    check.ty(output, 0)
        && check.projection(alias, 0)
        && check.proof.normalize_ty(Ty::alias(alias), None) == output
}

struct ZeroRowSelection<'a> {
    items: &'a ItemTree,
    sigs: &'a Signatures,
    env: &'a [crate::Predicate],
    proof: flux_solve::traits::RigidSolver<'a>,
    aliases: Vec<crate::AliasTy>,
    goals: Vec<crate::Predicate>,
}

/// Check a selected impl's nested memberships when its type arguments
/// contribute no lifetime slots to those memberships.
pub(crate) fn closed_impl_predicates_hold(
    items: &ItemTree,
    sigs: &Signatures,
    imp: flux_hir::ImplId,
    args: &[Ty],
) -> bool {
    let predicates = sigs.impl_predicates.get(imp).map_or(&[][..], |p| p);
    if predicates.is_empty() {
        return true;
    }
    let Some(rows) = sigs.regions.impls.get(imp) else {
        return false;
    };
    if rows.bound_selfs.len() != predicates.len()
        || rows.bound_traits.len() != predicates.len()
        || rows.bound_selfs.iter().any(|row| !row.is_empty())
        || rows
            .bound_traits
            .iter()
            .any(|row| !ZeroRowSelection::row_free(row))
    {
        return false;
    }
    let mut check = ZeroRowSelection {
        items,
        sigs,
        env: &[],
        proof: flux_solve::traits::RigidSolver::new(items, sigs, &[], &[], &[]),
        aliases: Vec::new(),
        goals: Vec::new(),
    };
    predicates.iter().all(|predicate| {
        let predicate = predicate.subst(args);
        is_closed_region_free(items, predicate.self_ty)
            && predicate
                .trait_ref
                .args
                .iter()
                .all(|&ty| is_closed_region_free(items, ty))
            && check.goal(predicate, 0)
    })
}

impl ZeroRowSelection<'_> {
    fn ty(&mut self, ty: Ty, depth: u32) -> bool {
        if depth > 32
            || ty.has_error()
            || ty.has_infer()
            || ty.has_opaques()
            || slots(self.items, ty) != 0
        {
            return false;
        }
        if let TyKind::Alias(alias) = ty.kind() {
            return self.projection(alias, depth + 1);
        }
        ty.children().all(|child| self.ty(child, depth + 1))
    }

    fn goal(&mut self, goal: crate::Predicate, depth: u32) -> bool {
        if depth > 32
            || self.goals.contains(&goal)
            || !self.ty(goal.self_ty, depth + 1)
            || !goal.trait_ref.args.iter().all(|&ty| self.ty(ty, depth + 1))
        {
            return false;
        }
        // Caller memberships and their declared output bounds own these exact
        // abstract types. Do not replace them with a possible concrete impl.
        if flux_solve::traits::in_env(self.sigs, self.env, goal) {
            return true;
        }
        if flux_solve::traits::is_builtin_trait(self.items, goal.trait_ref.trait_, goal.self_ty) {
            return true;
        }
        let Some((imp, args)) = self.proof.select_impl(goal) else {
            return false;
        };
        self.goals.push(goal);
        let result = self.contract(imp, &args, depth + 1);
        self.goals.pop();
        result
    }

    fn contract(&mut self, imp: flux_hir::ImplId, args: &[Ty], depth: u32) -> bool {
        let Some(rows) = self.sigs.regions.impls.get(imp) else {
            return false;
        };
        let predicates = self.sigs.impl_predicates.get(imp).map_or(&[][..], |p| p);
        if depth > 32
            || !rows.names.is_empty()
            || !rows.bounds.is_empty()
            || !rows.projection_bounds.is_empty()
            || !rows.trait_lifetimes.is_empty()
            || !rows.self_ty.is_empty()
            || rows.trait_args.iter().any(|row| !row.is_empty())
            || rows.bound_selfs.iter().any(|row| !row.is_empty())
            || rows.bound_traits.iter().any(|row| !Self::row_free(row))
            || rows.header_selections.iter().any(|row| !row.is_empty())
            || self
                .sigs
                .impl_projections
                .get(imp)
                .is_some_and(|rows| !rows.is_empty())
            || self
                .sigs
                .impl_traits
                .get(imp)
                .and_then(|tr| self.sigs.regions.traits.get(tr.trait_))
                .is_some_and(|rows| !rows.names.is_empty() || !rows.outlives.is_empty())
        {
            return false;
        }
        predicates
            .iter()
            .all(|p| self.goal(p.subst(args), depth + 1))
    }

    fn row_free(row: &TraitRefRegions) -> bool {
        row.bound == 0 && row.lifetimes.is_empty() && row.args.iter().all(|row| row.is_empty())
    }

    fn projection(&mut self, written: crate::AliasTy, depth: u32) -> bool {
        if depth > 32
            || has_declared_projection_inputs(written)
            || self.aliases.contains(&written)
            || !written.args.iter().all(|&ty| self.ty(ty, depth + 1))
        {
            return false;
        }
        // Each input's own projection has already been proved without region
        // adjustments. Its normalized type can now name an exact caller bound.
        let alias = crate::AliasTy {
            args: crate::ty::map_list(written.args, |ty| self.proof.normalize_ty(ty, None)),
            ..written
        };
        let goal = flux_solve::traits::alias_predicate(alias);
        if !self.goal(goal, depth + 1) {
            return false;
        }
        self.aliases.push(written);
        let result = if flux_solve::traits::in_env(self.sigs, self.env, goal) {
            let normalized = self.proof.normalize_ty(Ty::alias(alias), None);
            normalized == Ty::alias(alias) || self.ty(normalized, depth + 1)
        } else if let Some((imp, args)) = self.proof.select_impl(goal) {
            let Some(rows) = self.sigs.regions.impls.get(imp) else {
                self.aliases.pop();
                return false;
            };
            let family_ok = rows
                .families
                .iter()
                .find(|(name, _)| *name == alias.name)
                .is_none_or(|(_, family)| {
                    family.names.is_empty()
                        && family.outlives.is_empty()
                        && family.output_outlives.is_empty()
                        && family.value.is_empty()
                        && family.bound_selfs.iter().all(|row| row.is_empty())
                        && family.bound_traits.iter().all(Self::row_free)
                        && family
                            .output_traits
                            .iter()
                            .all(|(_, row)| Self::row_free(row))
                        && family.projections.iter().all(|row| row.is_empty())
                        && family.selections.iter().all(|selection| {
                            !has_declared_projection_inputs(selection.alias)
                                && selection.lifetimes.is_empty()
                                && selection.args.iter().all(|row| row.is_empty())
                        })
                });
            let selections_ok = rows
                .type_selections
                .iter()
                .filter(|(name, _)| *name == alias.name)
                .flat_map(|(_, selections)| selections.iter())
                .all(|selection| {
                    !has_declared_projection_inputs(selection.alias)
                        && selection.lifetimes.is_empty()
                        && selection.args.iter().all(|row| row.is_empty())
                });
            family_ok
                && selections_ok
                && flux_solve::traits::impl_type(self.sigs, imp, alias.name)
                    .is_some_and(|ty| self.ty(ty.subst(&args), depth + 1))
        } else {
            false
        };
        self.aliases.pop();
        result
    }
}

pub(crate) fn projection(
    items: &ItemTree,
    sigs: &Signatures,
    alias: crate::AliasTy,
    inputs: &[Region],
) -> Option<Vec<Region>> {
    projection_at(items, sigs, alias, inputs, None, 0).map(|(_, row)| row)
}

/// Selects a signature row under its declaration's existing lifetime bounds.
pub(super) fn projection_in_signature(
    items: &ItemTree,
    sigs: &Signatures,
    alias: crate::AliasTy,
    inputs: &[Region],
    assumptions: &[Outlives<Region>],
) -> Option<Vec<Region>> {
    projection_at(items, sigs, alias, inputs, Some(assumptions), 0).map(|(_, row)| row)
}

fn projection_at(
    items: &ItemTree,
    sigs: &Signatures,
    mut alias: crate::AliasTy,
    inputs: &[Region],
    assumptions: Option<&[Outlives<Region>]>,
    depth: u32,
) -> Option<(Ty, Vec<Region>)> {
    if depth >= 32 || has_declared_projection_inputs(alias) {
        return None;
    }
    if alias.args.iter().any(|ty| ty.has_aliases()) {
        let mut args = Vec::with_capacity(alias.args.len());
        for &ty in alias.args {
            if let TyKind::Alias(input) = ty.kind() {
                // A forwarded owner such as Self::Super may change type
                // without adding or changing any input regions.
                if slots(items, ty) != 0 {
                    return None;
                }
                let (actual, row) = projection_at(items, sigs, input, &[], assumptions, depth + 1)?;
                if !row.is_empty() || slots(items, actual) != 0 {
                    return None;
                }
                args.push(actual);
            } else if ty.has_aliases() {
                return None;
            } else {
                args.push(ty);
            }
        }
        alias.args = Ty::list(&args);
    }
    let goal = flux_solve::traits::alias_predicate(alias);
    let (imp, args) = flux_solve::traits::select_impl(items, sigs, goal)?;
    let metadata = sigs.regions.impls.get(imp)?;
    if !metadata.trait_lifetimes.is_empty()
        || !metadata.projection_bounds.is_empty()
        || sigs.regions.traits.get(alias.trait_).is_some_and(|r| {
            // A concrete region-free subject satisfies a static owner
            // bound without adding anything to this projection's row.
            r.outlives.iter().any(|bound| match *bound {
                Outlives::Type(ty, Region::Static) => {
                    let subject = ty.subst(alias.args);
                    subject.has_infer() || !is_closed_region_free(items, subject)
                }
                _ => true,
            })
        })
        || sigs.impl_predicates.get(imp).is_some_and(|predicates| {
            predicates.iter().any(|predicate| {
                let predicate = predicate.subst(&args);
                slots(items, predicate.self_ty) != 0
                    || predicate
                        .trait_ref
                        .args
                        .iter()
                        .any(|&ty| slots(items, ty) != 0)
                    || !items.traits[predicate.trait_ref.trait_]
                        .generics
                        .lifetimes
                        .is_empty()
            })
        })
    {
        return None;
    }
    let binding = bind_header(items, sigs, imp, &args, goal, inputs)?;
    for bound in &metadata.bounds {
        let assumptions = assumptions?;
        let Outlives::Region(a, b) = *bound else {
            return None;
        };
        let (a, b) = (binding.region(a)?, binding.region(b)?);
        if ![a, b]
            .iter()
            .all(|r| matches!(r, Region::Static | Region::Param(_)))
            || !super::resolve::outlives_known(Outlives::Region(a, b), assumptions)
        {
            return None;
        }
    }
    let template = flux_solve::traits::impl_type(sigs, imp, alias.name)?;
    let own = &metadata
        .types
        .iter()
        .find(|(name, _)| *name == alias.name)?
        .1;
    let row = binding.instantiate(template, own)?;
    let instance = template.subst(&args);
    let output = flux_solve::traits::normalize(items, sigs, &[], Ty::alias(alias));
    if instance == output {
        Some((output, row))
    } else if let TyKind::Alias(forwarded) = instance.kind() {
        let (selected, row) = projection_at(items, sigs, forwarded, &row, assumptions, depth + 1)?;
        (selected == output).then_some((selected, row))
    } else if row.is_empty()
        && is_closed_region_free(items, output)
        && closed_projection_children(items, sigs, instance, depth + 1)
    {
        Some((output, row))
    } else {
        None
    }
}

/// A nested selection can change an aggregate's type without changing its
/// region row. Check the written children before accepting the empty row.
fn closed_projection_children(items: &ItemTree, sigs: &Signatures, ty: Ty, depth: u32) -> bool {
    if depth >= 32 || ty.has_infer() || ty.has_error() || slots(items, ty) != 0 {
        return false;
    }
    if !ty.has_aliases() {
        return is_closed_region_free(items, ty);
    }
    if let TyKind::Alias(alias) = ty.kind() {
        let proof = flux_solve::traits::RigidSolver::new(items, sigs, &[], &[], &[]);
        let Some((imp, args)) = proof.select_impl(flux_solve::traits::alias_predicate(alias))
        else {
            return false;
        };
        return flux_solve::traits::instantiate_impl_type(sigs, imp, alias, &args)
            .is_some_and(|value| closed_type_projection(items, sigs, alias, value));
    }
    !ty.has_params()
        && !ty.has_opaques()
        && ty
            .children()
            .all(|child| closed_projection_children(items, sigs, child, depth + 1))
}

/// A closed output still requires a definite membership with matching owner
/// lifetimes. Its zero output slots do not prove the impl header.
pub(super) fn closed_projection(
    items: &ItemTree,
    sigs: &Signatures,
    alias: crate::AliasTy,
    inputs: &[Region],
    output: Ty,
    scope: TypeScope<'_>,
    caller_outlives: &[Outlives<Region>],
) -> Option<Vec<Region>> {
    if alias.family_lifetimes != 0 || !alias.family_args.is_empty() {
        return None;
    }
    let region_free = is_closed_region_free(items, output);
    let memberships = if output.has_params() || alias.args.iter().any(|ty| ty.has_params()) {
        flux_solve::traits::elaborate(sigs, scope.bounds)
    } else {
        Vec::new()
    };
    let projections: Vec<_> = flux_solve::traits::implied_projections(sigs, &memberships)
        .into_iter()
        .filter(|projection| {
            !has_projection_inputs(items, projection.alias)
                && !projection.ty.has_aliases_or_opaques()
                && slots(items, projection.ty) == 0
        })
        .collect();
    let proof = flux_solve::traits::RigidSolver::new(
        items,
        sigs,
        &memberships,
        &projections,
        scope.unsized_params,
    );
    let selection = ClosedSelection {
        items,
        sigs,
        proof,
        memberships: &memberships,
        caller_outlives,
    };
    if !region_free
        && (!selection.static_type(output) || inputs.iter().any(|&r| r != Region::Static))
    {
        return None;
    }
    if selection.proof.normalize_ty(Ty::alias(alias), None) != output {
        return None;
    }
    if region_free {
        selection.prove(flux_solve::traits::alias_predicate(alias), inputs, 0)?;
        Some(Vec::new())
    } else {
        selection.static_value(alias, inputs, 0)?;
        Some(vec![Region::Static; slots(items, output)])
    }
}

fn closed_projection_type(ty: Ty) -> bool {
    !ty.has_error() && !ty.has_infer() && !ty.has_params() && !ty.has_aliases_or_opaques()
}

struct ClosedSelection<'a> {
    items: &'a ItemTree,
    sigs: &'a Signatures,
    proof: flux_solve::traits::RigidSolver<'a>,
    memberships: &'a [crate::Predicate],
    caller_outlives: &'a [Outlives<Region>],
}

impl ClosedSelection<'_> {
    /// Checks type arguments. The caller checks the exact lifetime row.
    fn static_type(&self, ty: Ty) -> bool {
        if !ty.has_params() {
            return closed_projection_type(ty);
        }
        if matches!(ty.kind(), TyKind::Param(_)) {
            return super::resolve::outlives_known(
                Outlives::Type(ty, Region::Static),
                self.caller_outlives,
            ) || self.memberships.iter().any(|predicate| {
                predicate.self_ty == ty
                    && trait_requires_static_self(self.sigs, predicate.trait_ref.trait_)
            });
        }
        !ty.has_error()
            && !ty.has_infer()
            && !ty.has_aliases_or_opaques()
            && ty.children().all(|child| self.static_type(child))
    }

    fn prove(
        &self,
        goal: crate::Predicate,
        inputs: &[Region],
        depth: u32,
    ) -> Option<(flux_hir::ImplId, Binding<'_>)> {
        let (items, sigs) = (self.items, self.sigs);
        if depth >= 32
            || goal.self_ty.has_aliases()
            || goal.trait_ref.args.iter().any(|ty| ty.has_aliases())
            || sigs
                .regions
                .traits
                .get(goal.trait_ref.trait_)
                .is_some_and(|r| !r.outlives.is_empty())
        {
            return None;
        }
        let (imp, args) = self.proof.select_impl(goal)?;
        let args = Ty::list(&args);
        let block = sigs.regions.impls.get(imp)?;
        if !block.projection_bounds.is_empty()
            || block.header_selections.iter().any(|rows| !rows.is_empty())
        {
            return None;
        }
        // The erased solver verified these equalities. Here only types
        // without lifetime slots can use that proof directly.
        if sigs
            .impl_projections
            .get(imp)
            .into_iter()
            .flatten()
            .any(|p| {
                let p = p.subst(args);
                has_declared_projection_inputs(p.alias)
                    || p.alias.args.iter().any(|&ty| slots(items, ty) != 0)
                    || slots(items, p.ty) != 0
            })
        {
            return None;
        }
        let binding = bind_header(items, sigs, imp, args, goal, inputs)?;
        for &bound in &block.bounds {
            let holds = match bound {
                Outlives::Region(from, into) => {
                    let from = binding.region(from)?;
                    let into = binding.region(into)?;
                    from == Region::Static || from == into
                }
                Outlives::Type(ty, into) => {
                    binding.region(into)?;
                    self.static_type(ty.subst(args))
                        && binding
                            .instantiate(ty, &[])?
                            .into_iter()
                            .all(|r| r == Region::Static)
                }
            };
            if !holds {
                return None;
            }
        }
        let predicates = sigs.impl_predicates.get(imp).map_or(&[][..], |p| p);
        if predicates.len() != block.bound_selfs.len()
            || predicates.len() != block.bound_traits.len()
        {
            return None;
        }
        for ((predicate, subjects), owner) in predicates
            .iter()
            .zip(&block.bound_selfs)
            .zip(&block.bound_traits)
        {
            let actual = predicate.subst(args);
            if owner.bound != 0
                || predicate.trait_ref.args.len() != owner.args.len()
                || owner.lifetimes.len()
                    != items.traits[actual.trait_ref.trait_]
                        .generics
                        .lifetimes
                        .len()
            {
                return None;
            }
            let mut nested = owner
                .lifetimes
                .iter()
                .map(|&region| binding.region(region))
                .collect::<Option<Vec<_>>>()?;
            nested.extend(binding.instantiate(predicate.self_ty, subjects)?);
            for (&ty, row) in predicate.trait_ref.args.iter().zip(&owner.args) {
                nested.extend(binding.instantiate(ty, row)?);
            }
            if !nested.is_empty() {
                self.prove(actual, &nested, depth + 1)?;
            }
        }
        Some((imp, binding))
    }

    /// Check the associated value's own rows and every nested selection
    /// before using a static row for its normalized result.
    fn static_value(&self, alias: crate::AliasTy, inputs: &[Region], depth: u32) -> Option<()> {
        if has_declared_projection_inputs(alias)
            || !inputs.iter().all(|&r| r == Region::Static)
            || !alias.args.iter().all(|&ty| self.static_type(ty))
        {
            return None;
        }
        let (imp, binding) =
            self.prove(flux_solve::traits::alias_predicate(alias), inputs, depth)?;
        let block = self.sigs.regions.impls.get(imp)?;
        let template = flux_solve::traits::impl_type(self.sigs, imp, alias.name)?;
        let (_, own) = block.types.iter().find(|(name, _)| *name == alias.name)?;
        if template.has_opaques()
            || template.has_error()
            || template.has_infer()
            || own.len() != slots(self.items, template)
            || !own
                .iter()
                .all(|&r| binding.region(r) == Some(Region::Static))
        {
            return None;
        }
        let (_, selections) = block
            .type_selections
            .iter()
            .find(|(name, _)| *name == alias.name)?;
        fn covered(ty: Ty, selections: &[ProjectionSelection]) -> bool {
            if let TyKind::Alias(alias) = ty.kind()
                && !selections.iter().any(|selection| selection.alias == alias)
            {
                return false;
            }
            ty.children().all(|child| covered(child, selections))
        }
        if !covered(template, selections) {
            return None;
        }
        for selection in selections {
            if selection.args.len() != selection.alias.args.len() {
                return None;
            }
            let mut nested = selection
                .lifetimes
                .iter()
                .map(|&region| binding.region(region))
                .collect::<Option<Vec<_>>>()?;
            for (&arg, row) in selection.alias.args.iter().zip(&selection.args) {
                nested.extend(binding.instantiate(arg, row)?);
            }
            let instance = selection.alias.map_args(|arg| arg.subst(binding.args));
            self.static_value(instance, &nested, depth + 1)?;
        }
        Some(())
    }
}

fn bind_header<'a>(
    items: &'a ItemTree,
    sigs: &Signatures,
    imp: flux_hir::ImplId,
    args: &'a [Ty],
    goal: crate::Predicate,
    inputs: &[Region],
) -> Option<Binding<'a>> {
    let metadata = sigs.regions.impls.get(imp)?;
    let mut binding = Binding {
        items,
        args,
        lifetimes: vec![None; metadata.names.len()],
        types: vec![None; args.len()],
    };
    let trait_args = sigs.impl_traits.get(imp)?.args;
    let owner_count = items.traits[goal.trait_ref.trait_].generics.lifetimes.len();
    if metadata.trait_args.len() != trait_args.len()
        || goal.trait_ref.args.len() != trait_args.len()
        || metadata.trait_lifetimes.len() != owner_count
    {
        return None;
    }
    for (&formal, &actual) in metadata
        .trait_lifetimes
        .iter()
        .zip(inputs.get(..owner_count)?)
    {
        binding.bind_lifetime(formal, actual)?;
    }
    let patterns = std::iter::once(sigs.impls[imp]).chain(trait_args.iter().copied());
    let tables = std::iter::once(&metadata.self_ty).chain(metadata.trait_args.iter());
    let actuals = std::iter::once(goal.self_ty).chain(goal.trait_ref.args.iter().copied());
    let mut at = owner_count;
    for ((pattern, table), actual) in patterns.zip(tables).zip(actuals) {
        let count = slots(items, actual);
        binding.bind(pattern, table, actual, inputs.get(at..at + count)?)?;
        at += count;
    }
    if at != inputs.len() {
        return None;
    }
    if args.iter().zip(&binding.types).any(|(&ty, row)| {
        row.as_ref()
            .map_or(slots(items, ty) != 0, |row| row.len() != slots(items, ty))
    }) {
        return None;
    }
    Some(binding)
}

struct Binding<'a> {
    items: &'a ItemTree,
    args: &'a [Ty],
    lifetimes: Vec<Option<Region>>,
    types: Vec<Option<Vec<Region>>>,
}

impl Binding<'_> {
    fn region(&self, region: Region) -> Option<Region> {
        match region {
            Region::Static => Some(Region::Static),
            Region::Param(i) => self.lifetimes.get(i as usize).copied().flatten(),
            Region::Erased | Region::Late(_) => None,
        }
    }

    fn instantiate(&self, template: Ty, own: &[Region]) -> Option<Vec<Region>> {
        let mut complete = true;
        let mut map = |region| {
            self.region(region).unwrap_or_else(|| {
                complete = false;
                Region::Erased
            })
        };
        let types = |index: u32| {
            self.types
                .get(index as usize)
                .cloned()
                .flatten()
                .unwrap_or_default()
        };
        let mut row = Vec::new();
        instantiate(self.items, template, own, &mut map, &types, &mut row);
        (complete
            && own.len() == slots(self.items, template)
            && row.len() == slots(self.items, template.subst(self.args)))
        .then_some(row)
    }

    fn bind_lifetime(&mut self, formal: Region, actual: Region) -> Option<()> {
        match formal {
            Region::Param(i) => {
                let slot = self.lifetimes.get_mut(i as usize)?;
                if slot.is_some_and(|previous| previous != actual) {
                    return None;
                }
                *slot = Some(actual);
                Some(())
            }
            Region::Static if actual == Region::Static => Some(()),
            _ => None,
        }
    }

    fn bind(&mut self, pattern: Ty, own: &[Region], actual: Ty, row: &[Region]) -> Option<()> {
        let substituted = pattern.subst(self.args);
        if row.len() != slots(self.items, actual)
            || !flux_solve::fn_regions::same_type_with_empty_callable_recipes(
                self.items,
                substituted,
                actual,
            )
        {
            return None;
        }
        if let TyKind::Param(param) = pattern.kind() {
            let slot = self.types.get_mut(param.index as usize)?;
            if slot.as_ref().is_some_and(|previous| previous != row) {
                return None;
            }
            *slot = Some(row.to_vec());
            return Some(());
        }
        let direct = match pattern.kind() {
            TyKind::Ref(..) => 1,
            TyKind::Dynamic(object) => super::object_own_slots(self.items, object),
            TyKind::Adt(adt, _) => self.items.structs[adt.strukt].generics.lifetimes.len(),
            TyKind::Alias(_) | TyKind::Opaque(_) | TyKind::Closure(..) | TyKind::FnPtr(_) => {
                return (own.is_empty() && row.is_empty()).then_some(());
            }
            _ => 0,
        };
        for (&formal, &value) in own.get(..direct)?.iter().zip(row.get(..direct)?) {
            match formal {
                Region::Param(i) => {
                    let slot = self.lifetimes.get_mut(i as usize)?;
                    if slot.is_some_and(|previous| previous != value) {
                        return None;
                    }
                    *slot = Some(value);
                }
                Region::Static if value == Region::Static => {}
                _ => return None,
            }
        }
        let (mut p, mut a) = (direct, direct);
        if substituted != actual
            && p == own.len()
            && a == row.len()
            && matches!(pattern.kind(), TyKind::Dynamic(_))
        {
            // An empty callable recipe and the compact object carry the same
            // row here. Their logical arguments have no further slots to bind.
            return Some(());
        }
        for (pattern, actual) in pattern.children().zip(actual.children()) {
            let pn = slots(self.items, pattern);
            let an = slots(self.items, actual);
            self.bind(pattern, own.get(p..p + pn)?, actual, row.get(a..a + an)?)?;
            p += pn;
            a += an;
        }
        (p == own.len() && a == row.len()).then_some(())
    }
}
