//! SCC-based region constraint solver, liveness, error checking, and loan scopes.

use super::*;

/// A set of universal region indices, stored inline in a `u64` bitmask for the
/// common `< 64` case and spilling to a `BitSet` for larger functions.
#[derive(Debug, Clone, Default)]
pub(super) struct EndSet {
    low: u64,
    high: Option<Box<BitSet>>,
}

impl EndSet {
    pub(super) fn is_empty(&self) -> bool {
        self.low == 0 && self.high.is_none()
    }

    pub(super) fn insert(&mut self, index: u32) {
        if index < 64 {
            self.low |= 1u64 << index;
            return;
        }
        let bit = (index - 64) as usize;
        let word = bit / 64;
        let high = self
            .high
            .get_or_insert_with(|| Box::new(BitSet::new_empty(bit + 1)));
        if high.words.len() <= word {
            high.words.resize(word + 1, 0);
        }
        high.words[word] |= 1u64 << (bit % 64);
    }

    pub(super) fn contains(&self, index: u32) -> bool {
        if index < 64 {
            return (self.low & (1u64 << index)) != 0;
        }
        let bit = (index - 64) as usize;
        let word = bit / 64;
        self.high
            .as_ref()
            .and_then(|high| high.words.get(word))
            .is_some_and(|&w| (w & (1u64 << (bit % 64))) != 0)
    }

    pub(super) fn union_with(&mut self, other: &EndSet) {
        self.low |= other.low;
        if let Some(other_high) = &other.high {
            let high = self
                .high
                .get_or_insert_with(|| Box::new(BitSet::new_empty(other_high.words.len() * 64)));
            if high.words.len() < other_high.words.len() {
                high.words.resize(other_high.words.len(), 0);
            }
            for (dst, &src) in high.words.iter_mut().zip(&other_high.words) {
                *dst |= src;
            }
        }
    }

    pub(super) fn first(&self) -> Option<u32> {
        if self.low != 0 {
            return Some(self.low.trailing_zeros());
        }
        let high = self.high.as_ref()?;
        for (i, &w) in high.words.iter().enumerate() {
            if w != 0 {
                return Some(64 + (i as u32) * 64 + w.trailing_zeros());
            }
        }
        None
    }

    pub(super) fn iter(&self) -> EndSetIter<'_> {
        EndSetIter {
            low: self.low,
            high: self.high.as_deref().map_or(&[], |b| &b.words),
            word_idx: 0,
            cur_high: 0,
        }
    }
}

pub(super) struct EndSetIter<'a> {
    low: u64,
    high: &'a [u64],
    word_idx: usize,
    cur_high: u64,
}

impl Iterator for EndSetIter<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        if self.low != 0 {
            let tz = self.low.trailing_zeros();
            self.low &= self.low - 1;
            return Some(tz);
        }
        while self.cur_high == 0 {
            let &word = self.high.get(self.word_idx)?;
            self.cur_high = word;
            self.word_idx += 1;
        }
        let tz = self.cur_high.trailing_zeros();
        self.cur_high &= self.cur_high - 1;
        Some(64 + ((self.word_idx - 1) as u32) * 64 + tz)
    }
}

/// A region's value: points, and the universal regions it must
/// outlive, by index. When `ends` is non-empty, the region covers all body
/// points implicitly so `points` need not be populated.
#[derive(Debug, Clone, Default)]
pub(super) struct Value {
    pub(super) points: IntervalSet,
    pub(super) ends: EndSet,
}

pub(super) struct Solution {
    /// Each variable's strongly connected component.
    pub(super) scc: Vec<u32>,
    pub(super) values: Vec<Value>,
}

