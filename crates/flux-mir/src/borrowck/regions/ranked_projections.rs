//! Instantiate associated equalities from their written inputs.
use super::*;

#[derive(Clone)]
pub(super) struct ProjectionEquality {
    pub alias: AliasTy,
    pub(super) index: usize,
    input: ProjectionInputRecipe,
    output: Ty,
    row: Box<[Region]>,
}

impl ProjectionEquality {
    fn same_occurrence(&self, other: &Self) -> bool {
        let (left, right) = (&self.input, &other.input);
        if self.output != other.output
            || left.predicate != right.predicate
            || left.traits.bound != right.traits.bound
            || left.traits.args.len() != right.traits.args.len()
            || left.traits.associated_inputs.len() != right.traits.associated_inputs.len()
        {
            return false;
        }
        // Equivalent higher-ranked bounds may declare their binders in
        // different orders. Compare the sharing of each bound lifetime.
        let mut from_left = vec![None; left.traits.bound as usize];
        let mut from_right = vec![None; right.traits.bound as usize];
        let mut equivalent = |left: &[Region], right: &[Region]| {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(&left, &right)| match (left, right) {
                        (Region::Late(a), Region::Late(b)) => {
                            let Some(l) = from_left.get_mut(a as usize) else {
                                return false;
                            };
                            let Some(r) = from_right.get_mut(b as usize) else {
                                return false;
                            };
                            *l.get_or_insert(b) == b && *r.get_or_insert(a) == a
                        }
                        _ => left == right,
                    })
        };
        equivalent(&left.subject, &right.subject)
            && equivalent(&left.traits.lifetimes, &right.traits.lifetimes)
            && equivalent(&left.family, &right.family)
            && left
                .traits
                .args
                .iter()
                .zip(&right.traits.args)
                .all(|(a, b)| equivalent(a, b))
            && left
                .traits
                .associated_inputs
                .iter()
                .zip(&right.traits.associated_inputs)
                .all(|(a, b)| equivalent(a, b))
            && equivalent(&self.row, &other.row)
    }
}

fn extend(
    items: &ItemTree,
    generics: &flux_hir::Generics,
    predicates: &[flux_ty::Predicate],
    inputs: (&[Box<[Region]>], &[TraitRefRegions]),
    projections: &[flux_ty::Projection],
    outputs: &[Box<[Region]>],
    out: &mut Vec<ProjectionEquality>,
) {
    let (subjects, traits) = inputs;
    let mut next = 0;
    for (index, written) in generics.predicates.iter().enumerate() {
        let args = written
            .bound
            .path
            .args(written.bound.path.segments.len().saturating_sub(1));
        for (binding_index, binding) in args.into_iter().flat_map(|a| &a.bindings).enumerate() {
            if let (Some(&predicate), Some(own), Some(rows), Some(projection), Some(output)) = (
                predicates.get(index),
                subjects.get(index),
                traits.get(index),
                projections.get(next),
                outputs.get(next),
            ) && (rows.bound != 0
                || !rows.lifetimes.is_empty()
                || projection.alias.family_lifetimes != 0)
                && flux_ty::fn_trait_kind(items, predicate.trait_ref.trait_).is_none()
                && binding.name == projection.alias.name
            {
                out.push(ProjectionEquality {
                    alias: projection.alias,
                    index: next,
                    input: ProjectionInputRecipe {
                        predicate,
                        subject: own.clone(),
                        traits: rows.clone(),
                        family: rows
                            .associated_inputs
                            .get(binding_index)
                            .cloned()
                            .unwrap_or_default(),
                    },
                    output: projection.ty,
                    row: output.clone(),
                });
            }
            next += 1;
        }
    }
}

pub(super) fn extend_impl(
    items: &ItemTree,
    sigs: &Signatures,
    imp: flux_hir::ImplId,
    out: &mut Vec<ProjectionEquality>,
) {
    if let Some(r) = sigs.regions.impls.get(imp) {
        extend(
            items,
            &items.impls[imp].generics,
            sigs.impl_predicates.get(imp).map_or(&[], |p| &p[..]),
            (&r.bound_selfs, &r.bound_traits),
            sigs.impl_projections.get(imp).map_or(&[], |p| &p[..]),
            &r.projections,
            out,
        );
    }
}

pub(super) fn for_function(
    items: &ItemTree,
    sigs: &Signatures,
    function: flux_hir::FunctionId,
) -> Vec<ProjectionEquality> {
    let mut out = Vec::new();
    if let Some(flux_hir::Owner::Impl(imp)) = items.functions[function].owner {
        extend_impl(items, sigs, imp, &mut out);
    }
    if let Some(flux_hir::Owner::Trait(owner)) = items.functions[function].owner
        && let Some(full) = flux_ty::regions::trait_bound_schemes(items, sigs, owner)
    {
        extend(
            items,
            &full.schema,
            &full.predicates,
            (&full.subjects, &full.traits),
            &sigs.traits[owner].header_projections,
            &full.projections,
            &mut out,
        );
    }
    if let Some(r) = sigs.regions.fns.get(function) {
        extend(
            items,
            &items.functions[function].generics,
            sigs.fn_predicates.get(function).map_or(&[], |p| &p[..]),
            (&r.bound_selfs, &r.bound_traits),
            sigs.fn_projections.get(function).map_or(&[], |p| &p[..]),
            &r.projections,
            &mut out,
        );
    }
    out
}

