//! Opaque associated equalities use their original declaring bound occurrence.
use super::*;

pub(super) struct OpaqueInstantiation {
    pub args: Vec<Ty>,
    pub rows: Vec<Vec<Var>>,
    pub lifetimes: Vec<Var>,
}

impl Cx<'_> {
    pub(super) fn opaque_instantiation(
        &self,
        opaque: flux_ty::OpaqueTy,
        own: &[Var],
        value: (Ty, &[Var]),
    ) -> Option<OpaqueInstantiation> {
        let owner = self.sigs.regions.fns.get(opaque.function)?;
        let decl = owner.opaques.get(opaque.index as usize)?;
        let mut at = decl.captures.len();
        let mut rows = Vec::with_capacity(opaque.args.len() + 1);
        for &arg in opaque.args {
            let count = flux_ty::regions::slots(self.items, arg);
            rows.push(own.get(at..at + count)?.to_vec());
            at += count;
        }
        if at != own.len() {
            return None;
        }
        rows.push(value.1.to_vec());
        let mut args = opaque.args.to_vec();
        args.push(value.0);
        let mut lifetimes = vec![STATIC; owner.names.len()];
        for (index, &capture) in decl.captures.iter().enumerate() {
            if let Region::Param(slot) = capture {
                *lifetimes.get_mut(slot as usize)? = *own.get(index)?;
            }
        }
        Some(OpaqueInstantiation {
            args,
            rows,
            lifetimes,
        })
    }

    pub(super) fn opaque_projection_root<'r>(
        &self,
        mut ty: Ty,
        mut row: &'r [Var],
    ) -> Option<(flux_ty::OpaqueTy, &'r [Var])> {
        if !matches!(ty.kind(), TyKind::Alias(_)) {
            return None;
        }
        while let TyKind::Alias(alias) = ty.kind() {
            ty = alias.self_ty();
            let start = alias.owner_lifetimes as usize;
            row = row.get(start..start + flux_ty::regions::slots(self.items, ty))?;
        }
        let TyKind::Opaque(opaque) = ty.kind() else {
            return None;
        };
        Some((opaque, row))
    }

    pub(super) fn opaque_projection_outlives(&self, ty: Ty, row: &[Var]) -> Option<Vec<Var>> {
        let (opaque, own) = self.opaque_projection_root(ty, row)?;
        let owner = self.sigs.regions.fns.get(opaque.function)?;
        let decl = owner.opaques.get(opaque.index as usize)?;
        if decl.projection_bounds.is_empty() || !self.opaque_bound_metadata(opaque) {
            return None;
        }
        let instance = self.opaque_instantiation(opaque, own, (Ty::opaque(opaque), own))?;
        let map = |region| match region {
            Region::Static => Some(STATIC),
            Region::Param(i) => instance.lifetimes.get(i as usize).copied(),
            Region::Late(_) | Region::Erased => None,
        };
        let mut sources = Vec::new();
        for bound in &decl.projection_bounds {
            if bound.ty.subst(&instance.args) != ty {
                continue;
            }
            let mut inputs = Vec::new();
            flux_ty::regions::instantiate(
                self.items,
                bound.ty,
                &bound.regions,
                &mut { map },
                &|index| {
                    instance
                        .rows
                        .get(index as usize)
                        .into_iter()
                        .flat_map(|row| row.iter().copied())
                        .map(Some)
                        .collect()
                },
                &mut inputs,
            );
            if let Some(inputs) = inputs.into_iter().collect::<Option<Vec<_>>>()
                && self.projection_inputs_equal(&inputs, row)
                && let Some(target) = map(bound.target)
            {
                sources.push(target);
            }
        }
        Some(sources)
    }
}

struct OutputDomain {
    owner: Vec<Var>,
    inputs: Vec<Vec<Var>>,
    ty: Ty,
    output: Vec<Var>,
}

