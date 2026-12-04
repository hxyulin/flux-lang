//! Region-aware well-formedness of bounded nominal types.
use super::*;

#[derive(Clone)]
struct AdtUse {
    strukt: flux_hir::StructId,
    args: Vec<Ty>,
    lifetimes: Vec<Var>,
    types: Vec<Vec<Var>>,
}

fn has_contract(items: &ItemTree, sigs: &Signatures, strukt: flux_hir::StructId) -> bool {
    let Some(metadata) = sigs.regions.structs.get(strukt) else {
        return false;
    };
    metadata.bound_selfs.iter().any(|row| !row.is_empty())
        || metadata
            .bound_traits
            .iter()
            .any(|row| !row.lifetimes.is_empty() || row.args.iter().any(|row| !row.is_empty()))
        || metadata.projections.iter().any(|row| !row.is_empty())
        || sigs
            .struct_predicates
            .get(strukt)
            .is_some_and(|predicates| {
                predicates.iter().any(|p| {
                    items.traits[p.trait_ref.trait_].lang != Some(flux_intern::sym::sized)
                        && (p.self_ty.has_params()
                            || p.trait_ref.args.iter().any(|ty| ty.has_params()))
                })
            })
}

/// Only argument rows used by a predicate can affect its lifetime proof.
/// A borrowed element T does not make an unrelated A: Allocator obligation
/// region-bearing when A is the concrete global allocator.
fn instance_has_contract(
    items: &ItemTree,
    sigs: &Signatures,
    strukt: flux_hir::StructId,
    args: &[Ty],
) -> bool {
    if !has_contract(items, sigs, strukt) {
        return false;
    }
    let metadata = &sigs.regions.structs[strukt];
    if metadata
        .bound_traits
        .iter()
        .any(|row| !row.lifetimes.is_empty())
    {
        return true;
    }
    let slots = |ty: Ty| flux_ty::regions::slots(items, ty.subst(args));
    sigs.struct_predicates
        .get(strukt)
        .is_some_and(|predicates| {
            predicates.iter().any(|p| {
                let self_ty = p.self_ty.subst(args);
                items.traits[p.trait_ref.trait_].lang != Some(flux_intern::sym::sized)
                    && !flux_solve::traits::is_builtin_trait(items, p.trait_ref.trait_, self_ty)
                    && (flux_ty::regions::slots(items, self_ty) != 0
                        || p.trait_ref.args.iter().any(|&ty| slots(ty) != 0))
            })
        })
        || sigs
            .struct_projections
            .get(strukt)
            .is_some_and(|projections| {
                projections
                    .iter()
                    .any(|p| slots(Ty::alias(p.alias)) != 0 || slots(p.ty) != 0)
            })
}

fn type_has_adt_contract(items: &ItemTree, sigs: &Signatures, ty: Ty) -> bool {
    // Types form a finite interned graph. A nesting limit must not turn a
    // deep scalar tuple into a nominal lifetime obligation.
    let mut pending = vec![ty];
    let mut visited = rustc_hash::FxHashSet::default();
    while let Some(ty) = pending.pop() {
        if !visited.insert(ty) {
            continue;
        }
        if matches!(ty.kind(), TyKind::Adt(adt, args) if instance_has_contract(items, sigs, adt.strukt, args))
        {
            return true;
        }
        pending.extend(ty.children());
    }
    false
}

#[derive(Clone, Copy)]
enum AdtUseContext<'a> {
    Body(TextRange),
    Declaration(&'a [ImplRegionGoal]),
}

/// A declared bound with the lifetimes of its subject and trait reference.
type DeclaredBound = (flux_ty::Predicate, Box<[Region]>, TraitRefRegions);

