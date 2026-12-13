//! Opaque return type revelation, member constraints, and hidden projections.

use super::*;

impl<'a> Cx<'a> {
    /// The slots of `hidden`, `f`'s return type `sig_ty` (with slots
    /// `own`) with its opaque types revealed, as `f`'s body has it, into
    /// `out`: those of its opaque types' hidden types are new variables,
    /// which [`Self::member_constraints`] relates to what they capture.
    /// False if the two cannot be matched.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn reveal_sig(
        &mut self,
        f: flux_hir::FunctionId,
        sig_ty: Ty,
        hidden: Ty,
        own: &[Region],
        next: &mut usize,
        out: &mut Vec<Var>,
    ) -> bool {
        let map = |r: Region| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => Some(1 + i),
            Region::Erased | Region::Late(_) => None,
        };
        if !sig_ty.has_opaques() {
            let mut map = map;
            return self.inst(sig_ty, own, next, &mut map, &[], &[] as &[Vec<Var>], out);
        }
        let own_slot = |next: &mut usize, out: &mut Vec<Var>| -> bool {
            let r = own.get(*next).copied().unwrap_or(Region::Erased);
            *next += 1;
            match map(r) {
                Some(v) => {
                    out.push(v);
                    true
                }
                None => false,
            }
        };
        match (sig_ty.kind(), hidden.kind()) {
            (TyKind::Opaque(o), _) if o.function == f => {
                let mut captures = Vec::new();
                for _ in 0..o.lifetimes {
                    if !own_slot(next, &mut captures) {
                        return false;
                    }
                }
                let regions = self.sigs.regions.fns.get(f);
                let decl = regions.and_then(|r| r.opaques.get(o.index as usize));
                let outlives = decl.map_or(Vec::new(), |d| {
                    d.outlives.iter().filter_map(|&r| map(r)).collect()
                });
                let range = self.items.functions[f]
                    .opaques
                    .get(o.index as usize)
                    .map_or(TextRange::default(), |d| d.range);
                let name = o.name;
                let n = self.slots(hidden);
                let vars = self.fresh_list(n);
                out.extend(&vars);
                self.hidden.push(HiddenSlots {
                    opaque: o,
                    ty: hidden,
                    vars,
                    captures,
                    outlives,
                    range,
                    name,
                });
                true
            }
            (TyKind::Ref(_, a), TyKind::Ref(_, b)) => {
                own_slot(next, out) && self.reveal_sig(f, a, b, own, next, out)
            }
            (TyKind::RawPtr(_, a), TyKind::RawPtr(_, b))
            | (TyKind::Array(a, _), TyKind::Array(b, _))
            | (TyKind::Slice(a), TyKind::Slice(b)) => self.reveal_sig(f, a, b, own, next, out),
            (TyKind::Tuple(xs), TyKind::Tuple(ys)) if xs.len() == ys.len() => xs
                .iter()
                .zip(ys)
                .all(|(&a, &b)| self.reveal_sig(f, a, b, own, next, out)),
            (TyKind::Adt(x, xs), TyKind::Adt(y, ys)) if x.strukt == y.strukt => {
                let n = self.items.structs[x.strukt].generics.lifetimes.len();
                (0..n).all(|_| own_slot(next, out))
                    && xs
                        .iter()
                        .zip(ys)
                        .all(|(&a, &b)| self.reveal_sig(f, a, b, own, next, out))
            }
            (TyKind::Dynamic(a), TyKind::Dynamic(b))
                if a.trait_ == b.trait_ && a.assoc_names == b.assoc_names =>
            {
                (0..flux_ty::regions::object_own_slots(self.items, a)).all(|_| own_slot(next, out))
                    && flux_ty::regions::object_region_types(self.items, a)
                        .zip(flux_ty::regions::object_region_types(self.items, b))
                        .all(|(a, b)| self.reveal_sig(f, a, b, own, next, out))
            }
            _ => false,
        }
    }

    /// What each hidden type of the body's opaque types must outlive, as
    /// rustc's member constraints say: each of its lifetimes one of
    /// those the opaque type captures (`'static` if none), the least
    /// that what flows into it allows; all of its `+ 'a` bounds.
    pub(super) fn member_constraints(&mut self) {
        if self.hidden.is_empty() {
            return;
        }
        // An opaque associated output can introduce its own hidden type.
        // Resolve those rows before choosing captured lifetimes for them.
        let mut hidden = std::mem::take(&mut self.hidden);
        let returned = self.return_range();
        let mut next = 0;
        while let Some(h) = hidden.get_mut(next) {
            h.range = returned.unwrap_or(h.range);
            self.hidden_projections(h);
            hidden.append(&mut self.hidden);
            next += 1;
        }
        // What each variable is outlived by (`above`, via `by_sub`) and what
        // it must outlive (`below`, via `by_sup`), through the constraints so
        // far: the universal regions bounding it from either direction.
        let n = self.vars as usize;
        let by_sub = Adjacency::new(n, self.constraints.iter().map(|c| (c.sub, c.sup)));
        let by_sup = Adjacency::new(n, self.constraints.iter().map(|c| (c.sup, c.sub)));
        let mut uncaptured = false;
        let mut seen = BitSet::new_empty(n);
        let mut touched = Vec::new();
        for h in &hidden {
            // What outlives the declared bounds may still name lifetimes
            // that callers do not see.
            for &b in &h.outlives {
                self.stored_type_outlives(h.ty, &h.vars, b, Category::OpaqueType, h.range);
            }
            for &v in &h.vars {
                let mut reach = |graph: &Adjacency| -> Vec<u32> {
                    let mut found = Vec::new();
                    let mut stack = vec![v];
                    seen.insert(v as usize);
                    touched.push(v as usize);
                    while let Some(x) = stack.pop() {
                        if let Some(&u) = self.universal_of.get(&x) {
                            found.push(u);
                        }
                        for &next in &graph[x as usize] {
                            if !seen.contains(next as usize) {
                                seen.insert(next as usize);
                                touched.push(next as usize);
                                stack.push(next);
                            }
                        }
                    }
                    for x in touched.drain(..) {
                        seen.remove(x);
                    }
                    found
                };
                let above = reach(&by_sub);
                let below = reach(&by_sup);
                let index = |c: Var| self.universal_of[&c];
                let fits_above = |c: Var| above.iter().all(|&u| self.known(u, index(c)));
                let fits_below = |c: Var| below.iter().all(|&u| self.known(index(c), u));
                let fitting_above: Vec<Var> = h
                    .captures
                    .iter()
                    .copied()
                    .filter(|&c| fits_above(c))
                    .collect();
                let fitting_both: Vec<Var> = fitting_above
                    .iter()
                    .copied()
                    .filter(|&c| fits_below(c))
                    .collect();
                let needs_shortening = above.iter().any(|&u| {
                    let var = self.universal[u as usize].0;
                    var != STATIC && !h.captures.contains(&var) && self.closure_ext.is_empty()
                });
                let needs_widening = below.iter().any(|&u| {
                    let var = self.universal[u as usize].0;
                    var != STATIC && !h.captures.contains(&var) && self.closure_ext.is_empty()
                });
                if needs_shortening && fitting_above.is_empty() {
                    if !uncaptured {
                        uncaptured = true;
                        self.errors.push(Diagnostic::new(
                            h.range,
                            format!(
                                "hidden type for `{}` captures lifetime that does not appear in bounds",
                                h.name
                            ),
                        ));
                    }
                    continue;
                }
                let Some(&first) = h.captures.first() else {
                    self.outlives(v, STATIC, Category::OpaqueType, h.range);
                    continue;
                };
                // If no captured lifetime satisfies the lower bounds (`below`)
                // while `'static` satisfies every upper bound (`above`), widen
                // to `'static` (e.g. contravariant `fn(&'b i32)`).
                if fitting_both.is_empty() && above.iter().all(|&u| self.known(u, 0)) {
                    self.outlives(v, STATIC, Category::OpaqueType, h.range);
                    continue;
                }
                let pool = if !fitting_both.is_empty() {
                    &fitting_both
                } else {
                    &fitting_above
                };
                // The least: one every other that fits outlives.
                let chosen = pool
                    .iter()
                    .copied()
                    .find(|&c| pool.iter().all(|&d| self.known(index(d), index(c))))
                    .or(pool.first().copied())
                    .unwrap_or(first);
                if needs_shortening || needs_widening {
                    // Constrain both directions so an invariant use cannot
                    // keep the uncaptured lifetime in the hidden type.
                    self.equate(v, chosen, Category::OpaqueType, h.range);
                } else {
                    self.outlives(v, chosen, Category::OpaqueType, h.range);
                }
            }
        }
        self.hidden = hidden;
    }

    /// Rows are tied to the directly resolved written bound, not to an
    /// elaborated predicate index. Refuse incomplete metadata before proving
    /// either the hidden type or a caller's opaque obligation.
    pub(super) fn opaque_bound_metadata(&self, opaque: flux_ty::OpaqueTy) -> bool {
        let Some(sig) = self
            .sigs
            .opaques
            .get(opaque.function)
            .and_then(|s| s.get(opaque.index as usize))
        else {
            return false;
        };
        let Some(owner) = self.sigs.regions.fns.get(opaque.function) else {
            return false;
        };
        let Some(decl) = owner.opaques.get(opaque.index as usize) else {
            return false;
        };
        let Some(written) = self.items.functions[opaque.function]
            .opaques
            .get(opaque.index as usize)
        else {
            return false;
        };
        if decl.bounds.len() != sig.predicates.len()
            || sig.bound_origins.len() != sig.predicates.len()
            || decl.projections.len() != sig.projections.len()
            || decl.projection_bounds.len() != written.type_outlives.len()
            || decl.captures.len() != opaque.lifetimes as usize
            || sig.bound_origins.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return false;
        }
        for bound in &decl.projection_bounds {
            if !matches!(bound.ty.kind(), TyKind::Alias(_))
                || bound.regions.len() != flux_ty::regions::slots(self.items, bound.ty)
                || std::iter::once(&bound.target).chain(&bound.regions).any(
                    |&region| match region {
                        Region::Static => false,
                        Region::Param(index) => {
                            index as usize >= owner.names.len() || !decl.captures.contains(&region)
                        }
                        Region::Erased | Region::Late(_) => true,
                    },
                )
            {
                return false;
            }
        }
        let mut projection_origins = Vec::new();
        for (index, &origin) in sig.bound_origins.iter().enumerate() {
            let Some(source) = written.predicates.get(origin as usize).map(|p| &p.bound) else {
                return false;
            };
            let last = source.path.segments.len().saturating_sub(1);
            for binding in source
                .path
                .args(last)
                .into_iter()
                .flat_map(|args| &args.bindings)
            {
                if sig
                    .projections
                    .get(projection_origins.len())
                    .is_none_or(|p| p.alias.name != binding.name)
                {
                    return false;
                }
                projection_origins.push(index);
            }
        }
        if projection_origins.len() != sig.projections.len() {
            return false;
        }
        for (index, (projection, table)) in
            sig.projections.iter().zip(&decl.projections).enumerate()
        {
            let late = if flux_ty::fn_trait_kind(self.items, projection.alias.trait_).is_some() {
                projection
                    .alias
                    .args
                    .get(1)
                    .map_or(0, |&ty| flux_ty::regions::slots(self.items, ty))
            } else {
                decl.bounds[projection_origins[index]].regions.bound as usize
            };
            if table.len() != flux_ty::regions::slots(self.items, projection.ty)
                || table.iter().any(|&region| match region {
                    Region::Param(i) => {
                        i as usize >= owner.names.len() || !decl.captures.contains(&region)
                    }
                    Region::Late(i) => i as usize >= late,
                    Region::Erased => true,
                    Region::Static => false,
                })
            {
                return false;
            }
        }
        for ((bound, predicate), origin) in decl
            .bounds
            .iter()
            .zip(sig.predicates.iter())
            .zip(sig.bound_origins.iter())
        {
            let Some(source) = written.predicates.get(*origin as usize).map(|p| &p.bound) else {
                return false;
            };
            if bound.predicate != *predicate
                || bound.origin != *origin
                || self
                    .items
                    .resolve_trait(self.items.functions[opaque.function].loc.module, source)
                    .0
                    != Some(predicate.trait_ref.trait_)
                || bound.regions.args.len() != predicate.trait_ref.args.len()
                || bound.regions.lifetimes.len()
                    != self.items.traits[predicate.trait_ref.trait_]
                        .generics
                        .lifetimes
                        .len()
                || bound.regions.bound != source.bound_lifetimes.len() as u32
                || bound.subject.len() != flux_ty::regions::slots(self.items, predicate.self_ty)
                || bound
                    .regions
                    .args
                    .iter()
                    .zip(predicate.trait_ref.args)
                    .any(|(row, &ty)| row.len() != flux_ty::regions::slots(self.items, ty))
            {
                return false;
            }
            for &region in bound
                .regions
                .lifetimes
                .iter()
                .chain(bound.regions.args.iter().flatten())
                .chain(&bound.subject)
            {
                match region {
                    Region::Param(i)
                        if i as usize >= owner.names.len() || !decl.captures.contains(&region) =>
                    {
                        return false;
                    }
                    Region::Late(i)
                        if (bound.regions.bound != 0 && i >= bound.regions.bound)
                            || (bound.regions.bound == 0
                                && flux_ty::fn_trait_kind(
                                    self.items,
                                    predicate.trait_ref.trait_,
                                )
                                .is_none()) =>
                    {
                        return false;
                    }
                    Region::Erased
                        if flux_ty::fn_trait_kind(self.items, predicate.trait_ref.trait_)
                            .is_none() =>
                    {
                        return false;
                    }
                    _ => {}
                }
            }
        }
        true
    }

    /// What the bounds of `h`'s opaque type say its associated types are,
    /// with lifetimes (`impl Iterator<Item = &'a u32>`), its hidden
    /// type's must outlive: what callers are told they are. Where flux
    /// cannot tell the hidden type's (an adapter's closure decides it),
    /// each lifetime of the hidden type must outlive each of them.
    pub(super) fn hidden_projections(&mut self, h: &HiddenSlots) {
        let sigs = self.sigs;
        let o = h.opaque;
        let (Some(sig), Some(decl)) = (
            sigs.opaques
                .get(o.function)
                .and_then(|s| s.get(o.index as usize)),
            sigs.regions
                .fns
                .get(o.function)
                .and_then(|r| r.opaques.get(o.index as usize)),
        ) else {
            return;
        };
        let mut args = o.args.to_vec();
        args.push(h.ty);
        let map = |r: Region| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => Some(1 + i),
            Region::Erased | Region::Late(_) => None,
        };
        if !self.opaque_bound_metadata(o) {
            self.errors
                .push(Diagnostic::new(h.range, "invalid opaque bound metadata"));
            return;
        }
        {
            let lifetimes: Vec<_> =
                (1..=self.sigs.regions.fns[o.function].names.len() as u32).collect();
            let mut arg_vars: Vec<_> = o
                .args
                .iter()
                .map(|&t| self.bound_slots(t, &[], &[]).unwrap_or_default())
                .collect();
            arg_vars.push(h.vars.clone());
            let previous = std::mem::replace(
                &mut self.call_projections,
                sig.projections
                    .iter()
                    .copied()
                    .zip(decl.projections.iter().cloned())
                    .collect(),
            );
            let bounds: Vec<_> = decl
                .bounds
                .iter()
                .map(|bound| {
                    (
                        bound.predicate,
                        bound.subject.as_ref(),
                        bound.regions.clone(),
                    )
                })
                .collect();
            let written = &self.items.functions[o.function].opaques[o.index as usize];
            if sig
                .predicates
                .iter()
                .zip(&sig.bound_origins)
                .any(|(&predicate, &origin)| {
                    written
                        .predicates
                        .get(origin as usize)
                        .is_none_or(|written| {
                            !self.callable_output_recipe_present(
                                &written.bound,
                                predicate,
                                &sig.projections,
                            )
                        })
                })
            {
                self.errors.push(Diagnostic::new(
                    h.range,
                    "callable output metadata is incomplete",
                ));
                self.call_projections = previous;
                return;
            }
            if !self.callable_bound_inputs_unambiguous(o.function, &bounds, h.range) {
                self.call_projections = previous;
                return;
            }
            for bound in &decl.bounds {
                self.prove_bound(
                    bound.predicate,
                    &bound.subject,
                    &bound.regions,
                    &lifetimes,
                    &args,
                    &arg_vars,
                    h.range,
                    0,
                );
            }
            if !decl.projection_bounds.is_empty() {
                let env = self.caller_region_goals();
                if !self.prove_projection_bounds(
                    &decl.projection_bounds,
                    &lifetimes,
                    &args,
                    &arg_vars,
                    &env,
                    h.range,
                ) {
                    self.errors.push(Diagnostic::new(
                        h.range,
                        "opaque associated outlives bounds are not represented",
                    ));
                }
            }
            self.call_projections = previous;
            let written_bounds: Vec<_> = sig
                .bound_origins
                .iter()
                .filter_map(|&origin| written.predicates.get(origin as usize).map(|p| &p.bound))
                .collect();
            for (index, (p, table)) in sig
                .projections
                .iter()
                .zip(decl.projections.iter())
                .enumerate()
            {
                if table.iter().any(|r| matches!(r, Region::Late(_))) {
                    let input = self.written_projection_input(
                        &written_bounds,
                        &sig.projections,
                        index,
                        &bounds,
                        h.range,
                    );
                    self.prove_projection(
                        *p,
                        table,
                        input.as_ref(),
                        &lifetimes,
                        &args,
                        &arg_vars,
                        h.range,
                    );
                }
            }
        }
        for (p, table) in sig.projections.iter().zip(decl.projections.iter()) {
            let nested = p.ty.has_opaques();
            // `T::A` has no slots as written, but the function's bounds may
            // say it is a type that has.
            if table.is_empty() && !nested && self.slots(self.normalize(p.ty)) == 0 {
                continue;
            }
            let alias = p.subst(&args).alias;
            let mut alias_vars = vec![h.vars.clone()];
            for &a in &alias.args[1..] {
                let mut vars = Vec::new();
                let mut none = |_| None;
                self.inst(
                    a,
                    &[],
                    &mut 0,
                    &mut none,
                    &[],
                    &[] as &[Vec<Var>],
                    &mut vars,
                );
                alias_vars.push(vars);
            }
            let found = self.normalize_regions(alias, &alias_vars, 0);
            if nested {
                let actual = self.normalize(Ty::alias(alias));
                let declared = p.ty.subst(&args);
                let mut children = true;
                declared.map_opaques(&mut |child| {
                    children &= child.function == o.function && child.index < o.index;
                    Ty::opaque(child)
                });
                let mut slots = Vec::new();
                if let Some(found) = found
                    && children
                    && found.len() == self.slots(actual) as usize
                    && self.reveal_sig(o.function, declared, actual, table, &mut 0, &mut slots)
                {
                    self.relate(
                        actual,
                        &found,
                        &slots,
                        Variance::Covariant,
                        Category::OpaqueType,
                        h.range,
                    );
                } else {
                    self.errors.push(Diagnostic::new(
                        h.range,
                        "nested opaque output regions cannot be resolved",
                    ));
                }
                continue;
            }
            let mut map = map;
            let Some(declared) = self.instantiate_sig(p.ty, table, &mut map, &[], &[]) else {
                // Those with lifetimes of the bound's own were proved above.
                if !table.iter().any(|r| matches!(r, Region::Late(_))) {
                    self.errors.push(Diagnostic::new(
                        h.range,
                        "opaque associated output regions are not represented",
                    ));
                }
                continue;
            };
            match found {
                Some(found) if found.len() == declared.len() => {
                    self.relate(
                        self.normalize(p.ty),
                        &found,
                        &declared,
                        Variance::Covariant,
                        Category::OpaqueType,
                        h.range,
                    );
                }
                _ => {
                    for &v in &h.vars {
                        for &d in &declared {
                            self.outlives(v, d, Category::OpaqueType, h.range);
                        }
                    }
                }
            }
        }
    }

    /// Where the body's return value is made: the first assignment or
    /// call into `_0`.
    pub(super) fn return_range(&self) -> Option<TextRange> {
        let is_return = |p: &Place| p.local == Body::RETURN && p.projection.is_empty();
        self.body.blocks.values().find_map(|data| {
            let assigned = data.statements.iter().find_map(|s| match &s.kind {
                StatementKind::Assign(p, _) if is_return(p) => Some(s.range),
                _ => None,
            });
            assigned.or(match &data.terminator.kind {
                TerminatorKind::Call { dest, .. } | TerminatorKind::CallIndirect { dest, .. }
                    if is_return(dest) =>
                {
                    Some(data.terminator.range)
                }
                _ => None,
            })
        })
    }

    /// The slots of what `opaque`'s bounds say `alias` (of it) is, where
    /// `opaque`'s own slots are `vars`: its lifetimes are those it
    /// captures, which its bounds may name (`impl Iterator<Item = &'a
    /// u32>`).
    pub(super) fn opaque_projection(
        &mut self,
        opaque: flux_ty::OpaqueTy,
        alias: AliasTy,
        vars: &[Var],
        inputs: &[Var],
    ) -> Option<Vec<Var>> {
        let sigs = self.sigs;
        let sig = sigs
            .opaques
            .get(opaque.function)?
            .get(opaque.index as usize)?;
        let args = flux_solve::traits::opaque_args(opaque);
        let alias = alias.map_args(|ty| self.normalize(ty));
        let j = sig
            .projections
            .iter()
            .position(|p| p.subst(&args).alias.map_args(|ty| self.normalize(ty)) == alias)?;
        self.opaque_projection_at(opaque, j, vars, inputs, None)
    }

    /// Instantiate one original opaque output occurrence after its owning
    /// predicate has supplied the input/owner rows used for selection.
    pub(super) fn opaque_projection_at(
        &mut self,
        opaque: flux_ty::OpaqueTy,
        index: usize,
        vars: &[Var],
        inputs: &[Var],
        quantified: Option<&[Option<Var>]>,
    ) -> Option<Vec<Var>> {
        let sig = self
            .sigs
            .opaques
            .get(opaque.function)?
            .get(opaque.index as usize)?;
        let regions = self.sigs.regions.fns.get(opaque.function)?;
        let decl = regions.opaques.get(opaque.index as usize)?;
        let j = index;
        let table = decl.projections.get(j)?;
        let captures = &decl.captures;
        // Its arguments' slots follow its own.
        let mut next = captures.len();
        let mut type_vars = Vec::with_capacity(opaque.args.len());
        for &a in opaque.args {
            let n = self.slots(a) as usize;
            type_vars.push(vars.get(next..next + n)?.to_vec());
            next += n;
        }
        let late = sig.projections[j]
            .alias
            .args
            .get(1)
            .map_or(Vec::new(), |&ty| {
                self.late_slots(ty, inputs, opaque.args, &type_vars)
            });
        let mut map = |r: Region| match r {
            Region::Static => Some(STATIC),
            r @ Region::Param(_) => {
                let at = captures.iter().position(|&c| c == r)?;
                vars.get(at).copied()
            }
            Region::Late(i) => match quantified {
                Some(row) => row.get(i as usize).copied().flatten(),
                None => late.get(i as usize).copied().filter(|&v| v != Var::MAX),
            },
            Region::Erased => None,
        };
        let ty = sig.projections[j].ty;
        self.instantiate_sig(ty, table, &mut map, opaque.args, &type_vars)
    }

    /// Instantiate only the exact written opaque bound rows. Captures carry
    /// owner lifetimes; type arguments carry their own substituted region rows.
    pub(super) fn opaque_bound_goals(
        &mut self,
        opaque: flux_ty::OpaqueTy,
        own: &[Var],
    ) -> Option<Vec<ImplRegionGoal>> {
        let ty = Ty::opaque(opaque);
        self.instantiate_opaque_goals(opaque, own, (ty, own), Some(ty), &[])
    }

    pub(super) fn instantiate_opaque_goals(
        &mut self,
        opaque: flux_ty::OpaqueTy,
        own: &[Var],
        value: (Ty, &[Var]),
        subject: Option<Ty>,
        assumptions: &[ImplRegionGoal],
    ) -> Option<Vec<ImplRegionGoal>> {
        if !self.opaque_bound_metadata(opaque) {
            return None;
        }
        let sig = self
            .sigs
            .opaques
            .get(opaque.function)?
            .get(opaque.index as usize)?;
        let owner = self.sigs.regions.fns.get(opaque.function)?;
        let decl = owner.opaques.get(opaque.index as usize)?;
        if decl.bounds.len() != sig.predicates.len()
            || sig.bound_origins.len() != sig.predicates.len()
            || decl.captures.len() != opaque.lifetimes as usize
        {
            return None;
        }
        let instance = self.opaque_instantiation(opaque, own, value)?;
        let mut env = self.caller_region_goals();
        env.extend_from_slice(assumptions);
        if subject.is_some_and(|subject| matches!(subject.kind(), TyKind::Alias(_))) {
            // The projection's owner is the same opaque occurrence. Its
            // direct bound is available before instantiating the conditions
            // written on its associated output.
            env.extend(self.opaque_bound_goals(opaque, own)?);
        }
        let mut goals = Vec::new();
        for ((bound, predicate), origin) in decl
            .bounds
            .iter()
            .zip(sig.predicates.iter())
            .zip(sig.bound_origins.iter())
        {
            if bound.predicate != *predicate
                || bound.origin != *origin
                || bound.regions.args.len() != predicate.trait_ref.args.len()
                || bound.regions.lifetimes.len()
                    != self.items.traits[predicate.trait_ref.trait_]
                        .generics
                        .lifetimes
                        .len()
            {
                return None;
            }
            if subject.is_some_and(|ty| predicate.self_ty.subst(&instance.args) != ty) {
                continue;
            }
            let rows = [&bound.subject, &bound.regions.lifetimes]
                .into_iter()
                .chain(bound.regions.args.iter());
            for &region in rows.flatten() {
                if let Region::Param(_) = region
                    && !decl.captures.contains(&region)
                {
                    return None;
                }
            }
            let goal = self.impl_region_goal_with_inputs(
                *predicate,
                &bound.subject,
                &bound.regions,
                &instance.lifetimes,
                &instance.args,
                &instance.rows,
                None,
                false,
                Some(&env),
                None,
            )?;
            if !self.impl_super_goals(goal, &mut goals, 0) {
                return None;
            }
        }
        Some(goals)
    }
}