impl Cx<'_> {
    pub(super) fn opaque_inherited_output(
        &mut self,
        alias: AliasTy,
        inputs: &[Vec<Var>],
    ) -> Option<Vec<Var>> {
        if alias.owner_lifetimes != 0
            || alias.family_lifetimes != 0
            || !alias.family_args.is_empty()
        {
            return None;
        }
        let ([ty], [own]) = (alias.args, inputs) else {
            return None;
        };
        let TyKind::Opaque(opaque) = ty.kind() else {
            return None;
        };
        let expected = self.normalize(Ty::alias(alias));
        if expected == Ty::alias(alias) || expected.has_error() || self.family_depth >= 16 {
            return None;
        }
        self.family_depth += 1;
        let result = self
            .opaque_bound_goals(opaque, own)
            .and_then(|goals| self.inherited_projection_from_goals(alias, expected, &goals));
        self.family_depth -= 1;
        result
    }

    pub(super) fn opaque_declares_equality(&self, alias: AliasTy) -> Option<flux_ty::OpaqueTy> {
        let TyKind::Opaque(opaque) = alias.args.first()?.kind() else {
            return None;
        };
        let sig = self
            .sigs
            .opaques
            .get(opaque.function)?
            .get(opaque.index as usize)?;
        let args = flux_solve::traits::opaque_args(opaque);
        sig.projections
            .iter()
            .any(|projection| projection.subst(&args).alias == alias)
            .then_some(opaque)
    }

    pub(super) fn opaque_equality_output(
        &mut self,
        opaque: flux_ty::OpaqueTy,
        alias: AliasTy,
        owner: &[Var],
        inputs: &[Vec<Var>],
    ) -> Option<Vec<Var>> {
        if !self.opaque_bound_metadata(opaque) {
            return None;
        }
        let own = inputs.first()?;
        if own.len() != self.slots(Ty::opaque(opaque)) as usize {
            return None;
        }
        let sig = self
            .sigs
            .opaques
            .get(opaque.function)?
            .get(opaque.index as usize)?;
        let metadata = self.sigs.regions.fns.get(opaque.function)?;
        let declaration = metadata.opaques.get(opaque.index as usize)?;
        let written = self.items.functions[opaque.function]
            .opaques
            .get(opaque.index as usize)?;
        let args = flux_solve::traits::opaque_args(opaque);
        let mut types = Vec::new();
        let mut next = declaration.captures.len();
        for &ty in opaque.args {
            let end = next.checked_add(self.slots(ty) as usize)?;
            types.push(own.get(next..end)?.to_vec());
            next = end;
        }
        if next != own.len() {
            return None;
        }
        types.push(own.clone());
        let mut lifetimes = vec![STATIC; metadata.names.len()];
        for (index, &capture) in declaration.captures.iter().enumerate() {
            if let Region::Param(slot) = capture {
                *lifetimes.get_mut(slot as usize)? = *own.get(index)?;
            }
        }
        // Typed projections follow source binding order. An erased alias alone
        // cannot select between Read<'a>::Out and Read<'b>::Out.
        let mut origins = Vec::new();
        for (bound_index, &origin) in sig.bound_origins.iter().enumerate() {
            let bound = &written.predicates.get(origin as usize)?.bound;
            let last = bound.path.segments.len().saturating_sub(1);
            for binding in bound
                .path
                .args(last)
                .into_iter()
                .flat_map(|args| args.bindings.iter())
            {
                if sig.projections.get(origins.len())?.alias.name != binding.name {
                    return None;
                }
                origins.push(bound_index);
            }
        }
        if origins.len() != sig.projections.len() {
            return None;
        }
        let goal = flux_ty::Predicate {
            self_ty: alias.args[0],
            trait_ref: flux_ty::TraitRef {
                trait_: alias.trait_,
                name: alias.trait_name,
                args: &alias.args[1..],
            },
        };
        let env = self.caller_region_goals();
        let mut found = None;
        for (index, projection) in sig.projections.iter().enumerate() {
            if projection.subst(&args).alias != alias {
                continue;
            }
            let bound = declaration.bounds.get(origins[index])?;
            let owners = (|| {
                let original = self.impl_region_goal_with_inputs(
                    bound.predicate,
                    &bound.subject,
                    &bound.regions,
                    &lifetimes,
                    &args,
                    &types,
                    None,
                    false,
                    Some(&env),
                    None,
                )?;
                let mut owners = Vec::new();
                self.impl_super_goals(original, &mut owners, 0)
                    .then_some(owners)
            })();
            // Complete the original bound/supertrait binder construction even
            // on failure before any equality or domain comparison reads it.
            self.close_known();
            let owners = owners?;
            for candidate in owners
                .iter()
                .filter(|candidate| candidate.predicate == goal)
            {
                let Some(equalities) = self.caller_goal_equalities(
                    std::slice::from_ref(candidate),
                    goal,
                    inputs,
                    owner,
                ) else {
                    continue;
                };
                // Quantified inputs are instantiated at this occurrence. They
                // are not the arbitrary universal variables of the declaration.
                let quantified = if flux_ty::fn_trait_kind(self.items, alias.trait_).is_none() {
                    let mut row = vec![None; candidate.bound.len()];
                    for (&source, &actual) in candidate.lifetimes.iter().zip(owner).chain(
                        candidate
                            .vars
                            .iter()
                            .zip(inputs)
                            .flat_map(|(a, b)| a.iter().zip(b)),
                    ) {
                        if let Some(slot) = candidate.bound.iter().position(|&v| v == source) {
                            row[slot].get_or_insert(actual);
                        }
                    }
                    Some(row)
                } else {
                    None
                };
                let row = self.opaque_projection_at(
                    opaque,
                    index,
                    own,
                    inputs.get(1).map_or(&[], Vec::as_slice),
                    quantified.as_deref(),
                );
                // Instantiating a declared output may select nested ranked
                // metadata. Close its relation on failure as well as success.
                self.close_known();
                let row = row?;
                let key = OutputDomain {
                    owner: candidate.lifetimes.clone(),
                    inputs: candidate.vars.clone(),
                    ty: self.normalize(projection.ty.subst(&args)),
                    output: row,
                };
                if let Some((old, _)) = &found {
                    if !self.opaque_output_domains_equal(old, &key) {
                        self.errors.push(Diagnostic::new(
                            self.call_range,
                            "opaque associated output occurrence is ambiguous",
                        ));
                        return None;
                    }
                } else {
                    found = Some((key, equalities));
                }
            }
        }
        let (domain, equalities) = found?;
        for (a, b) in equalities {
            self.equate(a, b, Category::CallArgument, self.call_range);
        }
        Some(domain.output)
    }
    fn opaque_output_domains_equal(&self, left: &OutputDomain, right: &OutputDomain) -> bool {
        if left.ty != right.ty
            || left.owner.len() != right.owner.len()
            || left.inputs.len() != right.inputs.len()
            || left.output.len() != right.output.len()
            || left
                .inputs
                .iter()
                .zip(&right.inputs)
                .any(|(a, b)| a.len() != b.len())
        {
            return false;
        }
        let equal = |a, b| {
            if self.callable_output_equivalent(a, b) {
                return true;
            }
            match (self.universal_of.get(&a), self.universal_of.get(&b)) {
                (Some(&a), Some(&b)) => self.known(a, b) && self.known(b, a),
                _ => false,
            }
        };
        left.owner
            .iter()
            .zip(&right.owner)
            .chain(
                left.inputs
                    .iter()
                    .flatten()
                    .zip(right.inputs.iter().flatten()),
            )
            .chain(left.output.iter().zip(&right.output))
            .all(|(&a, &b)| equal(a, b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opaque_output_domain_equality_uses_only_existing_facts() {
        let (_, _, hir) = flux_hir::lower_text("main.rs", "fn main(){}");
        let typed = crate::check_file(&hir);
        let body = Body::empty(None);
        let requirements = Requirements::default();
        let mut cx = Cx::new(&body, &hir.items, &typed.sigs, &requirements);
        cx.new_universal("'static".into());
        let a = cx.new_universal("'a".into());
        let b = cx.new_universal("'b".into());
        cx.close_known();
        let domain = |owner| OutputDomain {
            owner: vec![owner],
            inputs: vec![vec![a, b]],
            ty: Ty::new(TyKind::Ref(Mutability::Not, Ty::int(flux_ty::IntTy::U32))),
            output: vec![owner],
        };
        let left = domain(a);
        let right = domain(b);
        assert!(cx.opaque_output_domains_equal(&left, &left));
        assert!(
            !cx.opaque_output_domains_equal(&left, &right),
            "prospective owner equalities are not established input facts"
        );
        assert!(!cx.opaque_output_domains_equal(&left, &domain(STATIC)));
        cx.known_pairs.extend([(a, b), (b, a)]);
        cx.close_known();
        assert!(cx.opaque_output_domains_equal(&left, &right));
        let x = cx.fresh();
        let y = cx.fresh();
        assert!(!cx.opaque_output_domains_equal(&domain(x), &domain(y)));
        cx.equate(x, y, Category::CallArgument, TextRange::default());
        assert!(cx.opaque_output_domains_equal(&domain(x), &domain(y)));
    }
    #[test]
    fn ranked_opaque_queries_close_the_original_universal_relation() {
        let check_known = |cx: &Cx<'_>| {
            assert_eq!(cx.known_edges.offsets.len(), cx.universal.len() + 1);
            for (index, &(var, _)) in cx.universal.iter().enumerate() {
                assert_eq!(cx.universal_of[&var], index as u32);
                assert!(cx.known(0, index as u32));
                assert!(cx.known(index as u32, index as u32));
                if index != 0 {
                    assert!(!cx.known(index as u32, 0));
                }
            }
        };
        let (_, _, hir) =
            flux_hir::lower_text("main.rs", "fn make()->impl Fn(&u32)->u32{|v|*v}fn main(){}");
        let typed = crate::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let make = hir
            .items
            .functions
            .iter()
            .find(|(_, f)| f.name.as_str() == "make")
            .unwrap()
            .0;
        let TyKind::Opaque(opaque) = typed.sigs.fns[make].ret.kind() else {
            panic!("missing opaque output")
        };
        let sig = &typed.sigs.opaques[make][0];
        let args = flux_solve::traits::opaque_args(opaque);
        let goal = sig.predicates[0].subst(&args);
        let alias = sig.projections[0].subst(&args).alias;
        let body = Body::empty(None);
        let requirements = Requirements::default();
        let mut cx = Cx::new(&body, &hir.items, &typed.sigs, &requirements);
        cx.new_universal("'static".into());
        cx.close_known();
        let input = cx.fresh();
        cx.holes.insert(input);
        cx.prove(goal, &[vec![], vec![input]], &[], TextRange::default(), 0);
        assert!(cx.errors.is_empty(), "{:?}", cx.errors);
        assert!(cx.universal.len() > 1);
        check_known(&cx);
        let before = cx.universal.len();
        assert_eq!(
            cx.opaque_equality_output(opaque, alias, &[], &[vec![], vec![input]]),
            Some(vec![])
        );
        assert!(cx.universal.len() > before);
        check_known(&cx);
    }
}
