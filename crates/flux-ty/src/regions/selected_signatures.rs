//! Selected projection rows used only for checking an impl method's contract.
use super::*;

/// A comparison type with the row of its exact written occurrence.
pub struct SelectedSignatureType {
    pub ty: Ty,
    pub regions: Box<[Region]>,
}

/// Selected aliases retain their original inputs as separate proof obligations.
pub struct SelectedMethodSignature {
    pub trait_args: Box<[SelectedSignatureType]>,
    pub params: Box<[SelectedSignatureType]>,
    pub ret: SelectedSignatureType,
    pub selections: Box<[(crate::AliasTy, Box<[Region]>)]>,
    /// The prefix checked in the impl header's declaration scope.
    pub header_selection_count: usize,
}

/// Compare explicitly qualified legacy selections from their saved inputs.
/// Existing signature slots are copied; no input lifetime is replayed or invented.
pub fn selected_method_signature(
    items: &ItemTree,
    sigs: &Signatures,
    imp: flux_hir::ImplId,
    method: flux_hir::FunctionId,
) -> Option<SelectedMethodSignature> {
    let block = sigs.regions.impls.get(imp)?;
    let function = &items.functions[method];
    let signature = sigs.fns.get(method)?;
    let regions = sigs.regions.fns.get(method)?;
    let implemented = sigs.impl_traits.get(imp)?;
    if function.owner != Some(flux_hir::Owner::Impl(imp))
        || function.params.len() != signature.params.len()
        || signature.params.len() != regions.params.len()
        || implemented.args.len() != block.trait_args.len()
    {
        return None;
    }
    let mut selections = Vec::new();
    let owner_bounds = flux_solve::traits::owner_predicates(items, sigs, function.owner);
    let method_bounds = flux_solve::traits::predicates_of(items, sigs, method);
    let written_args = items.impls[imp].trait_ref.as_ref()?.path.args(
        items.impls[imp]
            .trait_ref
            .as_ref()?
            .path
            .segments
            .len()
            .saturating_sub(1),
    );
    let mut trait_args = Vec::new();
    for (index, &ty) in implemented.args.iter().enumerate() {
        let row = block.trait_args.get(index)?;
        trait_args.push(match written_args.and_then(|args| args.types.get(index)) {
            Some(written) => select_occurrence(
                items,
                sigs,
                function.loc.module,
                written,
                ty,
                row,
                block.header_selections.get(index + 1).map_or(&[], |s| s),
                &block.outlives,
                &owner_bounds,
                &mut selections,
            )?,
            None => SelectedSignatureType {
                ty,
                regions: row.clone(),
            },
        });
    }
    let header_selection_count = selections.len();
    if !regions.selected_inputs.is_empty()
        && regions.selected_inputs.len() != function.params.len() + 1
    {
        return None;
    }
    let params = function
        .params
        .iter()
        .zip(signature.params.iter())
        .zip(regions.params.iter())
        .enumerate()
        .map(|(index, ((written, &ty), row))| {
            select_occurrence(
                items,
                sigs,
                function.loc.module,
                &written.ty,
                ty,
                row,
                regions.selected_inputs.get(index).map_or(&[], |s| s),
                &regions.outlives,
                &method_bounds,
                &mut selections,
            )
        })
        .collect::<Option<Box<[_]>>>()?;
    let ret = select_occurrence(
        items,
        sigs,
        function.loc.module,
        &function.ret,
        signature.ret,
        &regions.ret,
        regions
            .selected_inputs
            .get(function.params.len())
            .map_or(&[], |s| s),
        &regions.outlives,
        &method_bounds,
        &mut selections,
    )?;
    Some(SelectedMethodSignature {
        trait_args: trait_args.into(),
        params,
        ret,
        selections: selections.into(),
        header_selection_count,
    })
}

#[allow(clippy::too_many_arguments)]
fn select_occurrence(
    items: &ItemTree,
    sigs: &Signatures,
    module: ModuleId,
    written: &TypeRef,
    ty: Ty,
    regions: &[Region],
    inputs: &[ProjectionSelection],
    assumptions: &[Outlives<Region>],
    memberships: &[crate::Predicate],
    selections: &mut Vec<(crate::AliasTy, Box<[Region]>)>,
) -> Option<SelectedSignatureType> {
    let inputs: Vec<_> = inputs
        .iter()
        .filter(|input| input.qualified && !has_declared_projection_inputs(input.alias))
        .cloned()
        .collect();
    let mut next = 0;
    let selected = select(
        items,
        sigs,
        module,
        written,
        ty,
        regions,
        &inputs,
        assumptions,
        memberships,
        &mut next,
        selections,
    )?;
    (next == inputs.len()).then_some(selected)
}