impl Cx<'_> {
    /// A trait's lifetimes and what its declaration lets its items assume.
    fn trait_environment(
        &mut self,
        owner: flux_hir::TraitId,
    ) -> Option<(Vec<Var>, Vec<ImplRegionGoal>)> {
        self.new_universal("'static".into());
        let regions = self.sigs.regions.traits.get(owner)?;
        let lifetimes: Vec<_> = (0..regions.names.len())
            .map(|i| self.new_universal(format!("'{i}")))
            .collect();
        let map = |r| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => lifetimes.get(i as usize).copied(),
            _ => None,
        };
        for bound in &regions.outlives {
            match *bound {
                Outlives::Region(a, b) => self.known_pairs.extend(map(a).zip(map(b))),
                Outlives::Type(ty, b) => self.known_types.extend(map(b).map(|b| (ty, b))),
            }
        }
        let mut env = Vec::new();
        let bounds = self.trait_owner_bounds(owner, &lifetimes, &mut env)?;
        self.assume_declared_bounds(bounds, &lifetimes, &mut env)
            .then_some((lifetimes, env))
    }

    /// Assumes `Self: owner` in `env`, and returns the trait's other bounds.
    fn trait_owner_bounds(
        &mut self,
        owner: flux_hir::TraitId,
        lifetimes: &[Var],
        env: &mut Vec<ImplRegionGoal>,
    ) -> Option<Vec<DeclaredBound>> {
        let (items, sigs) = (self.items, self.sigs);
        let mut bounds = Vec::new();
        let declared = sigs.trait_predicates.get(owner).map_or(&[][..], |p| p);
        if !declared.is_empty() {
            let (subjects, traits, _) = flux_ty::regions::trait_bound_regions(items, sigs, owner)?;
            if subjects.len() != declared.len() || traits.len() != declared.len() {
                return None;
            }
            bounds.extend(
                declared
                    .iter()
                    .copied()
                    .zip(subjects)
                    .zip(traits)
                    .map(|((predicate, row), traits)| (predicate, row, traits)),
            );
            self.normalization
                .memberships_mut()
                .extend(flux_solve::traits::elaborate(sigs, declared));
        }
        let predicate = flux_solve::traits::trait_self_predicate(items, owner);
        let trait_regions = TraitRefRegions {
            associated_inputs: Box::default(),
            bound: 0,
            lifetimes: (0..lifetimes.len() as u32).map(Region::Param).collect(),
            args: vec![Box::default(); predicate.trait_ref.args.len()].into(),
        };
        self.normalization
            .memberships_mut()
            .extend(flux_solve::traits::elaborate(sigs, &[predicate]));
        let goal = self.impl_region_goal(predicate, &[], &trait_regions, lifetimes, &[], &[])?;
        self.impl_super_goals(goal, env, 0).then_some(bounds)
    }

    /// Adds declared bounds to `env`, each once those its types need are in.
    fn assume_declared_bounds(
        &mut self,
        mut pending: Vec<DeclaredBound>,
        lifetimes: &[Var],
        env: &mut Vec<ImplRegionGoal>,
    ) -> bool {
        let mut complete = true;
        while !pending.is_empty() {
            let count = pending.len();
            let mut remaining = Vec::new();
            for (predicate, row, traits) in pending {
                match self.impl_region_goal_with_inputs(
                    predicate,
                    &row,
                    &traits,
                    lifetimes,
                    &[],
                    &[],
                    None,
                    true,
                    Some(&*env),
                    None,
                ) {
                    Some(goal) => complete &= self.impl_super_goals(goal, env, 0),
                    None => remaining.push((predicate, row, traits)),
                }
            }
            if remaining.len() == count {
                return false;
            }
            pending = remaining;
        }
        complete
    }

    /// Walk type arguments, never nominal field definitions. Fields are checked
    /// once at their declaration, so recursive nominal graphs stay bounded.
    fn adt_uses(
        &mut self,
        ty: Ty,
        vars: &[Var],
        out: &mut Vec<AdtUse>,
        context: AdtUseContext<'_>,
        depth: u32,
    ) -> bool {
        if depth > 64 {
            return false;
        }
        if vars.len() != self.slots(ty) as usize {
            return false;
        }
        match ty.kind() {
            TyKind::Adt(adt, args) => {
                let n = self.items.structs[adt.strukt].generics.lifetimes.len();
                let Some(lifetimes) = vars.get(..n) else {
                    return false;
                };
                let mut next = n;
                let mut types = Vec::new();
                for &arg in args {
                    let count = self.slots(arg) as usize;
                    let Some(row) = vars.get(next..next + count) else {
                        return false;
                    };
                    if !self.adt_uses(arg, row, out, context, depth + 1) {
                        return false;
                    }
                    types.push(row.to_vec());
                    next += count;
                }
                if self.sigs.regions.structs.get(adt.strukt).is_none() {
                    return false;
                }
                if instance_has_contract(self.items, self.sigs, adt.strukt, args) {
                    out.push(AdtUse {
                        strukt: adt.strukt,
                        args: args.to_vec(),
                        lifetimes: lifetimes.to_vec(),
                        types,
                    });
                }
            }
            TyKind::Ref(_, inner) => {
                return self.adt_uses(inner, &vars[1..], out, context, depth + 1);
            }
            TyKind::RawPtr(_, inner) | TyKind::Array(inner, _) | TyKind::Slice(inner) => {
                return self.adt_uses(inner, vars, out, context, depth + 1);
            }
            TyKind::Tuple(elements) => {
                let mut next = 0;
                for &elem in elements {
                    let n = self.slots(elem) as usize;
                    let Some(row) = vars.get(next..next + n) else {
                        return false;
                    };
                    if !self.adt_uses(elem, row, out, context, depth + 1) {
                        return false;
                    }
                    next += n;
                }
            }
            TyKind::Closure(_, args) => {
                return self.adt_uses(
                    flux_ty::ClosureArgs::split(args).upvars,
                    vars,
                    out,
                    context,
                    depth + 1,
                );
            }
            TyKind::Opaque(opaque) => {
                let mut next = opaque.lifetimes as usize;
                for &arg in opaque.args {
                    let n = self.slots(arg) as usize;
                    let Some(row) = vars.get(next..next + n) else {
                        return false;
                    };
                    if !self.adt_uses(arg, row, out, context, depth + 1) {
                        return false;
                    }
                    next += n;
                }
            }
            TyKind::Alias(alias) if flux_ty::regions::has_projection_inputs(self.items, alias) => {
                let mut next = alias.owner_lifetimes as usize;
                for &arg in alias.args {
                    let n = self.slots(arg) as usize;
                    let Some(row) = vars.get(next..next + n) else {
                        return false;
                    };
                    if !self.adt_uses(arg, row, out, context, depth + 1) {
                        return false;
                    }
                    next += n;
                }
                next += alias.family_lifetimes as usize;
                for &arg in alias.family_args {
                    let n = self.slots(arg) as usize;
                    let Some(row) = vars.get(next..next + n) else {
                        return false;
                    };
                    if !self.adt_uses(arg, row, out, context, depth + 1) {
                        return false;
                    }
                    next += n;
                }
            }
            // A callable object's types are its signature's, in its binder.
            TyKind::Dynamic(object)
                if let Some(signature) = self.callable_object_signature(object) =>
            {
                let signature = Ty::new(TyKind::FnPtr(signature));
                return vars
                    .get(1..)
                    .is_some_and(|own| self.adt_uses(signature, own, out, context, depth + 1));
            }
            TyKind::Dynamic(object) => {
                let mut next = flux_ty::regions::object_own_slots(self.items, object);
                for arg in flux_ty::regions::object_region_types(self.items, object) {
                    let n = self.slots(arg) as usize;
                    let Some(row) = vars.get(next..next + n) else {
                        return false;
                    };
                    if !self.adt_uses(arg, row, out, context, depth + 1) {
                        return false;
                    }
                    next += n;
                }
            }
            TyKind::FnPtr(signature)
                if signature
                    .inputs_output
                    .iter()
                    .any(|&ty| self.type_has_adt_contract(ty)) =>
            {
                let before = self.vars;
                let bound_count = signature.regions.map_or(0, |r| r.bound);
                let bound = match context {
                    AdtUseContext::Body(_) => self.fresh_list(bound_count),
                    AdtUseContext::Declaration(_) => (0..bound_count)
                        .map(|i| self.new_universal(format!("'adt_pointer{i}")))
                        .collect(),
                };
                let rows = match signature.regions {
                    None if signature
                        .inputs_output
                        .iter()
                        .all(|&ty| self.slots(ty) == 0) =>
                    {
                        Some(vec![Vec::new(); signature.inputs_output.len()])
                    }
                    Some(recipe) if recipe.projections.is_empty() => {
                        flux_ty::regions::instantiate_fn_pointer(
                            self.items, signature, vars, &bound, STATIC,
                        )
                    }
                    Some(_) => match context {
                        AdtUseContext::Body(_) => self.instantiate_pointer(signature, vars, &bound),
                        AdtUseContext::Declaration(env) => {
                            self.close_known();
                            self.instantiate_pointer_with_env(signature, vars, &bound, env)
                        }
                    },
                    None => None,
                };
                let Some(rows) = rows else {
                    return false;
                };
                if let AdtUseContext::Body(range) = context
                    && !bound.is_empty()
                {
                    self.record_pointer_check(before, bound, Vec::new(), range);
                }
                for (&ty, row) in signature.inputs_output.iter().zip(rows) {
                    if self.type_has_adt_contract(ty)
                        && !self.adt_uses(ty, &row, out, context, depth + 1)
                    {
                        return false;
                    }
                }
            }
            _ => {}
        }
        true
    }

    fn type_has_adt_contract(&self, ty: Ty) -> bool {
        type_has_adt_contract(self.items, self.sigs, ty)
    }

    pub(super) fn is_bevy_param_set(&self, mut ty: Ty) -> bool {
        while let TyKind::Ref(_, inner) = ty.kind() {
            ty = inner;
        }
        let TyKind::Adt(adt, _) = ty.kind() else {
            return false;
        };
        let strukt = &self.items.structs[adt.strukt];
        let krate = self.items.modules[strukt.loc.module].krate;
        strukt.name.as_str() == "ParamSet"
            && self.items.crates[krate.0 as usize].name.as_str() == "bevy_ecs"
    }

    /// rustc #119956 treats type-outlives requirements found while proving
    /// a `bevy_ecs::ParamSet` parameter well-formed as implied bounds.
    pub(super) fn assume_param_set_bounds(&mut self, ty: Ty, vars: &[Var], range: TextRange) {
        if !self.is_bevy_param_set(ty) || vars.iter().any(|v| !self.universal_of.contains_key(v)) {
            return;
        }
        let errors = self.errors.len();
        self.param_set_type_outlives = Some(Vec::new());
        self.adt_obligations(ty, vars, range);
        let bounds = self.param_set_type_outlives.take().unwrap();
        if self.errors.len() != errors {
            return;
        }
        for bound in bounds {
            match bound {
                Outlives::Region(source, target) => {
                    if let (Some(&source), Some(&target)) = (
                        self.universal_of.get(&source),
                        self.universal_of.get(&target),
                    ) {
                        self.known_pairs.push((source, target));
                    }
                }
                Outlives::Type(ty, target) => {
                    if let Some(&target) = self.universal_of.get(&target) {
                        self.known_types.push((ty, target));
                    }
                }
            }
        }
    }

    pub(super) fn adt_obligations(&mut self, ty: Ty, vars: &[Var], range: TextRange) {
        if !self.type_has_adt_contract(ty) {
            return;
        }
        let mut uses = Vec::new();
        if !self.adt_uses(ty, vars, &mut uses, AdtUseContext::Body(range), 0) {
            self.errors.push(Diagnostic::new(
                range,
                "ADT trait lifetime requirements are not represented at this use",
            ));
            return;
        }
        for use_ in uses {
            let metadata = self.sigs.regions.structs[use_.strukt].clone();
            let predicates = self
                .sigs
                .struct_predicates
                .get(use_.strukt)
                .map_or(&[][..], |p| p)
                .to_vec();
            let projections = self
                .sigs
                .struct_projections
                .get(use_.strukt)
                .map_or(&[][..], |p| p)
                .to_vec();
            if metadata.bound_selfs.len() != predicates.len()
                || metadata.bound_traits.len() != predicates.len()
                || metadata.projections.len() != projections.len()
            {
                self.errors.push(Diagnostic::new(
                    range,
                    "ADT trait lifetime metadata is incomplete",
                ));
                continue;
            }
            if !self.callable_outputs_complete(
                &self.items.structs[use_.strukt].generics,
                &predicates,
                &projections,
                range,
            ) {
                continue;
            }
            let previous = std::mem::replace(
                &mut self.call_projections,
                projections
                    .iter()
                    .copied()
                    .zip(metadata.projections.iter().cloned())
                    .collect(),
            );
            for (index, &predicate) in predicates.iter().enumerate() {
                self.prove_bound(
                    predicate,
                    &metadata.bound_selfs[index],
                    &metadata.bound_traits[index],
                    &use_.lifetimes,
                    &use_.args,
                    &use_.types,
                    range,
                    0,
                );
            }
            self.call_projections = previous;
            let bounds: Vec<_> = predicates
                .iter()
                .copied()
                .zip(metadata.bound_selfs.iter())
                .zip(metadata.bound_traits.iter())
                .map(|((predicate, own), rows)| (predicate, &**own, rows.clone()))
                .collect();
            for (index, (&projection, table)) in projections
                .iter()
                .zip(metadata.projections.iter())
                .enumerate()
            {
                let input = self.declared_projection_input(
                    &self.items.structs[use_.strukt].generics,
                    &projections,
                    index,
                    &bounds,
                    range,
                );
                self.prove_projection(
                    projection,
                    table,
                    input.as_ref(),
                    &use_.lifetimes,
                    &use_.args,
                    &use_.types,
                    range,
                );
            }
        }
    }

    /// A declaration check has no runtime caller. Its original predicates are
    /// universal assumptions, while every nested ADT contract is an obligation.
    pub(super) fn adt_declaration_uses(
        &mut self,
        ty: Ty,
        vars: &[Var],
        env: &[ImplRegionGoal],
    ) -> Option<bool> {
        // The supplied row describes the instantiated output, not captures
        // of projections that normalization has already replaced.
        let ty = self.normalize(ty);
        let mut uses = Vec::new();
        if !self.adt_uses(ty, vars, &mut uses, AdtUseContext::Declaration(env), 0) {
            return None;
        }
        for use_ in uses {
            let metadata = self.sigs.regions.structs.get(use_.strukt)?;
            let predicates = self
                .sigs
                .struct_predicates
                .get(use_.strukt)
                .map_or(&[][..], |p| p);
            if metadata.bound_selfs.len() != predicates.len()
                || metadata.bound_traits.len() != predicates.len()
            {
                return None;
            }
            for (index, &predicate) in predicates.iter().enumerate() {
                let goal = self.impl_region_goal_with_inputs(
                    predicate,
                    &metadata.bound_selfs[index],
                    &metadata.bound_traits[index],
                    &use_.lifetimes,
                    &use_.args,
                    &use_.types,
                    None,
                    false,
                    Some(env),
                    None,
                )?;
                if !self.impl_prove_super(&goal, env, 0) {
                    return Some(false);
                }
            }
            let projections = self
                .sigs
                .struct_projections
                .get(use_.strukt)
                .map_or(&[][..], |p| p);
            if metadata.projections.len() != projections.len() {
                return None;
            }
            if !self.callable_outputs_complete(
                &self.items.structs[use_.strukt].generics,
                predicates,
                projections,
                TextRange::default(),
            ) {
                return Some(false);
            }
            // Recover each associated equality's own input occurrence.
            let bounds: Vec<_> = predicates
                .iter()
                .copied()
                .zip(metadata.bound_selfs.iter())
                .zip(metadata.bound_traits.iter())
                .map(|((predicate, own), rows)| (predicate, &**own, rows.clone()))
                .collect();
            for (index, (projection, table)) in projections
                .iter()
                .zip(metadata.projections.iter())
                .enumerate()
            {
                let input = self.declared_projection_input(
                    &self.items.structs[use_.strukt].generics,
                    projections,
                    index,
                    &bounds,
                    TextRange::default(),
                );
                if flux_ty::regions::has_projection_inputs(self.items, projection.alias)
                    && (projection.alias.family_lifetimes == 0
                        || projection.alias.owner_lifetimes != 0
                        || !projection.alias.family_args.is_empty()
                        || input.is_none())
                {
                    return None;
                }
                self.prove_projection(
                    *projection,
                    table,
                    input.as_ref(),
                    &use_.lifetimes,
                    &use_.args,
                    &use_.types,
                    TextRange::default(),
                );
            }
        }
        Some(true)
    }
}