impl<'a> Cx<'a> {
    /// The points where each local with slots is live: may be read or
    /// dropped later.
    pub(super) fn liveness(&mut self, points: &Points, include_drops: bool) -> Vec<IntervalSet> {
        let body = self.body;
        let tracked: Vec<bool> = (0..body.locals.len())
            .map(|i| self.local_base[i + 1] > self.local_base[i])
            .collect();
        let held = include_drops.then(|| crate::borrowck::held_locals(body, self.sigs, &tracked));
        let live_out =
            crate::borrowck::liveness_where(body, &tracked, include_drops, held.as_ref());
        let mut live = vec![IntervalSet::new(); body.locals.len()];
        // Walking each block backwards: where each live local's current
        // run ends.
        let mut run_end: Vec<Option<u32>> = vec![None; body.locals.len()];
        let mut open: Vec<usize> = Vec::new();
        let mut runs: Vec<Vec<(u32, u32)>> = vec![Vec::new(); body.locals.len()];
        for (block, data) in body.blocks.iter() {
            let end = points.end(block.index());
            for &local in &live_out[block.index()] {
                run_end[local as usize] = Some(end + 1);
                open.push(local as usize);
            }
            let mut at = end;
            let mut set = |local: Local, value: bool, at: u32| {
                let i = local.index();
                if !tracked[i] {
                    return;
                }
                match (value, run_end[i]) {
                    // Defined here: dead before.
                    (false, Some(e)) => {
                        runs[i].push((at + 1, e));
                        run_end[i] = None;
                    }
                    (true, None) => {
                        run_end[i] = Some(at + 1);
                        open.push(i);
                    }
                    _ => {}
                }
            };
            crate::borrowck::terminator_transfer_with_drops(
                &data.terminator.kind,
                &mut |l, v| set(l, v, at),
                include_drops,
            );
            for statement in data.statements.iter().rev() {
                at -= 1;
                crate::borrowck::statement_transfer(&statement.kind, &mut |l, v| set(l, v, at));
            }
            let start = points.start[block.index()];
            for i in open.drain(..) {
                if let Some(e) = run_end[i].take() {
                    runs[i].push((start, e));
                }
            }
        }
        for (i, mut list) in runs.into_iter().enumerate() {
            list.sort_unstable();
            for (s, e) in list {
                live[i].push(s, e);
            }
        }
        live
    }

    /// An opaque value with an explicit outlives promise can be kept alive
    /// using that promise. Captured signature parameters that its hidden
    /// storage does not need must not extend unrelated argument borrows.
    pub(super) fn storage_live_slots(&self, ty: Ty, out: &mut Vec<bool>) {
        if !ty.has_opaques() {
            let count = self
                .slot_counts
                .get(&ty)
                .copied()
                .map(|count| count as usize)
                .unwrap_or_else(|| flux_ty::regions::slots(self.items, ty));
            out.extend(std::iter::repeat_n(true, count));
            return;
        }
        match ty.kind() {
            TyKind::Ref(_, inner) => {
                out.push(true);
                self.storage_live_slots(inner, out);
            }
            TyKind::RawPtr(_, inner) | TyKind::Array(inner, _) | TyKind::Slice(inner) => {
                self.storage_live_slots(inner, out)
            }
            TyKind::Tuple(types) => {
                for &ty in types {
                    self.storage_live_slots(ty, out);
                }
            }
            TyKind::Adt(adt, args) => {
                out.extend(std::iter::repeat_n(
                    true,
                    self.items.structs[adt.strukt].generics.lifetimes.len(),
                ));
                for &ty in args {
                    self.storage_live_slots(ty, out);
                }
            }
            TyKind::Closure(_, args) => {
                self.storage_live_slots(flux_ty::ClosureArgs::split(args).upvars, out)
            }
            TyKind::Opaque(opaque) => {
                let decl = self
                    .sigs
                    .regions
                    .fns
                    .get(opaque.function)
                    .and_then(|regions| regions.opaques.get(opaque.index as usize));
                let promised = decl.filter(|decl| {
                    !decl.outlives.is_empty()
                        && decl.captures.len() == opaque.lifetimes as usize
                        && decl.outlives.iter().all(|region| {
                            *region == Region::Static || decl.captures.contains(region)
                        })
                });
                if let Some(decl) = promised {
                    out.extend(
                        decl.captures
                            .iter()
                            .map(|region| decl.outlives.contains(region)),
                    );
                    for &ty in opaque.args {
                        out.extend(std::iter::repeat_n(
                            false,
                            flux_ty::regions::slots(self.items, ty),
                        ));
                    }
                } else {
                    out.extend(std::iter::repeat_n(true, opaque.lifetimes as usize));
                    for &ty in opaque.args {
                        self.storage_live_slots(ty, out);
                    }
                }
            }
            _ => out.extend(std::iter::repeat_n(
                true,
                flux_ty::regions::slots(self.items, ty),
            )),
        }
    }