impl Cx<'_> {
    /// Read the associated value using the owner lifetime arguments of this
    /// impl bound occurrence in the selected impl's region namespace.
    pub(super) fn impl_owned_equality_output(
        &mut self,
        scheme: &ProjectionEquality,
        alias: AliasTy,
        lifetimes: &[Option<Var>],
        args: &[Ty],
        type_vars: &[Vec<Var>],
    ) -> Option<Vec<Var>> {
        let input = &scheme.input;
        if input.traits.bound != 0 || scheme.alias.args.len() != input.traits.args.len() + 1 {
            return None;
        }
        let mut map = |region| match region {
            Region::Static => Some(STATIC),
            Region::Param(i) => lifetimes.get(i as usize).copied().flatten(),
            Region::Erased | Region::Late(_) => None,
        };
        let owner: Vec<_> = input
            .traits
            .lifetimes
            .iter()
            .copied()
            .map(&mut map)
            .collect::<Option<_>>()?;
        let rows = std::iter::once(&input.subject).chain(&input.traits.args);
        let inputs: Vec<_> = scheme
            .alias
            .args
            .iter()
            .zip(rows)
            .map(|(&ty, row)| self.instantiate_sig(ty, row, &mut map, args, type_vars))
            .collect::<Option<_>>()?;
        self.ordinary_projection_output(alias, &owner, &inputs)
    }

    /// Erased keys may coincide for distinct owner lifetime occurrences.
    pub(super) fn caller_projection_equality(
        &self,
        alias: AliasTy,
    ) -> Result<Option<ProjectionEquality>, ()> {
        let mut matches = self
            .env_projection_equalities
            .iter()
            .filter(|scheme| scheme.alias == alias);
        let Some(first) = matches.next() else {
            return Ok(None);
        };
        if matches.all(|other| first.same_occurrence(other)) {
            Ok(Some(first.clone()))
        } else {
            Err(())
        }
    }

    pub(super) fn projection_equality_output(
        &mut self,
        scheme: &ProjectionEquality,
        owner: &[Var],
        inputs: &[Vec<Var>],
        family: &[Var],
    ) -> Option<Vec<Var>> {
        let ProjectionInputRecipe {
            subject,
            traits,
            family: family_recipe,
            ..
        } = &scheme.input;
        if owner.len() != traits.lifetimes.len() || inputs.len() != traits.args.len() + 1 {
            return None;
        }
        if family.len() != scheme.alias.family_lifetimes as usize {
            return None;
        }
        let mut bound = vec![None; traits.bound as usize];
        if family_recipe.len() != family.len() {
            return None;
        }
        for (recipe, actual) in std::iter::once((family_recipe.as_ref(), family))
            .chain(std::iter::once((traits.lifetimes.as_ref(), owner)))
            .chain(std::iter::once((subject.as_ref(), inputs[0].as_slice())))
            .chain(
                traits
                    .args
                    .iter()
                    .zip(&inputs[1..])
                    .map(|(a, b)| (a.as_ref(), b.as_slice())),
            )
        {
            if recipe.len() != actual.len() {
                return None;
            }
            for (&region, &var) in recipe.iter().zip(actual) {
                let expected = match region {
                    Region::Static => Some(STATIC),
                    Region::Param(index) if self.universal_of.contains_key(&(1 + index)) => {
                        Some(1 + index)
                    }
                    Region::Late(index) => {
                        let previous = bound.get_mut(index as usize)?;
                        Some(*previous.get_or_insert(var))
                    }
                    Region::Erased => None,
                    Region::Param(_) => return None,
                };
                if let Some(expected) = expected {
                    self.equate(expected, var, Category::CallArgument, self.call_range);
                }
            }
        }
        let mut map = |region| match region {
            Region::Static => Some(STATIC),
            Region::Param(index) => Some(1 + index),
            Region::Late(index) => bound.get(index as usize).copied().flatten(),
            Region::Erased => None,
        };
        // A tautological equality keeps its written occurrence row rather than
        // recursively trying to select that same abstract output again.
        if scheme.output == Ty::alias(scheme.alias)
            && self.normalize(scheme.output) == scheme.output
        {
            return scheme.row.iter().copied().map(&mut map).collect();
        }
        self.instantiate_sig(scheme.output, &scheme.row, &mut map, &[], &[])
    }
}