fn predicate_has_adt_contract(items: &ItemTree, sigs: &Signatures, p: flux_ty::Predicate) -> bool {
    std::iter::once(p.self_ty)
        .chain(p.trait_ref.args.iter().copied())
        .any(|ty| type_has_adt_contract(items, sigs, ty))
}

impl Cx<'_> {
    fn adt_environment_uses(&mut self, env: &[ImplRegionGoal]) -> bool {
        for goal in env {
            for (ty, row) in std::iter::once(goal.predicate.self_ty)
                .chain(goal.predicate.trait_ref.args.iter().copied())
                .zip(&goal.vars)
            {
                if self.adt_declaration_uses(ty, row, env) != Some(true) {
                    return false;
                }
            }
        }
        true
    }

    fn adt_projection_uses(&mut self, outputs: &[(Ty, Vec<Var>)], env: &[ImplRegionGoal]) -> bool {
        outputs
            .iter()
            .all(|(ty, row)| self.adt_declaration_uses(*ty, row, env) == Some(true))
    }
}

pub(crate) fn check_adt_declarations(
    items: &ItemTree,
    sigs: &Signatures,
    from: flux_hir::ItemCounts,
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let body = Body::empty(None);
    let none = Requirements::default();
    for (id, data) in items.structs.iter().skip(from.structs as usize) {
        if !sigs.structs[id]
            .iter()
            .any(|&ty| type_has_adt_contract(items, sigs, ty))
            && !sigs.struct_predicates.get(id).is_some_and(|p| {
                p.iter()
                    .any(|&p| predicate_has_adt_contract(items, sigs, p))
            })
            && !sigs
                .struct_projections
                .get(id)
                .is_some_and(|p| p.iter().any(|p| type_has_adt_contract(items, sigs, p.ty)))
        {
            continue;
        }
        let Some(metadata) = sigs.regions.structs.get(id) else {
            continue;
        };
        let mut cx = Cx::new(&body, items, sigs, &none);
        cx.new_universal("'static".into());
        let lifetimes: Vec<_> = (0..metadata.lifetimes)
            .map(|i| cx.new_universal(format!("'{i}")))
            .collect();
        let map = |r| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => lifetimes.get(i as usize).copied(),
            _ => None,
        };
        *cx.normalization.projections_mut() = sigs
            .struct_projections
            .get(id)
            .map_or(Vec::new(), |p| p.to_vec());
        *cx.normalization.memberships_mut() = sigs
            .struct_predicates
            .get(id)
            .map_or(Vec::new(), |p| flux_solve::traits::elaborate(sigs, p));
        cx.header_type_equalities();
        for bound in &metadata.outlives {
            match *bound {
                Outlives::Region(a, b) => {
                    if let (Some(a), Some(b)) = (map(a), map(b)) {
                        cx.known_pairs.push((a, b))
                    }
                }
                Outlives::Type(ty, b) => {
                    if let Some(b) = map(b) {
                        cx.known_types.push((ty, b))
                    }
                }
            }
        }
        let mut env = Vec::new();
        let mut complete = true;
        let predicates = sigs.struct_predicates.get(id).map_or(&[][..], |p| p);
        complete &= predicates.len() == metadata.bound_selfs.len()
            && predicates.len() == metadata.bound_traits.len();
        let mut pending = Vec::new();
        for (index, ((&predicate, subject), traits)) in predicates
            .iter()
            .zip(&metadata.bound_selfs)
            .zip(&metadata.bound_traits)
            .enumerate()
        {
            if let Some(goal) =
                cx.impl_region_goal(predicate, subject, traits, &lifetimes, &[], &[])
            {
                complete &= cx.impl_super_goals(goal, &mut env, 0);
            } else {
                pending.push(index);
            }
        }
        // A bound on an associated output needs the projection owner's
        // original assumption, wherever it appears in the where clause.
        cx.family_goals.clone_from(&env);
        while !pending.is_empty() {
            let count = pending.len();
            pending.retain(|&index| {
                let goal = cx.impl_region_goal_with_inputs(
                    predicates[index],
                    &metadata.bound_selfs[index],
                    &metadata.bound_traits[index],
                    &lifetimes,
                    &[],
                    &[],
                    None,
                    false,
                    Some(&env),
                    None,
                );
                let Some(goal) = goal else {
                    return true;
                };
                complete &= cx.impl_super_goals(goal, &mut env, 0);
                cx.family_goals.clone_from(&env);
                false
            });
            if pending.len() == count {
                complete = false;
                break;
            }
        }
        let projections = sigs.struct_projections.get(id).map_or(&[][..], |p| p);
        let mut outputs = Vec::new();
        for (projection, table) in projections.iter().zip(metadata.projections.iter()) {
            if let Some(row) = cx.instantiate_sig(projection.ty, table, &mut { map }, &[], &[]) {
                outputs.push((projection.ty, row.clone()));
                cx.env_regions.push((projection.alias, row));
            } else {
                complete = false;
            }
        }
        cx.close_known();
        complete &= cx.adt_environment_uses(&env);
        complete &= cx.adt_projection_uses(&outputs, &env);
        for (&ty, table) in sigs.structs[id].iter().zip(metadata.fields.iter()) {
            let row = cx.instantiate_sig(ty, table, &mut { map }, &[], &[]);
            match row.and_then(|row| cx.adt_declaration_uses(cx.normalize(ty), &row, &env)) {
                Some(true) => {}
                Some(false) => {
                    complete = false;
                    break;
                }
                None => {
                    complete = false;
                    break;
                }
            }
        }
        let solution = cx.solve(&Points::new(&body), &[], &[]);
        if !complete
            || !cx.check_universal(&solution).is_empty()
            || !cx.check_type_tests(&solution).is_empty()
            || !cx.errors.is_empty()
        {
            diagnostics.push(Diagnostic {
                file: data.loc.file,
                range: data.def_range,
                message:
                    "nested ADT trait lifetime requirements are not satisfied by the declaration"
                        .into(),
            });
        }
    }
    for (imp, data) in items.impls.iter().skip(from.impls as usize) {
        let values = sigs.impl_types.get(imp).map_or(&[][..], |values| values);
        if !type_has_adt_contract(items, sigs, sigs.impls[imp])
            && !values
                .iter()
                .any(|&(_, ty)| type_has_adt_contract(items, sigs, ty))
            && !sigs.impl_predicates.get(imp).is_some_and(|p| {
                p.iter()
                    .any(|&p| predicate_has_adt_contract(items, sigs, p))
            })
            && !sigs
                .impl_projections
                .get(imp)
                .is_some_and(|p| p.iter().any(|p| type_has_adt_contract(items, sigs, p.ty)))
        {
            continue;
        }
        let Some(metadata) = sigs.regions.impls.get(imp) else {
            continue;
        };
        let mut cx = Cx::new(&body, items, sigs, &none);
        let mut outputs = Vec::new();
        let Some((lifetimes, env)) = cx.impl_header_environment_with(imp, |ty, row| {
            outputs.push((ty, row.to_vec()));
        }) else {
            diagnostics.push(Diagnostic {
                file: data.file,
                range: data.self_range,
                message: "ADT trait lifetime requirements are not represented in this impl header"
                    .into(),
            });
            continue;
        };
        let map = |r| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => lifetimes.get(i as usize).copied(),
            _ => None,
        };
        cx.close_known();
        let ty = sigs.impls[imp];
        let mut result = cx
            .instantiate_sig(ty, &metadata.self_ty, &mut { map }, &[], &[])
            .and_then(|row| cx.adt_declaration_uses(cx.normalize(ty), &row, &env));
        if !cx.adt_environment_uses(&env) {
            result = Some(false);
        }
        if !cx.adt_projection_uses(&outputs, &env) {
            result = Some(false);
        }
        for &(name, ty) in values {
            if !type_has_adt_contract(items, sigs, ty) {
                continue;
            }
            // The existing family proof checks this under its separate fresh
            // local binders and original family predicates.
            if data.types.iter().any(|t| {
                t.name == name
                    && (!t.generics.lifetimes.is_empty() || !t.generics.params.is_empty())
            }) {
                continue;
            }
            let row = metadata
                .types
                .iter()
                .find(|(n, _)| *n == name)
                .and_then(|(_, table)| cx.instantiate_sig(ty, table, &mut { map }, &[], &[]));
            if row.and_then(|row| cx.adt_declaration_uses(ty, &row, &env)) != Some(true) {
                result = Some(false);
            }
        }
        let solution = cx.solve(&Points::new(&body), &[], &[]);
        if result != Some(true)
            || !cx.check_universal(&solution).is_empty()
            || !cx.check_type_tests(&solution).is_empty()
            || !cx.errors.is_empty()
        {
            diagnostics.push(Diagnostic {
                file: data.file,
                range: data.self_range,
                message: "ADT trait lifetime requirements are not satisfied by the impl header"
                    .into(),
            });
        }
    }
    // Required methods and foreign declarations have no MIR body. Their
    // nominal signature requirements still hold universally at declaration.
    for (function, data) in items.functions.iter().skip(from.functions as usize) {
        let Some(signature) = sigs.fns.get(function) else {
            continue;
        };
        let bound_use = sigs.fn_predicates.get(function).is_some_and(|p| {
            p.iter()
                .any(|&p| predicate_has_adt_contract(items, sigs, p))
        }) || sigs
            .fn_projections
            .get(function)
            .is_some_and(|p| p.iter().any(|p| type_has_adt_contract(items, sigs, p.ty)));
        if !bound_use
            && (data.has_body
                || !signature
                    .params
                    .iter()
                    .chain(std::iter::once(&signature.ret))
                    .any(|&ty| type_has_adt_contract(items, sigs, ty)))
        {
            continue;
        }
        let Some(metadata) = sigs.regions.fns.get(function) else {
            continue;
        };
        let mut cx = Cx::new(&body, items, sigs, &none);
        let owner_impl = match data.owner {
            Some(flux_hir::Owner::Impl(imp)) => Some(imp),
            _ => None,
        };
        let mut outputs = Vec::new();
        let (mut lifetimes, mut env, mut complete) = if let Some(imp) = owner_impl {
            match cx.impl_header_environment_with(imp, |ty, row| outputs.push((ty, row.to_vec()))) {
                Some((lifetimes, env)) => {
                    let complete = lifetimes.len() == metadata.owner as usize;
                    (lifetimes, env, complete)
                }
                None => {
                    if cx.universal.is_empty() {
                        cx.new_universal("'static".into());
                    }
                    (Vec::new(), Vec::new(), false)
                }
            }
        } else {
            cx.new_universal("'static".into());
            (Vec::new(), Vec::new(), true)
        };
        for i in lifetimes.len()..metadata.names.len() {
            lifetimes.push(cx.new_universal(format!("'{i}")));
        }
        let mut owner_bounds = Vec::new();
        if let Some(flux_hir::Owner::Trait(owner)) = data.owner {
            complete &= sigs.regions.traits.get(owner).is_some_and(|row| {
                row.names.len() == metadata.owner as usize
                    && metadata.names.get(..row.names.len()) == Some(&row.names[..])
            });
            match cx.trait_owner_bounds(
                owner,
                lifetimes.get(..metadata.owner as usize).unwrap_or(&[]),
                &mut env,
            ) {
                Some(bounds) => owner_bounds = bounds,
                None => complete = false,
            }
        }
        let map = |r| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => lifetimes.get(i as usize).copied(),
            _ => None,
        };
        let own_projections = sigs.fn_projections.get(function).map_or(&[][..], |p| p);
        cx.normalization
            .projections_mut()
            .extend(own_projections.iter().copied());
        cx.normalization.memberships_mut().extend(
            sigs.fn_predicates
                .get(function)
                .map_or(Vec::new(), |p| flux_solve::traits::elaborate(sigs, p)),
        );
        for &bound in &metadata.outlives {
            match bound {
                Outlives::Region(a, b) => {
                    if let (Some(a), Some(b)) = (map(a), map(b)) {
                        cx.known_pairs.push((a, b));
                    }
                }
                Outlives::Type(ty, b) => {
                    if let Some(b) = map(b) {
                        cx.known_types.push((ty, b));
                    }
                }
            }
        }
        let mut pending = owner_bounds;
        for (index, &predicate) in sigs
            .fn_predicates
            .get(function)
            .map_or(&[][..], |p| p)
            .iter()
            .enumerate()
        {
            let original_self = owner_impl.and_then(|imp| {
                let written = data.generics.predicates.get(index)?;
                if !matches!(&written.ty, flux_hir::TypeRef::Path(path)
                    if path.as_name()==Some(flux_intern::kw::SelfUpper))
                {
                    return None;
                }
                if predicate.self_ty != sigs.impls[imp] {
                    return None;
                }
                sigs.regions.impls.get(imp).map(|owner| &owner.self_ty)
            });
            let self_row = original_self.or_else(|| metadata.bound_selfs.get(index));
            match self_row.zip(metadata.bound_traits.get(index)) {
                Some((row, traits)) => pending.push((predicate, row.clone(), traits.clone())),
                None => complete = false,
            }
        }
        complete &= cx.assume_declared_bounds(pending, &lifetimes, &mut env);
        for (projection, table) in own_projections.iter().zip(metadata.projections.iter()) {
            if let Some(row) = cx.instantiate_sig(projection.ty, table, &mut { map }, &[], &[]) {
                outputs.push((projection.ty, row.clone()));
                cx.env_regions.push((projection.alias, row));
            } else {
                complete = false;
            }
        }
        cx.family_goals = env.clone();
        cx.close_known();
        complete &= cx.adt_environment_uses(&env);
        complete &= cx.adt_projection_uses(&outputs, &env);
        for (&ty, table) in signature
            .params
            .iter()
            .chain(std::iter::once(&signature.ret))
            .zip(metadata.params.iter().chain(std::iter::once(&metadata.ret)))
        {
            let row = cx.instantiate_sig(ty, table, &mut { map }, &[], &[]);
            if row.and_then(|row| cx.adt_declaration_uses(ty, &row, &env)) != Some(true) {
                complete = false;
            }
        }
        let solution = cx.solve(&Points::new(&body), &[], &[]);
        if !complete
            || !cx.check_universal(&solution).is_empty()
            || !cx.check_type_tests(&solution).is_empty()
            || !cx.errors.is_empty()
        {
            diagnostics.push(Diagnostic {
                file: data.loc.file,
                range: data.item_range,
                message:
                    "ADT trait lifetime requirements are not satisfied by the function declaration"
                        .into(),
            });
        }
    }
    // Initializer bodies have no function owner. Check the written constant
    // signature under its original impl owner, even for an unused `None`.
    for (konst, data) in items.consts.iter().skip(from.consts as usize) {
        let Some(&ty) = sigs.consts.get(konst) else {
            continue;
        };
        if !type_has_adt_contract(items, sigs, ty) {
            continue;
        }
        let Some(table) = sigs.regions.consts.get(konst) else {
            continue;
        };
        let mut cx = Cx::new(&body, items, sigs, &none);
        let owner = match data.owner {
            Some(flux_hir::Owner::Impl(imp)) => cx.impl_header_environment(imp),
            None => {
                cx.new_universal("'static".into());
                Some((Vec::new(), Vec::new()))
            }
            Some(flux_hir::Owner::Trait(owner)) => cx.trait_environment(owner),
        };
        let valid = if let Some((lifetimes, env)) = owner {
            let map = |r| match r {
                Region::Static => Some(STATIC),
                Region::Param(i) => lifetimes.get(i as usize).copied(),
                _ => None,
            };
            cx.close_known();
            let result = cx
                .instantiate_sig(ty, table, &mut { map }, &[], &[])
                .and_then(|row| cx.adt_declaration_uses(ty, &row, &env));
            let solution = cx.solve(&Points::new(&body), &[], &[]);
            result == Some(true)
                && cx.check_universal(&solution).is_empty()
                && cx.check_type_tests(&solution).is_empty()
                && cx.errors.is_empty()
        } else {
            false
        };
        if !valid {
            diagnostics.push(Diagnostic {
                file: data.loc.file,
                range: data.ty_range,
                message:
                    "ADT trait lifetime requirements are not satisfied by the constant declaration"
                        .into(),
            });
        }
    }
    diagnostics
}