#[allow(clippy::too_many_arguments)]
fn select(
    items: &ItemTree,
    sigs: &Signatures,
    module: ModuleId,
    written: &TypeRef,
    ty: Ty,
    regions: &[Region],
    inputs: &[ProjectionSelection],
    assumptions: &[Outlives<Region>],
    memberships: &[crate::Predicate],
    next: &mut usize,
    selections: &mut Vec<(crate::AliasTy, Box<[Region]>)>,
) -> Option<SelectedSignatureType> {
    if regions.len() != slots(items, ty) {
        return None;
    }
    if !ty.has_aliases() {
        return Some(SelectedSignatureType {
            ty,
            regions: regions.into(),
        });
    }
    if let TypeRef::Path(path) = written
        && path.qself.is_none()
        && let Ok(Resolved::Def(Def::TypeAlias(alias))) = items.resolve(module, path, Ns::Types)
    {
        return select_alias(
            items,
            sigs,
            module,
            path,
            alias,
            ty,
            regions,
            inputs,
            assumptions,
            memberships,
            next,
            selections,
        );
    }
    if let (TypeRef::Path(path), TyKind::Alias(alias)) = (written, ty.kind()) {
        if let Some(qself) = &path.qself
            && !has_declared_projection_inputs(alias)
        {
            // The input walker records qualified receivers before their
            // parent projection. Replay a receiver with no slots first so
            // the parent's proof can use its exact selected type.
            let mut proof_alias = alias;
            let receiver = alias.args[0];
            if receiver.has_aliases() && slots(items, receiver) == 0 {
                let selected = select(
                    items,
                    sigs,
                    module,
                    &qself.ty,
                    receiver,
                    &[],
                    inputs,
                    assumptions,
                    memberships,
                    next,
                    selections,
                )?;
                if !selected.regions.is_empty() {
                    return None;
                }
                let mut args = alias.args.to_vec();
                args[0] = selected.ty;
                proof_alias.args = Ty::list(&args);
            }
            let input = inputs.get(*next)?;
            if input.alias != alias
                || !input.lifetimes.is_empty()
                || input.args.len() != alias.args.len()
                || input
                    .args
                    .iter()
                    .zip(alias.args)
                    .any(|(row, &ty)| row.len() != slots(items, ty))
            {
                return None;
            }
            *next += 1;
            let input_row: Vec<_> = input.args.iter().flatten().copied().collect();
            // Preserve an abstract output promised by the impl or method's
            // bounds, just as the corresponding MIR signature does.
            let normalized =
                flux_solve::traits::normalize_with_memberships(items, sigs, &[], memberships, ty);
            if normalized != ty {
                // Declaration equalities can normalize an abstract family
                // without selecting an impl. An empty row carries no region
                // substitution, but its original membership is still proved.
                let row = if slots(items, normalized) == 0 {
                    Vec::new()
                } else {
                    selected::projection_in_signature(items, sigs, alias, &input_row, assumptions)?
                };
                if row.len() != slots(items, normalized) {
                    return None;
                }
                selections.push((proof_alias, input_row.into()));
                return Some(SelectedSignatureType {
                    ty: normalized,
                    regions: row.into(),
                });
            }
            // An abstract output selects no concrete row. Preserve its exact
            // type/value row, and prove this saved occurrence's owning trait
            // from the original header when comparing the method contract.
            selections.push((proof_alias, input_row.into()));
        }
        return Some(SelectedSignatureType {
            ty,
            regions: regions.into(),
        });
    }
    let (prefix, written_children): (usize, Vec<&TypeRef>) = match (written, ty.kind()) {
        (TypeRef::Ref { pointee, .. }, TyKind::Ref(..)) => (1, vec![pointee]),
        (TypeRef::Ptr { pointee, .. }, TyKind::RawPtr(..))
        | (TypeRef::Array { elem: pointee, .. }, TyKind::Array(..))
        | (TypeRef::Slice(pointee), TyKind::Slice(_)) => (0, vec![pointee]),
        (TypeRef::Tuple(elements), TyKind::Tuple(_)) => (0, elements.iter().collect()),
        (TypeRef::Path(path), TyKind::Adt(adt, _)) => (
            items.structs[adt.strukt].generics.lifetimes.len(),
            path.args(path.segments.len().saturating_sub(1))
                .into_iter()
                .flat_map(|args| args.types.iter())
                .collect(),
        ),
        _ => {
            return Some(SelectedSignatureType {
                ty,
                regions: regions.into(),
            });
        }
    };
    let mut result = regions.get(..prefix)?.to_vec();
    let mut at = prefix;
    let mut children = Vec::new();
    for (index, child) in ty.children().enumerate() {
        let count = slots(items, child);
        let row = regions.get(at..at + count)?;
        let selected = match written_children.get(index) {
            Some(written) => select(
                items,
                sigs,
                module,
                written,
                child,
                row,
                inputs,
                assumptions,
                memberships,
                next,
                selections,
            )?,
            None => SelectedSignatureType {
                ty: child,
                regions: row.into(),
            },
        };
        children.push(selected.ty);
        result.extend_from_slice(&selected.regions);
        at += count;
    }
    if at != regions.len() {
        return None;
    }
    let mut children = children.into_iter();
    let ty = ty.map_children(|_| children.next().expect("one entry per original child"));
    (result.len() == slots(items, ty)).then_some(SelectedSignatureType {
        ty,
        regions: result.into(),
    })
}