    /// Regions a destructor can inspect. A type with no Drop implementation
    /// delegates destruction to its fields; borrowed fields themselves do not
    /// inspect their referents. Unknown types and user destructors remain live.
    pub(super) fn drop_live_vars(&mut self) -> FxHashSet<Var> {
        // Measure generic argument structure with a fixed budget. Descending
        // nested containers is finite, while a repeated declaration whose
        // arguments grow needs a conservative stop before expanding its fields.
        fn weight(ty: Ty, remaining: &mut usize) {
            if *remaining == 0 {
                return;
            }
            *remaining -= 1;
            match ty.kind() {
                TyKind::Ref(_, t)
                | TyKind::RawPtr(_, t)
                | TyKind::Array(t, _)
                | TyKind::Slice(t) => weight(t, remaining),
                TyKind::Tuple(args) | TyKind::Adt(_, args) | TyKind::Closure(_, args) => {
                    for &ty in args {
                        weight(ty, remaining);
                        if *remaining == 0 {
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
        fn size(ty: Ty) -> usize {
            let mut remaining = 128;
            weight(ty, &mut remaining);
            128 - remaining
        }
        // Repeated fields may expose the same slots of the same type. The
        // active path is part of the key because it controls recursive growth.
        type Walked = FxHashSet<(Ty, Slots, SmallVec<[Ty; 8]>)>;
        fn visit(
            cx: &mut Cx<'_>,
            ty: Ty,
            vars: &[Var],
            active: &mut Vec<Ty>,
            walked: &mut Walked,
            out: &mut FxHashSet<Var>,
        ) {
            let ty = cx.normalize(ty);
            // A field with no region slots cannot make an enclosing
            // lifetime live just because its owned fields are recursive.
            if vars.is_empty() && cx.slots(ty) == 0 {
                return;
            }
            match ty.kind() {
                TyKind::Ref(..) | TyKind::RawPtr(..) | TyKind::FnDef(_) | TyKind::FnPtr(_) => {}
                TyKind::Array(_, len) if len.as_usize() == Some(0) => {}
                TyKind::Array(elem, _) | TyKind::Slice(elem) => {
                    visit(cx, elem, vars, active, walked, out)
                }
                TyKind::Tuple(types) => {
                    let mut at = 0;
                    for &ty in types {
                        let n = cx.slots(ty) as usize;
                        visit(
                            cx,
                            ty,
                            vars.get(at..at + n).unwrap_or(&[]),
                            active,
                            walked,
                            out,
                        );
                        at += n;
                    }
                }
                TyKind::Closure(_, args) => visit(
                    cx,
                    flux_ty::ClosureArgs::split(args).upvars,
                    vars,
                    active,
                    walked,
                    out,
                ),
                TyKind::Adt(adt, _)
                    if flux_solve::is_lang_struct(cx.items, adt.strukt, "manually_drop") => {}
                // PhantomData is an ownership declaration even though it has
                // no physical fields. Owned references have no destructor;
                // owned values with Drop keep the regions their Drop may read.
                TyKind::Adt(adt, args)
                    if flux_solve::is_lang_struct(cx.items, adt.strukt, "phantom_data") =>
                {
                    if let Some(&owned) = args.first() {
                        visit(cx, owned, vars, active, walked, out);
                    }
                }
                TyKind::Adt(adt, args) => {
                    if let Some(imp) = flux_solve::traits::drop_impl(cx.items, cx.sigs, adt.strukt)
                    {
                        let generics = &cx.items.impls[imp].generics;
                        if !generics.params.iter().any(|p| p.may_dangle)
                            && !generics.lifetimes.iter().any(|p| p.may_dangle)
                        {
                            out.extend(vars.iter().copied());
                            return;
                        }
                        // A Drop impl's distinct header parameters map the
                        // promise to the instantiated owner's slots, including
                        // reordered lifetime and type parameters.
                        let lifetimes = cx.items.structs[adt.strukt].generics.lifetimes.len();
                        let header = cx.sigs.regions.impls.get(imp).map(|r| &*r.self_ty);
                        for (i, &var) in vars.iter().take(lifetimes).enumerate() {
                            let dangling = header.and_then(|r| r.get(i)).is_some_and(|r| {
                                matches!(r, Region::Param(p) if generics.lifetimes.get(*p as usize).is_some_and(|p| p.may_dangle))
                            });
                            if !dangling {
                                out.insert(var);
                            }
                        }
                        let template = cx.sigs.impls.get(imp).and_then(|t| match t.kind() {
                            TyKind::Adt(_, args) => Some(args),
                            _ => None,
                        });
                        let mut at = lifetimes;
                        for (i, &arg) in args.iter().enumerate() {
                            let n = cx.slots(arg) as usize;
                            let dangling = template.and_then(|args| args.get(i)).is_some_and(|t| {
                                matches!(t.kind(), TyKind::Param(p) if generics.params.get(p.index as usize).is_some_and(|p| p.may_dangle))
                            });
                            if !dangling {
                                out.extend(vars.get(at..at + n).unwrap_or(vars).iter().copied());
                            }
                            at += n;
                        }
                        // The unsafe promise does not suppress destruction of
                        // owned fields. Continue through actual storage below.
                    }
                    if active.contains(&ty) {
                        return;
                    }
                    // A single repetition can be finite, such as
                    // Option<Selection> containing an Option<&str>. Permit
                    // that field walk before bounding repeated growth.
                    let mut same_declaration = active.iter().rev().filter(|previous| {
                        matches!(previous.kind(), TyKind::Adt(previous, _) if previous.strukt == adt.strukt)
                    });
                    let growing = same_declaration.next().is_some_and(|&previous| {
                        same_declaration.next().is_some() && size(ty) >= size(previous)
                    });
                    if growing || active.len() >= 64 {
                        out.extend(vars.iter().copied());
                        return;
                    }
                    let key = (ty, Slots::from_slice(vars), SmallVec::from_slice(active));
                    if walked.contains(&key) {
                        return;
                    }
                    let before = cx.vars;
                    active.push(ty);
                    let variants = cx
                        .sigs
                        .variant_starts
                        .get(adt.strukt)
                        .map_or(1, |v| v.len().saturating_sub(1));
                    for variant in 0..variants {
                        let fields = flux_solve::variant_fields(cx.sigs, ty, variant as u32)
                            .map_or(0, |f| f.len());
                        for field in 0..fields {
                            let (field_ty, field_vars) =
                                cx.field_regions(ty, vars, Some(variant as u32), field as u32);
                            if field_ty == Ty::ERROR {
                                out.extend(vars.iter().copied());
                            } else {
                                visit(cx, field_ty, &field_vars, active, walked, out);
                            }
                        }
                    }
                    active.pop();
                    if cx.vars == before {
                        walked.insert(key);
                    }
                }
                TyKind::Param(_)
                | TyKind::Alias(_)
                | TyKind::Opaque(_)
                | TyKind::Dynamic(_)
                | TyKind::Error => {
                    out.extend(vars.iter().copied());
                }
                _ => {}
            }
        }
        let mut live = FxHashSet::default();
        let locals: Vec<_> = self
            .local_base
            .windows(2)
            .enumerate()
            .map(|(i, w)| (i, w[0], w[1]))
            .collect();
        for (local, start, end) in locals {
            if start == end {
                continue;
            }
            let ty = self.body.locals[Local::from_raw(local as u32)].ty;
            let vars: Vec<_> = (start..end).collect();
            let before = self.vars;
            let mut found = FxHashSet::default();
            visit(
                self,
                ty,
                &vars,
                &mut Vec::new(),
                &mut Walked::default(),
                &mut found,
            );
            // An unrepresented field map adds fresh slots tied to the whole
            // owner. Keep that owner conservative rather than lose obligations.
            if found.iter().any(|&v| v >= before) {
                live.extend(vars);
            } else {
                live.extend(found);
            }
        }
        live
    }

    /// Each region's value: its strongly connected component's, made of
    /// what its members are live at and the values of the components
    /// they outlive.
    pub(super) fn solve(
        &mut self,
        _points: &Points,
        liveness: &[IntervalSet],
        uses: &[IntervalSet],
    ) -> Solution {
        // Higher-ranked trait goals may introduce rigid regions while building
        // body constraints, after the initial signature relation was closed.
        self.close_known();
        for PointerCheck {
            before,
            bound,
            implied,
            range,
            ..
        } in std::mem::take(&mut self.pointer_checks)
        {
            let universal = self.universal.len();
            let known = self.known_pairs.len();
            for &var in &bound {
                if !self.universal_of.contains_key(&var) {
                    self.universal_of.insert(var, self.universal.len() as u32);
                    self.universal.push((var, "'pointer_bound".into()));
                }
            }
            self.add_known_input_regions(&implied);
            self.close_known();
            self.check_pointer_proof(before, &bound, &implied, universal, known, range);
        }
        let drop_live = self.drop_live_vars();
        let n = self.vars as usize;
        // The successors of each variable: what it outlives.
        let edges = Adjacency::new(n, self.constraints.iter().map(|c| (c.sup, c.sub)));
        self.by_sup = std::cell::OnceCell::new();
        let mut scratch = Vec::new();
        let (scc, order) = tarjan(&edges);
        let count = order.len();
        let mut values = vec![Value::default(); count];
        // Each component's own: its locals' liveness and its universal
        // regions'.
        let mut var_local = vec![u32::MAX; n];
        for (local, w) in self.local_base.windows(2).enumerate() {
            let mut live = Vec::new();
            self.storage_live_slots(
                self.body.locals[Local::from_raw(local as u32)].ty,
                &mut live,
            );
            debug_assert_eq!(live.len(), (w[1] - w[0]) as usize);
            for (v, needed) in (w[0]..w[1]).zip(live) {
                if needed {
                    var_local[v as usize] = local as u32;
                }
            }
        }
        for v in 0..n {
            let c = scc[v] as usize;
            if let Some(&u) = self.universal_of.get(&(v as u32)) {
                values[c].ends.insert(u);
                values[c].points = IntervalSet::full(0);
            }
            if !values[c].ends.is_empty() {
                continue;
            }
            let local = var_local[v];
            if local != u32::MAX {
                values[c].points.union_with_scratch(
                    if drop_live.contains(&(v as Var)) {
                        &liveness[local as usize]
                    } else {
                        &uses[local as usize]
                    },
                    &mut scratch,
                );
            }
        }
        // The members of each component, for its successors.
        let members = Adjacency::new(count, scc.iter().enumerate().map(|(v, &c)| (c, v as u32)));
        let mut seen_succ = vec![u32::MAX; count];
        // Components come out of Tarjan's algorithm after those they
        // reach.
        for &c in &order {
            let c_u32 = c;
            let c = c as usize;
            let mut value = std::mem::take(&mut values[c]);
            for &v in &members[c] {
                for &succ in &edges[v as usize] {
                    let s = scc[succ as usize] as usize;
                    if s == c || seen_succ[s] == c_u32 {
                        continue;
                    }
                    seen_succ[s] = c_u32;
                    let was_empty = value.ends.is_empty();
                    value.ends.union_with(&values[s].ends);
                    if !value.ends.is_empty() {
                        if was_empty {
                            value.points = IntervalSet::new();
                        }
                    } else {
                        value
                            .points
                            .union_with_scratch(&values[s].points, &mut scratch);
                    }
                }
            }
            values[c] = value;
        }
        Solution { scc, values }
    }

    pub(super) fn known(&self, a: u32, b: u32) -> bool {
        a == 0
            || a == b
            || match self.known.get(&a) {
                Some(KnownOutlives::Static) => true,
                Some(KnownOutlives::Regions(reachable)) => reachable.contains(&b),
                None => false,
            }
    }

    /// Fixed signature data and parent/capture rows form requirements checked
    /// by the closure's creator/call. Its own borrow and independently borrowed
    /// annotated inputs remain rigid. Unrepresented endpoints cannot export.
    pub(super) fn closure_relation(&self, source: u32, target: u32) -> Option<(Ext, Ext)> {
        let upvars = self.body.upvars.as_ref()?;
        let source = self.closure_region(source)?;
        let target = self.closure_region(target)?;
        let own_arg = matches!(source, Ext::Arg(k) if !upvars.fixed_args.contains(&k))
            && upvars.annotated_refs;
        (source != Ext::SelfRef && !own_arg).then_some((source, target))
    }

    /// Universal regions that must outlive others the function does not
    /// know they do.
    pub(super) fn check_universal(&mut self, solution: &Solution) -> Vec<Diagnostic> {
        let mut errors = Vec::new();
        for a in 0..self.universal.len() as u32 {
            let var = self.universal[a as usize].0;
            let value = &solution.values[solution.scc[var as usize] as usize];
            for b in value.ends.iter() {
                if self.known(a, b) {
                    continue;
                }
                // A closure's lifetimes are its creator's to relate,
                // except its reference to itself, which nothing it is
                // given may outlive.
                if let Some(upvars) = &self.body.upvars {
                    let target = self.universal[b as usize].0;
                    let (_, range) = self.blame(var, target);
                    if let Some((source, target)) = self.closure_relation(a, b) {
                        self.own_requirements.push((source, target, range));
                        continue;
                    }
                    let message = if self.closure_region(a) == Some(Ext::SelfRef)
                        && upvars.kind == flux_ty::ClosureKind::FnMut
                    {
                        "captured variable cannot escape `FnMut` closure body"
                    } else {
                        "lifetime may not live long enough"
                    };
                    errors.push(Diagnostic::new(range, message));
                    continue;
                }
                let target = self.universal[b as usize].0;
                let (category, range) = self.blame(var, target);
                // rustc's E0521: a parameter's lifetime that a call needs
                // to be `'static`.
                let message = if b == 0
                    && category == Category::CallArgument
                    && self.in_params.contains(&a)
                    && self.body.owner.is_some()
                {
                    "borrowed data escapes outside of function"
                } else {
                    "lifetime may not live long enough"
                };
                errors.push(Diagnostic::new(range, message));
                // One error per lifetime, as rustc reports.
                break;
            }
        }
        errors
    }

    /// The parameters and associated types that must outlive universal
    /// regions they are not known to.
    pub(super) fn check_type_tests(&mut self, solution: &Solution) -> Vec<Diagnostic> {
        let mut errors = Vec::new();
        for (sources, target, range) in &self.family_outlives_tests {
            let value = |var: Var| &solution.values[solution.scc[var as usize] as usize];
            let target = value(*target);
            if !sources.iter().any(|&source| {
                let source = value(source);
                let points_ok = !source.ends.is_empty()
                    || (target.ends.is_empty() && source.points.contains_all(&target.points));
                points_ok
                    && target
                        .ends
                        .iter()
                        .all(|end| source.ends.iter().any(|origin| self.known(origin, end)))
            }) {
                errors.push(Diagnostic::new(
                    *range,
                    "associated output outlives inputs cannot be proved",
                ));
            }
        }
        for &(ty, var, range) in &self.type_tests {
            let value = &solution.values[solution.scc[var as usize] as usize];
            for e in value.ends.iter() {
                if self.known_type_outlives(ty, e, &mut Vec::new()) {
                    continue;
                }
                // A closure may require a known input type bound to flow
                // through one of its exported region relations. That relation
                // is checked at its creator/call, never assumed unconditionally.
                let external = self.closure_region(e);
                if let Some(external) = external
                    && self
                        .universal
                        .iter()
                        .enumerate()
                        .any(|(origin, &(var, _))| {
                            let origin = origin as u32;
                            let relation_exported = self.known(origin, e)
                                || self.own_requirements.iter().any(|&(a, b, _)| {
                                    self.closure_region(origin) == Some(a) && b == external
                                });
                            relation_exported
                                && solution.values[solution.scc[var as usize] as usize]
                                    .ends
                                    .contains(e)
                                && self.known_type_outlives(ty, origin, &mut Vec::new())
                        })
                {
                    continue;
                }
                if let Some(external) = external {
                    let requirement = (ty, external, range);
                    if !self.own_type_requirements.contains(&requirement) {
                        self.own_type_requirements.push(requirement);
                    }
                    continue;
                }
                let what = match ty.kind() {
                    TyKind::Param(_) => format!("the parameter type `{ty}`"),
                    _ => format!("the associated type `{ty}`"),
                };
                let d = Diagnostic::new(range, format!("{what} may not live long enough"));
                if !errors.contains(&d) {
                    errors.push(d);
                }
                break;
            }
        }
        errors
    }

    /// A projection outlives a region if all its inputs do. Lifetime-bearing
    /// trait references or type arguments need their represented region maps;
    /// do not infer anything from erased inputs in those cases.
    pub(super) fn known_type_outlives(&self, ty: Ty, end: u32, active: &mut Vec<Ty>) -> bool {
        if let TyKind::Alias(alias) = ty.kind()
            && self.declared_static_output(alias)
        {
            return true;
        }
        // Lifetime-bearing projections need their occurrence's concrete rows.
        // Type/const-only families can use type facts when all their arguments
        // have zero slots; no occurrence regions are erased in that case.
        if matches!(ty.kind(), TyKind::Alias(alias)
            if flux_ty::regions::has_projection_inputs(self.items, alias)
                && (alias.owner_lifetimes != 0 || alias.family_lifetimes != 0
                    || alias.template_args().iter().any(|&arg| flux_ty::regions::slots(self.items, arg) != 0)))
        {
            return false;
        }
        let normalized = self.normalize(ty);
        // An inherited projection can forward through another associated
        // type. A signature's implied bound applies to that same normalized
        // type, while selection/header lifetime obligations remain checked
        // by the projection recipes. Do not infer equality from erased
        // region-bearing projection inputs.
        let represented = match normalized.kind() {
            TyKind::Alias(alias) => {
                alias.owner_lifetimes == 0
                    && alias.family_lifetimes == 0
                    && self.items.traits[alias.trait_]
                        .generics
                        .lifetimes
                        .is_empty()
                    && alias
                        .template_args()
                        .iter()
                        .all(|&arg| flux_ty::regions::slots(self.items, arg) == 0)
            }
            _ => flux_ty::regions::slots(self.items, normalized) == 0,
        };
        if self.known_types.iter().any(|&(t, b)| {
            if !self.known(self.universal_of[&b], end) {
                return false;
            }
            if t == ty {
                return true;
            }
            let fact = self.normalize(t);
            if represented && fact == normalized {
                return true;
            }
            // A signature may promise that an associated output outlives a
            // region. A represented equality such as `Target = Wrapper<T>`
            // makes the wrapper's type arguments outlive that same region.
            matches!(t.kind(), TyKind::Alias(alias)
                if alias.owner_lifetimes == 0 && alias.family_lifetimes == 0
                    && self.items.traits[alias.trait_].generics.lifetimes.is_empty()
                    && alias.template_args().iter().all(|&arg| flux_ty::regions::slots(self.items, arg) == 0))
                && !fact.has_aliases()
                && flux_ty::regions::slots(self.items, fact) == 0
                && flux_ty::regions::outlives_type_components(self.items, self.sigs, fact).contains(&ty)
        }) {
            return true;
        }
        // Caller trait assumptions also supply their declared static Self
        // contract, including owner predicates of default trait methods.
        if represented
            && self.normalization.memberships().iter().any(|predicate| {
                predicate.self_ty == ty
                    && trait_requires_static_self(self.sigs, predicate.trait_ref.trait_)
            })
        {
            return true;
        }
        let TyKind::Alias(alias) = ty.kind() else {
            return false;
        };
        if active.contains(&ty)
            || !self.items.traits[alias.trait_]
                .generics
                .lifetimes
                .is_empty()
            || alias.args.is_empty()
            || alias
                .template_args()
                .iter()
                .any(|&arg| flux_ty::regions::slots(self.items, arg) != 0)
        {
            return false;
        }
        active.push(ty);
        let holds = alias.template_args().iter().all(|&arg| {
            flux_ty::regions::outlives_type_components(self.items, self.sigs, arg)
                .into_iter()
                .all(|component| self.known_type_outlives(component, end, active))
        });
        active.pop();
        holds
    }

    /// The constraint to blame for `from` outliving `to`: on the path of
    /// constraints between them, the first of the most interesting
    /// category, as rustc picks.
    pub(super) fn blame(&self, from: Var, to: Var) -> (Category, TextRange) {
        let by_sup = self.by_sup.get_or_init(|| {
            Adjacency::new(
                self.vars as usize,
                self.constraints
                    .iter()
                    .enumerate()
                    .map(|(i, c)| (c.sup, i as u32)),
            )
        });
        blame_path(self.vars as usize, &self.constraints, by_sup, from, to)
    }

    /// Where each loan is in scope: from where it is made, the points
    /// its region contains that are reachable without leaving it or
    /// passing a write of what it borrows.
    pub(super) fn loan_scopes(
        &self,
        points: &Points,
        solution: &Solution,
        loans: &[LoanInfo<'_>],
    ) -> Vec<IntervalSet> {
        if loans.is_empty() {
            return Vec::new();
        }
        let body = self.body;
        // The points that write each local or a part of it, in order.
        let mut kills: Vec<Vec<(u32, &Place)>> = vec![Vec::new(); body.locals.len()];
        let storage_dead: Vec<Place> = (0..body.locals.len() as u32)
            .map(|l| Place::from(Local::from_raw(l)))
            .collect();
        for (block, data) in body.blocks.iter() {
            for (i, statement) in data.statements.iter().enumerate() {
                let point = points.point(block, i);
                match &statement.kind {
                    StatementKind::Assign(dest, _) => kills[dest.local.index()].push((point, dest)),
                    StatementKind::StorageDead(local) => {
                        kills[local.index()].push((point, &storage_dead[local.index()]))
                    }
                    StatementKind::PlaceMention(_) => {}
                }
            }
            if let TerminatorKind::Call { dest, .. } | TerminatorKind::CallIndirect { dest, .. } =
                &data.terminator.kind
            {
                let point = points.point(block, data.statements.len());
                kills[dest.local.index()].push((point, dest));
            }
        }
        let mut visited = BitSet::new_empty(body.blocks.len());
        let mut touched: Vec<usize> = Vec::new();
        let mut scopes = Vec::with_capacity(loans.len());
        let mut runs: Vec<(u32, u32)> = Vec::new();
        let mut stack: Vec<(usize, u32)> = Vec::new();
        for (id, loan) in loans.iter().enumerate() {
            let var = self.loan_vars[id];
            let value = &solution.values[solution.scc[var as usize] as usize];
            let everywhere = !value.ends.is_empty();
            // A write of the borrowed place, or of a place it is part of,
            // kills the loan.
            let kills = &kills[loan.place.local.index()];
            let kills_loan = |written: &Place| {
                written.projection.len() <= loan.place.projection.len()
                    && written
                        .projection
                        .iter()
                        .zip(loan.place.projection.iter())
                        .all(|(a, b)| a == b)
            };
            let first_kill = |from: u32, to: u32| -> Option<u32> {
                let i = kills.partition_point(|&(p, _)| p < from);
                kills[i..]
                    .iter()
                    .take_while(|&&(p, _)| p <= to)
                    .find(|(_, w)| kills_loan(w))
                    .map(|&(p, _)| p)
            };
            runs.clear();
            stack.push((
                loan.block.index(),
                points.point(loan.block, loan.statement + 1),
            ));
            while let Some((block, from)) = stack.pop() {
                let end = points.end(block);
                let limit = if everywhere {
                    end
                } else {
                    match value.points.run_of(from) {
                        Some((_, hi)) => (hi - 1).min(end),
                        None => continue,
                    }
                };
                if let Some(k) = first_kill(from, limit) {
                    runs.push((from, k + 1));
                    continue;
                }
                runs.push((from, limit + 1));
                if limit == end {
                    for succ in body.blocks[BasicBlock::from_raw(block as u32)]
                        .terminator
                        .successors()
                    {
                        let succ = succ.index();
                        if !visited.contains(succ) {
                            visited.insert(succ);
                            touched.push(succ);
                            stack.push((succ, points.start[succ]));
                        }
                    }
                }
            }
            for b in touched.drain(..) {
                visited.remove(b);
            }
            runs.sort_unstable();
            let mut scope = IntervalSet::new();
            for &(s, e) in &runs {
                scope.push(s, e);
            }
            scopes.push(scope);
        }
        scopes
    }
}

/// The constraint to blame for `from` outliving `to`: on the path of
/// constraints between them, the first of the most interesting category.
pub(super) fn blame_path(
    n: usize,
    constraints: &[Constraint],
    by_sup: &Adjacency,
    from: Var,
    to: Var,
) -> (Category, TextRange) {
    let mut came: Vec<u32> = vec![u32::MAX; n];
    let mut queue = std::collections::VecDeque::new();
    let mut seen = BitSet::new_empty(n);
    seen.insert(from as usize);
    queue.push_back(from);
    let mut found = false;
    while let Some(v) = queue.pop_front() {
        if v == to {
            found = true;
            break;
        }
        for &c in &by_sup[v as usize] {
            let sub = constraints[c as usize].sub as usize;
            if !seen.contains(sub) {
                seen.insert(sub);
                came[sub] = c;
                queue.push_back(sub as u32);
            }
        }
    }
    if !found {
        return (Category::Boring, TextRange::default());
    }
    let mut path = Vec::new();
    let mut v = to;
    while v != from {
        let c = came[v as usize];
        path.push(c);
        v = constraints[c as usize].sup;
    }
    path.reverse();
    path.iter()
        .rev()
        .map(|&c| &constraints[c as usize])
        .filter(|c| c.range != TextRange::default())
        .min_by_key(|c| c.category)
        .map_or((Category::Boring, TextRange::default()), |c| {
            (c.category, c.range)
        })
}

/// Tarjan's strongly connected components of the graph `edges`,
/// iteratively: each node's component, and the components in the order
/// they complete, each after every one it reaches.
pub(super) fn tarjan(edges: &Adjacency) -> (Vec<u32>, Vec<u32>) {
    let n = edges.offsets.len() - 1;
    const NONE: u32 = u32::MAX;
    let mut index = vec![NONE; n];
    let mut low = vec![0u32; n];
    let mut on_stack = BitSet::new_empty(n);
    let mut stack: Vec<u32> = Vec::new();
    let mut scc = vec![NONE; n];
    let mut order: Vec<u32> = Vec::new();
    let mut next = 0u32;
    // (node, next edge to visit)
    let mut work: Vec<(u32, usize)> = Vec::new();
    for root in 0..n as u32 {
        if index[root as usize] != NONE {
            continue;
        }
        work.push((root, 0));
        while let Some(&(v, i)) = work.last() {
            let vi = v as usize;
            if i == 0 && index[vi] == NONE {
                index[vi] = next;
                low[vi] = next;
                next += 1;
                stack.push(v);
                on_stack.insert(vi);
            }
            if let Some(&w) = edges[vi].get(i) {
                if let Some(top) = work.last_mut() {
                    top.1 += 1;
                }
                let wi = w as usize;
                if index[wi] == NONE {
                    work.push((w, 0));
                } else if on_stack.contains(wi) {
                    low[vi] = low[vi].min(index[wi]);
                }
                continue;
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                let p = parent as usize;
                low[p] = low[p].min(low[vi]);
            }
            if low[vi] == index[vi] {
                let id = order.len() as u32;
                loop {
                    let w = stack.pop().expect("v is on the stack");
                    on_stack.remove(w as usize);
                    scc[w as usize] = id;
                    if w == v {
                        break;
                    }
                }
                order.push(id);
            }
        }
    }
    (scc, order)
}

/// Compressed adjacency, preserving input order within each row.
#[derive(Default, PartialEq, Eq)]
pub(in crate::borrowck) struct Adjacency {
    pub(super) offsets: Vec<usize>,
    values: Vec<u32>,
}

impl Adjacency {
    pub(in crate::borrowck) fn new(
        nodes: usize,
        edges: impl Iterator<Item = (u32, u32)> + Clone,
    ) -> Self {
        let mut offsets = vec![0; nodes + 1];
        for (from, _) in edges.clone() {
            offsets[from as usize + 1] += 1;
        }
        for i in 0..nodes {
            offsets[i + 1] += offsets[i];
        }
        let mut values = vec![0; offsets[nodes]];
        let mut cursor = offsets[..nodes].to_vec();
        for (from, to) in edges {
            values[cursor[from as usize]] = to;
            cursor[from as usize] += 1;
        }
        Self { offsets, values }
    }
}

impl std::ops::Index<usize> for Adjacency {
    type Output = [u32];
    fn index(&self, node: usize) -> &[u32] {
        &self.values[self.offsets[node]..self.offsets[node + 1]]
    }
}
