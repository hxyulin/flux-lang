//! Method values use the same selected types and source rows as their proof.
use super::*;

impl Cx<'_> {
    /// A trait opaque and its selected implementation have independent
    /// capture layouts. Reconstruct the implementation's result from its
    /// header and arguments before relating it to the normalized call value.
    pub(super) fn impl_opaque_call_result(
        &mut self,
        declaration: flux_ty::Instance,
        implementation: flux_ty::Instance,
        (lifetimes, type_vars): (&[Var], &[Vec<Var>]),
        operands: &[Operand],
        range: TextRange,
    ) -> Option<(Ty, Vec<Var>)> {
        let (items, sigs) = (self.items, self.sigs);
        let flux_hir::Owner::Trait(trait_) = items.functions[declaration.function].owner? else {
            return None;
        };
        let flux_hir::Owner::Impl(imp) = items.functions[implementation.function].owner? else {
            return None;
        };
        let trait_regions = sigs.regions.fns.get(declaration.function)?;
        let impl_regions = sigs.regions.fns.get(implementation.function)?;
        let header_count = 1 + items.traits[trait_].generics.len();
        let impl_count = items.impls[imp].generics.len();
        let (header, _) = declaration.args.split_at_checked(header_count)?;
        let header: Vec<_> = header.iter().map(|&ty| self.normalize(ty)).collect();
        let (header_vars, method_vars) = type_vars.split_at_checked(header_count)?;
        let impl_args = implementation.args.get(..impl_count)?;
        let env = self.caller_region_goals();
        let binding = self.bind_impl(
            imp,
            impl_args,
            &header,
            header_vars,
            lifetimes.get(..trait_regions.owner as usize)?,
            range,
            0,
            Some(&env),
        )?;
        if binding.lifetimes.len() != impl_regions.owner as usize {
            return None;
        }
        let mut impl_lifetimes: Vec<_> = binding
            .lifetimes
            .into_iter()
            .map(|v| v.unwrap_or_else(|| self.fresh()))
            .collect();
        let own_lifetimes = (impl_regions.names.len() as u32).checked_sub(impl_regions.owner)?;
        impl_lifetimes.extend(self.fresh_list(own_lifetimes));
        let declared_early =
            flux_ty::regions::method_early_lifetimes(items, sigs, declaration.function)?;
        let impl_early =
            flux_ty::regions::method_early_lifetimes(items, sigs, implementation.function)?;
        if declared_early.len() != impl_early.len() {
            return None;
        }
        for (declared, selected) in declared_early.into_iter().zip(impl_early) {
            self.equate(
                *lifetimes.get(declared as usize)?,
                *impl_lifetimes.get(selected as usize)?,
                Category::CallArgument,
                range,
            );
        }
        let mut impl_vars: Vec<_> = binding
            .types
            .into_iter()
            .zip(impl_args)
            .map(|(row, &ty)| {
                row.unwrap_or_else(|| {
                    let count = self.slots(ty);
                    self.fresh_list(count)
                })
            })
            .collect();
        impl_vars.extend_from_slice(method_vars);
        let sig = &sigs.fns[implementation.function];
        let selected = self
            .selected_source_signature(implementation.function, range)
            .ok()?;
        let mut map = |region| match region {
            Region::Static => Some(STATIC),
            Region::Param(i) => impl_lifetimes.get(i as usize).copied(),
            Region::Erased | Region::Late(_) => None,
        };
        let args = implementation.args;
        for (i, operand) in operands.iter().enumerate() {
            let (ty, vars) = self.operand_regions(operand);
            let (formal, table) = selected.as_ref().map_or_else(
                || Some((*sig.params.get(i)?, &**impl_regions.params.get(i)?)),
                |sig| sig.params.get(i).map(|p| (p.ty, &*p.regions)),
            )?;
            let row = self.instantiate_sig(formal, table, &mut map, args, &impl_vars)?;
            self.relate_types(
                ty,
                &vars,
                formal.subst(args),
                &row,
                Variance::Covariant,
                Category::CallArgument,
                range,
            );
        }
        let (ret, table) = selected
            .as_ref()
            .map_or((sig.ret, &*impl_regions.ret), |sig| {
                (sig.ret.ty, &*sig.ret.regions)
            });
        let row = self.instantiate_sig(ret, table, &mut map, args, &impl_vars)?;
        Some((ret.subst(args), row))
    }

    /// Cache only within this region check. The selected row keeps the original
    /// function namespace and never becomes a global fact about an erased Ty.
    pub(super) fn selected_source_signature(
        &mut self,
        function: flux_hir::FunctionId,
        range: TextRange,
    ) -> Result<Option<std::rc::Rc<flux_ty::regions::SelectedMethodSignature>>, ()> {
        let Some(flux_hir::Owner::Impl(imp)) = self.items.functions[function].owner else {
            return Ok(None);
        };
        if self.sigs.impl_traits.get(imp).is_none() {
            return Ok(None);
        }
        // The selected-signature walker copies alias-free value rows verbatim.
        // Those methods need neither a query nor stricter value-row handling.
        let original = &self.sigs.fns[function];
        if original
            .params
            .iter()
            .chain([&original.ret])
            .all(|ty| !ty.has_aliases())
        {
            return Ok(None);
        }
        let signature = self
            .selected_source_signatures
            .entry(function)
            .or_insert_with(|| {
                flux_ty::regions::selected_method_signature(self.items, self.sigs, imp, function)
                    .map(std::rc::Rc::new)
            })
            .clone();
        match signature {
            Some(signature) => {
                let original = &self.sigs.fns[function];
                let regions = &self.sigs.regions.fns[function];
                let changed = signature
                    .params
                    .iter()
                    .zip(original.params.iter())
                    .zip(regions.params.iter())
                    .any(|((value, &ty), row)| value.ty != ty || value.regions != *row)
                    || signature.ret.ty != original.ret
                    || signature.ret.regions != regions.ret;
                Ok(changed.then_some(signature))
            }
            None => {
                self.errors.push(Diagnostic::new(
                    range,
                    "selected method signature regions are not represented",
                ));
                Err(())
            }
        }
    }

    pub(super) fn selected_value_shape(
        &mut self,
        ty: Ty,
        vars: Option<Vec<Var>>,
        actual: Ty,
        range: TextRange,
    ) -> Option<Vec<Var>> {
        let expected = self.normalize(ty);
        let actual = self.normalize(actual);
        let vars =
            vars.filter(|vars| expected == actual && vars.len() == self.slots(actual) as usize);
        if vars.is_none() {
            self.errors.push(Diagnostic::new(
                range,
                "selected method value region rows do not match",
            ));
        }
        vars
    }
    pub(super) fn selected_local_shape(
        &mut self,
        ty: Ty,
        vars: Option<Vec<Var>>,
        local: Local,
        range: TextRange,
    ) -> Option<Vec<Var>> {
        let vars = self.selected_value_shape(ty, vars, self.body.locals[local].ty, range)?;
        if vars.len() != self.local_vars(local).len() {
            self.errors.push(Diagnostic::new(
                range,
                "selected method local region rows do not match",
            ));
            return None;
        }
        Some(vars)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_selected_return_rows_diagnose_without_fresh_universals() {
        let source = "trait S{type Item;}struct W<'a,T>(&'a u32,T);impl<'a,T:S>S for W<'a,T>{type Item=(&'a u32,T::Item);}trait M<A>{fn f(&self)->A;}impl<'a,T:S<Item=u32>>M<<W<'a,T>as S>::Item>for W<'a,T>{fn f(&self)-><W<'a,T>as S>::Item{(self.0,0)}}fn main(){}";
        for corruption in 0..3 {
            let (_, root, hir) = flux_hir::lower_text("selected_body_rows.rs", source);
            let mut typed = crate::check_file(&hir);
            assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
            let mir = crate::build_file(&hir, &typed);
            assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
            let (imp, _) = hir
                .items
                .impls
                .iter()
                .find(|(id, data)| {
                    data.file == root
                        && typed
                            .sigs
                            .impl_traits
                            .get(*id)
                            .is_some_and(|t| t.name.as_str() == "M")
                })
                .unwrap();
            let (method, _) = hir
                .items
                .functions
                .iter()
                .find(|(_, data)| data.owner == Some(flux_hir::Owner::Impl(imp)))
                .unwrap();
            let mut body = mir.bodies[method].clone();
            let metadata = typed.sigs.regions.fns.get_mut(method).unwrap();
            let names = metadata.names.len();
            let ret = metadata.params.len();
            match corruption {
                0 => metadata.selected_inputs[ret] = Box::default(),
                1 => metadata.selected_inputs[ret][0].args[0] = Box::default(),
                2 => body.locals[Body::RETURN].ty = Ty::UNIT,
                _ => unreachable!(),
            }
            let requirements = Requirements::default();
            let mut cx = Cx::new(&body, &hir.items, &typed.sigs, &requirements);
            cx.universal_regions();
            assert!(
                cx.errors
                    .iter()
                    .any(|error| error.message.starts_with("selected method")),
                "{:?}",
                cx.errors
            );
            assert_eq!(
                cx.universal.len(),
                names + 1,
                "no unconstrained replacement row"
            );
        }
    }
}