/// Replay selections of a written alias argument before rebuilding its
/// expansion. A parameter can be nested or repeated in the expanded type.
#[allow(clippy::too_many_arguments)]
fn select_alias(
    items: &ItemTree,
    sigs: &Signatures,
    module: ModuleId,
    path: &Path,
    alias: TypeAliasId,
    ty: Ty,
    regions: &[Region],
    inputs: &[ProjectionSelection],
    assumptions: &[Outlives<Region>],
    memberships: &[crate::Predicate],
    next: &mut usize,
    selections: &mut Vec<(crate::AliasTy, Box<[Region]>)>,
) -> Option<SelectedSignatureType> {
    let Some(written) = path
        .args(path.segments.len() - 1)
        .filter(|args| !args.types.is_empty())
    else {
        // Projections from the alias definition are not written selections
        // of this signature and do not consume its occurrence table.
        return Some(SelectedSignatureType {
            ty,
            regions: regions.into(),
        });
    };
    let mut errors = Vec::new();
    let metadata = alias_regions(items, alias, Some(&sigs.trait_defaults), &mut errors);
    let template = metadata.ty?;
    let mut arguments: Vec<_> = type_alias_arguments(template, ty)
        .into_iter()
        .map(|arg| arg.unwrap_or(Ty::ERROR))
        .collect();
    arguments.resize(items.type_aliases[alias].generics.params.len(), Ty::ERROR);
    if !errors.is_empty() || template.subst(&arguments) != ty {
        return None;
    }

    #[derive(Clone, Copy)]
    enum Slot {
        Alias,
        Argument(usize, usize),
    }
    let counts: Vec<_> = arguments.iter().map(|&ty| slots(items, ty)).collect();
    let mut positions = Vec::new();
    instantiate(
        items,
        template,
        &metadata.regions,
        &mut |_| Slot::Alias,
        &|i| {
            let index = i as usize;
            (0..counts[index])
                .map(|slot| Slot::Argument(index, slot))
                .collect()
        },
        &mut positions,
    );
    if positions.len() != regions.len() {
        return None;
    }
    let mut own = Vec::new();
    let mut rows: Vec<_> = counts.iter().map(|&count| vec![None; count]).collect();
    for (position, &region) in positions.into_iter().zip(regions) {
        match position {
            Slot::Alias => own.push(region),
            Slot::Argument(argument, index) => {
                if rows[argument][index]
                    .replace(region)
                    .is_some_and(|old| old != region)
                {
                    return None;
                }
            }
        }
    }
    let mut rows = rows
        .into_iter()
        .map(|row| row.into_iter().collect::<Option<Vec<_>>>())
        .collect::<Option<Vec<_>>>()?;
    for (index, written) in written.types.iter().enumerate() {
        let argument = arguments.get_mut(index)?;
        let row = rows.get_mut(index)?;
        let selected = select(
            items,
            sigs,
            module,
            written,
            *argument,
            row,
            inputs,
            assumptions,
            memberships,
            next,
            selections,
        )?;
        *argument = selected.ty;
        *row = selected.regions.into_vec();
    }

    let mut regions = Vec::new();
    instantiate(
        items,
        template,
        &own,
        &mut |r| r,
        &|i| rows[i as usize].clone(),
        &mut regions,
    );
    let ty = template.subst(&arguments);
    (regions.len() == slots(items, ty)).then_some(SelectedSignatureType {
        ty,
        regions: regions.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_method_checks_the_projection_impls_lifetime_bounds() {
        let (_, root, hir) = flux_hir::lower_text(
            "selected_projection_owner_bounds.rs",
            include_str!("../../../../tests/run/selected_projection_owner_bounds.rs"),
        );
        let (mut sigs, diagnostics) = crate::signatures_checked(&hir.items, true, None);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let (imp, implementation) = hir
            .items
            .impls
            .iter()
            .find(|(id, data)| {
                data.file == root
                    && sigs
                        .impl_traits
                        .get(*id)
                        .is_some_and(|t| t.name.as_str() == "Peek")
            })
            .unwrap();
        let method = implementation.functions[0];
        assert!(selected_method_signature(&hir.items, &sigs, imp, method).is_some());

        sigs.regions.fns.get_mut(method).unwrap().outlives = Box::default();
        assert!(selected_method_signature(&hir.items, &sigs, imp, method).is_none());
    }

    #[test]
    fn selected_method_inputs_reject_corruption_and_unused_occurrences() {
        let source = "trait Stream{type Checkpoint;}struct TokenSlice<'a,T>(&'a[T]);struct Checkpoint<T>(T);impl<'a,T>Stream for TokenSlice<'a,T>{type Checkpoint=Checkpoint<Self>;}trait Offset<S=Self>{fn offset(&self,other:&S)->usize;}impl<T>Offset<<TokenSlice<'_,T>as Stream>::Checkpoint>for TokenSlice<'_,T>{fn offset(&self,other:&<TokenSlice<'_,T>as Stream>::Checkpoint)->usize{0}}fn main(){}";
        for corruption in 0..4 {
            let (_, root, hir) = flux_hir::lower_text("selected_method_inputs.rs", source);
            let (mut sigs, diagnostics) = crate::signatures_checked(&hir.items, true, None);
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            let (imp, _) = hir
                .items
                .impls
                .iter()
                .find(|(id, data)| {
                    data.file == root
                        && sigs
                            .impl_traits
                            .get(*id)
                            .is_some_and(|t| t.name.as_str() == "Offset")
                })
                .unwrap();
            let (method, _) = hir
                .items
                .functions
                .iter()
                .find(|(_, data)| data.owner == Some(flux_hir::Owner::Impl(imp)))
                .unwrap();
            assert!(selected_method_signature(&hir.items, &sigs, imp, method).is_some());
            let value_rows = sigs.regions.fns[method].params.clone();
            match corruption {
                0 => {
                    let metadata = sigs.regions.fns.get_mut(method).unwrap();
                    metadata.selected_inputs[1][0].args[0] = vec![Region::Static; 2].into();
                }
                1 => {
                    let metadata = sigs.regions.fns.get_mut(method).unwrap();
                    let mut inputs = metadata.selected_inputs[1].to_vec();
                    inputs.push(inputs[0].clone());
                    metadata.selected_inputs[1] = inputs.into();
                }
                2 => {
                    let metadata = sigs.regions.impls.get_mut(imp).unwrap();
                    let mut inputs = metadata.header_selections[1].to_vec();
                    inputs.push(inputs[0].clone());
                    metadata.header_selections[1] = inputs.into();
                }
                3 => {
                    let metadata = sigs.regions.fns.get_mut(method).unwrap();
                    metadata.selected_inputs[1] = Box::default();
                }
                _ => unreachable!(),
            }
            assert!(selected_method_signature(&hir.items, &sigs, imp, method).is_none());
            assert_eq!(sigs.regions.fns[method].params, value_rows);
        }
    }
}
