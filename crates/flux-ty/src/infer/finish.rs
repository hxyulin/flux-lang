//! The end of inference: what is still unknown gets its fallback type, and
//! the body's tables their final types and lifetimes.
use super::{
    ArenaMap, BinaryOp, Capture, ClosureInfo, ConstInstance, Ctx, Deferred, DeferredAutoTrait,
    Diagnostic, Expr, ExprId, FxHashSet, InferVar, InferenceResult, Instance, Mutability,
    OverloadedDeref, Pat, Res, Stmt, Ty, TyKind, VarValue,
};
use crate::regions::{Region, TypeArgRegions};

impl Ctx<'_> {
    pub(super) fn finish(mut self) -> InferenceResult {
        let mut reported = std::mem::take(&mut self.reported_vars);
        for (expr, residual, ret) in std::mem::take(&mut self.pending_try_returns) {
            self.check_try_return(expr, residual, ret);
        }
        let try_outputs = std::mem::take(&mut self.try_outputs);
        // Associated output obligations can settle a `?` result or a nested
        // opaque return before never fallback. In particular, a returned
        // opaque value may already supply the hidden type through its bounds.
        if !self.closures.is_empty()
            || !self.own_opaques.is_empty()
            || try_outputs
                .iter()
                .any(|&ty| matches!(self.shallow(ty).kind(), TyKind::Infer(_)))
        {
            self.select_obligations();
        }
        // Closure captures also need numeric literal defaults and the types
        // inferred by trait selection.
        if !self.closures.is_empty() {
            self.default_numeric_vars();
            self.analyze_closures();
        }
        self.apply_fallbacks(try_outputs);
        // A contextual `as _` can learn its function-pointer target only
        // after the enclosing iterator or result type has been constrained.
        // Reify before resolving the item's generic arguments or reporting
        // ambiguous obligations, using the ordinary ABI and binder checks.
        self.select_obligations();
        self.coerce_deferred(&mut reported);
        self.finish_obligations(&mut reported);
        self.resolve_deferred_casts(&mut reported);
        let opaques = self.hidden_types(&mut reported);
        self.report_unknown_lets(&mut reported);
        // HIR indices retain the maps' index order without an entry snapshot.
        for (expr, _) in self.body.exprs.iter() {
            if let Some(&ty) = self.expr_types.get(expr) {
                let ty = self.resolve(ty, &mut reported);
                self.expr_types.insert(expr, ty);
            }
            if let Some((ty, fields)) = self.offsets.get(expr).cloned() {
                let ty = self.resolve(ty, &mut reported);
                self.offsets.insert(expr, (ty, fields));
            }
        }
        for (binding, _) in self.body.bindings.iter() {
            if let Some(&ty) = self.binding_types.get(binding) {
                let ty = self.resolve(ty, &mut reported);
                self.binding_types.insert(binding, ty);
            }
        }
        let instances = std::mem::take(&mut self.calls);
        let mut calls = ArenaMap::new();
        for (expr, (function, args)) in instances.iter() {
            let function = *function;
            let args = crate::ty::map_list(args, |a| self.resolve(a, &mut reported));
            self.check_sized_args(expr, function, args);
            self.check_trait_default_regions(expr, self.items.functions[function].owner, args);
            if self.items.functions[function].ctor.is_some()
                && self
                    .sigs
                    .is_unsized(self.sigs.fns[function].ret.subst(args))
            {
                self.error(self.range(expr), "constructor arguments must be sized");
            }
            calls.insert(expr, Instance { function, args });
        }
        let (call_regions, item_value_regions) = self.call_region_tables(&calls);
        let used = std::mem::take(&mut self.consts);
        let mut consts = ArenaMap::new();
        let mut const_arg_regions = ArenaMap::new();
        for (expr, (konst, args)) in used.iter() {
            let konst = *konst;
            let args = crate::ty::map_list(args, |a| self.resolve(a, &mut reported));
            self.check_trait_default_regions(expr, self.items.consts[konst].owner, args);
            let instance = ConstInstance { konst, args };
            if let Some(rows) = self.constant_arg_regions(expr, instance) {
                const_arg_regions.insert(expr, rows);
            }
            consts.insert(expr, instance);
        }
        self.consts = used;
        let mut expr_regions = self.constructor_regions(&calls, &consts, &const_arg_regions);
        for (expr, row) in item_value_regions {
            expr_regions.insert(expr, row);
        }
        let variants = self
            .associated_variants
            .iter()
            .map(|(expr, _)| expr)
            .collect::<Vec<_>>();
        for expr in variants {
            let Expr::Call { callee, .. } = self.body.exprs[expr] else {
                continue;
            };
            let Expr::Path(Res::Assoc {
                ty: Some(written), ..
            }) = self.body.exprs[callee]
            else {
                continue;
            };
            let Some(&ty) = self.expr_types.get(expr) else {
                continue;
            };
            if ty.has_error() || crate::regions::slots(self.items, ty) == 0 {
                continue;
            }
            match self.written_type_regions(written, ty) {
                Some(row) if row.len() == crate::regions::slots(self.items, ty) => {
                    expr_regions.insert(expr, row);
                }
                _ => self.error(
                    self.range(callee),
                    "associated variant lifetime arguments are not supported yet",
                ),
            }
        }

        for (expr, data) in self.body.exprs.iter() {
            if let Expr::Cast { ty: written, .. } = data
                && let Some(&ty) = self.expr_types.get(expr)
                && let Some(regions) = self.written_type_regions(*written, ty)
                && regions.iter().any(|r| *r != Region::Erased)
            {
                expr_regions.insert(expr, regions);
            }
        }
        self.calls = instances;
        let overloaded = std::mem::take(&mut self.overloads);
        let mut overloads = ArenaMap::new();
        for (expr, (function, args)) in overloaded.iter() {
            let function = *function;
            let args = crate::ty::map_list(args, |a| self.resolve(a, &mut reported));
            // Trait selection can settle an inferred operand to a scalar.
            // A comparison of two scalars of the same type is built in.
            if let Expr::Binary {
                op: BinaryOp::Cmp(_),
                lhs,
                rhs,
            } = self.body.exprs[expr]
                && let [left, right] = args
                && left == right
                && matches!(
                    left.kind(),
                    TyKind::Int(_) | TyKind::Float(_) | TyKind::Bool | TyKind::Char
                )
                && self.expr_types.get(lhs) == Some(left)
                && self.expr_types.get(rhs) == Some(right)
            {
                continue;
            }
            overloads.insert(expr, Instance { function, args });
        }
        self.overloads = overloaded;
        self.check_const_operators(&overloads);
        let converted = std::mem::take(&mut self.try_conversions);
        let mut try_conversions = ArenaMap::new();
        for (expr, (function, args)) in converted.iter() {
            let function = *function;
            let args = crate::ty::map_list(args, |a| self.resolve(a, &mut reported));
            if args[0] != args[1] {
                try_conversions.insert(expr, Instance { function, args });
            }
        }
        self.try_conversions = converted;
        let mut never_coercions = ArenaMap::new();
        for (expr, _) in self.body.exprs.iter() {
            if let Some(&ty) = self.never_coercions.get(expr) {
                never_coercions.insert(expr, self.resolve(ty, &mut reported));
            }
        }
        let mut unsizes = ArenaMap::new();
        for (expr, _) in self.body.exprs.iter() {
            if let Some(&ty) = self.unsizes.get(expr) {
                unsizes.insert(expr, self.resolve(ty, &mut reported));
            }
        }
        let mut resolve_steps = |cx: &mut Self, map: &ArenaMap<Expr, Vec<OverloadedDeref>>| {
            let mut out = ArenaMap::new();
            for (expr, steps) in map.iter() {
                let steps = steps
                    .iter()
                    .copied()
                    .map(|step| OverloadedDeref {
                        ty: cx.resolve(step.ty, &mut reported),
                        target: cx.resolve(step.target, &mut reported),
                        ..step
                    })
                    .collect();
                out.insert(expr, steps);
            }
            out
        };
        let overloaded = std::mem::take(&mut self.overloaded_derefs);
        let overloaded_derefs = resolve_steps(&mut self, &overloaded);
        let coerced = std::mem::take(&mut self.coercion_derefs);
        let coercion_derefs = resolve_steps(&mut self, &coerced);
        let mut pat_types = ArenaMap::new();
        for (pat, _) in self.body.pats.iter() {
            if let Some(&ty) = self.pat_types.get(pat) {
                pat_types.insert(pat, self.resolve(ty, &mut reported));
            }
        }
        let (let_regions, closure_context_regions) = self.let_annotation_regions(&mut reported);
        self.run_deferred(&mut reported);
        self.check_sized();
        for (call, expr) in self.body.exprs.iter() {
            if let Expr::MethodCall { receiver, .. } = *expr
                && let Some(method) = self.methods.get(call)
                && let Some(m) = method.autoref
                && method.derefs == 0
                && self.in_static_mut(receiver)
            {
                self.static_mut_ref(call, m == Mutability::Mut);
            }
        }
        let mut deferred_pats = false;
        if self.diagnostics.is_empty() && !self.tainted {
            // Patterns that name constants are checked once their values
            // are known, which needs MIR.
            if self.const_pats.is_empty() {
                let found = crate::pats::check_body(
                    self.items,
                    self.module,
                    self.sigs,
                    self.body,
                    self.source_map,
                    &pat_types,
                    &self.resolved_patterns,
                    &self.pat_derefs,
                    &self.expr_types,
                    &self.field_derefs,
                    &ArenaMap::new(),
                    &self.mode_errors,
                );
                self.diagnostics.extend(found);
            } else {
                deferred_pats = true;
                let modes = self.mode_errors.iter();
                let found = modes.map(|&(range, message)| Diagnostic::new(range, message));
                self.diagnostics.extend(found);
            }
        }
        let closures = self.resolved_closures(&mut reported);
        let mut reified = ArenaMap::new();
        let reifications = std::mem::take(&mut self.reified);
        for (expr, &ty) in reifications.iter() {
            reified.insert(expr, self.resolve(ty, &mut reported));
        }
        let deferred_auto_traits = self.resolved_auto_traits(&mut reported);
        InferenceResult {
            deferred_auto_traits,
            never_coercions,
            closures,
            expr_types: self.expr_types,
            binding_types: self.binding_types,
            field_indices: self.field_indices,
            associated_variants: self.associated_variants,
            resolved_patterns: self.resolved_patterns,
            offsets: self.offsets,
            field_derefs: self.field_derefs,
            unsized_indices: self.unsized_indices,
            methods: self.methods,
            reborrows: self.reborrows,
            deref_coercions: self.deref_coercions,
            overloaded_derefs,
            coercion_derefs,
            reified,
            calls,
            call_regions,
            const_arg_regions,
            expr_regions,
            overloads,
            consts,
            compared_refs: self.compared_refs,
            try_conversions,
            pat_types,
            let_regions,
            closure_context_regions,
            pat_derefs: self.pat_derefs,
            pat_refs: self.pat_refs,
            deferred_pats,
            unsizes,
            missing_lens: self.lens.missing.into_inner(),
            opaques,
            new_arg_tys: self.lens.new_arg_tys.into_inner(),
            const_params: self.const_param_uses,
            diagnostics: self.diagnostics,
            warnings: self.warnings,
            used_lints: self.lens.used_lints.get(),
        }
    }

    /// Makes `!` of what nothing constrains: hidden types, then what `?`
    /// gives, `try_outputs`, then what only diverging expressions flow into.
    fn apply_fallbacks(&mut self, try_outputs: Vec<Ty>) {
        // As in rustc, a hidden type nothing decides (the function only
        // calls itself) is `!`.
        for v in self.own_opaques.clone() {
            if let TyKind::Infer(var) = self.shallow(v).kind()
                && self.general_var(var)
            {
                self.set_var(var, VarValue::Known(Ty::NEVER));
            }
        }
        // Resolve unconstrained outputs fed only by divergence before trait
        // obligations ask whether their fallback type implements a bound.
        // `?` supplies a diverging break arm in every edition.
        for output in try_outputs {
            if let TyKind::Infer(var) = self.shallow(output).kind()
                && self.general_var(var)
            {
                self.set_var(var, VarValue::Known(Ty::NEVER));
            }
        }
        let match_outputs = std::mem::take(&mut self.diverging_match_outputs);
        if match_outputs
            .iter()
            .any(|&ty| matches!(self.shallow(ty).kind(), TyKind::Infer(_)))
        {
            // A later use or associated output may still constrain the
            // common type of a match. Keep its fallback until inference
            // has finished with those uses.
            self.select_obligations();
            for output in match_outputs {
                self.mark_diverging_result(output);
            }
        }
        for index in 0..self.vars.len() {
            if matches!(
                self.vars[index].0,
                VarValue::Unknown {
                    int: false,
                    float: false,
                    diverging: true,
                }
            ) {
                self.set_var(InferVar(index as u32), VarValue::Known(Ty::NEVER));
            }
        }
    }

    /// Makes the coercions that waited for obligations to be selected: of
    /// borrowed opaque values, and of casts that are coercions.
    fn coerce_deferred(&mut self, reported: &mut FxHashSet<InferVar>) {
        let deferred = std::mem::take(&mut self.deferred);
        for check in deferred {
            if let Deferred::OpaqueBorrow {
                expr,
                actual,
                expected,
                source,
            } = check
            {
                // Numeric hidden types may still need their usual fallback.
                let source = self.shallow(source);
                let source = if matches!(source.kind(), TyKind::Infer(_)) {
                    self.resolve(source, reported)
                } else {
                    source
                };
                if source != Ty::ERROR {
                    self.coerce(actual, expected, expr);
                }
                continue;
            }
            if let Deferred::Cast { expr, from, to } = check
                && let Expr::Cast { expr: operand, .. } = self.body.exprs[expr]
            {
                self.infer_reference_to_raw_cast(operand, from, to, true);
                match (self.shallow(from).kind(), self.shallow(to).kind()) {
                    (TyKind::RawPtr(_, source), TyKind::RawPtr(_, target))
                        if matches!(self.shallow(source).kind(), TyKind::Infer(_))
                            && !matches!(self.shallow(target).kind(), TyKind::Infer(_)) =>
                    {
                        self.unify(source, target);
                    }
                    (TyKind::FnDef(_) | TyKind::FnPtr(_), TyKind::FnPtr(_)) => {
                        self.coerce(from, to, operand);
                        continue;
                    }
                    (_, target)
                        if (matches!(target, TyKind::Ref(..))
                            || self.owned_pointer_cast(from, to))
                            && self.can_coerce(from, to, operand) =>
                    {
                        self.coerce(from, to, operand);
                        continue;
                    }
                    _ => {}
                }
            }
            self.deferred.push(check);
        }
    }

    fn resolve_deferred_casts(&mut self, reported: &mut FxHashSet<InferVar>) {
        // Expected types and trait selection get first choice of a cast's
        // target. An otherwise unconstrained raw pointee keeps the source
        // pointee, including through intermediate casts in a cast chain.
        for check in self.deferred.clone() {
            if let Deferred::Cast { from, to, .. } = check
                && let (TyKind::RawPtr(_, source), TyKind::RawPtr(_, target)) =
                    (self.shallow(from).kind(), self.shallow(to).kind())
                && matches!(self.shallow(target).kind(), TyKind::Infer(_))
            {
                self.unify(source, target);
            }
        }
        // Once the surrounding expression fixes an inferred cast target,
        // record any object coercion or shared reborrow in the operand's
        // adjustments so MIR checks the resulting borrow or unsizing.
        let deferred = std::mem::take(&mut self.deferred);
        let mut late_coercion = false;
        for check in deferred {
            if let Deferred::Cast { expr, from, to } = check {
                let from = self.resolve(from, reported);
                let to = self.resolve(to, reported);
                let object_pointer = |ty: Ty| matches!(ty.kind(), TyKind::Ref(_, object) | TyKind::RawPtr(_, object) if object.is_dyn());
                if let Expr::Cast { expr: operand, .. } = self.body.exprs[expr] {
                    let shared_reborrow = matches!(
                        (from.kind(), to.kind()),
                        (TyKind::Ref(Mutability::Mut, a), TyKind::Ref(Mutability::Not, b)) if a == b
                    );
                    if (shared_reborrow
                        || object_pointer(from) && object_pointer(to)
                        || self.owned_pointer_cast(from, to))
                        && self.can_coerce(from, to, operand)
                    {
                        self.coerce(from, to, operand);
                        late_coercion = true;
                        continue;
                    }
                    let from = self.function_address_operand(expr, operand, from, to);
                    self.deferred.push(Deferred::Cast { expr, from, to });
                    continue;
                }
            }
            self.deferred.push(check);
        }
        // The selected pointer target can introduce more object bounds.
        if late_coercion && self.has_pending_obligations() {
            self.finish_obligations(reported);
        }
    }

    /// The lifetimes, which `Ty` does not have, of the generic arguments
    /// written at each of `calls`: per argument where the function is called
    /// or reified at once, else as one row for the function item's value.
    #[expect(clippy::type_complexity)]
    fn call_region_tables(
        &mut self,
        calls: &ArenaMap<Expr, Instance>,
    ) -> (ArenaMap<Expr, TypeArgRegions>, Vec<(ExprId, Box<[Region]>)>) {
        let mut direct = FxHashSet::default();
        for (expr, data) in self.body.exprs.iter() {
            match data {
                Expr::Call { callee, .. } => {
                    direct.insert(*callee);
                }
                Expr::MethodCall { .. } => {
                    direct.insert(expr);
                }
                _ => {}
            }
        }
        let mut call_regions = ArenaMap::new();
        let mut item_value_regions = Vec::new();
        for (expr, instance) in calls.iter() {
            let tables = self.written_call_regions(expr, instance, direct.contains(&expr));
            if tables.is_empty() {
                continue;
            }
            // Immediate reification keeps these rows on its pointer temporary.
            // Immediate calls and reifications consume their written
            // arguments directly. Stored items keep them with the value.
            if direct.contains(&expr) || self.reified.get(expr).is_some() {
                call_regions.insert(expr, tables);
            } else if let Some(row) = self.function_item_regions(expr, instance, tables) {
                item_value_regions.push((expr, row));
            }
        }
        (call_regions, item_value_regions)
    }

    /// The lifetimes of the generic arguments written at `expr`, which names
    /// the function of `instance`. `is_direct` if it calls it.
    fn written_call_regions(
        &mut self,
        expr: ExprId,
        instance: &Instance,
        is_direct: bool,
    ) -> TypeArgRegions {
        let written = self
            .body
            .generic_args
            .get(expr)
            .and_then(|g| g.item.as_ref());
        let count = self.items.functions[instance.function].generics.len();
        let offset = instance.args.len().saturating_sub(count);
        let mut written_types: Vec<_> = written
            .into_iter()
            .flat_map(|w| w.types.iter().enumerate())
            .map(|(i, &ty)| ((offset + i) as u32, ty, false))
            .collect();
        // `S::<'a>::f` for an inherent `f`: the written type is the
        // `impl` block's self type, instantiated with the call's
        // arguments.
        let mut impl_self = None;
        if let Expr::Path(Res::Assoc {
            ty: Some(written), ..
        }) = self.body.exprs[expr]
        {
            let owner = self.items.functions[instance.function].owner;
            if matches!(owner, Some(flux_hir::Owner::Trait(_))) {
                written_types.push((0, written, true));
            } else if let Some(imp) = owner.and_then(flux_hir::Owner::as_impl)
                && matches!(self.body.types[written], flux_hir::TypeRef::Path(_))
            {
                impl_self = Some((imp, written));
            } else {
                let mut lifetimes = Vec::new();
                crate::regions::lifetimes_in(&self.body.types[written], &mut lifetimes);
                if let Some(lifetime) = lifetimes.iter().find(|l| !l.is_anonymous()) {
                    self.error(
                        lifetime.range,
                        "named lifetimes in inherent reference paths are not supported yet",
                    );
                }
            }
        }
        let mut tables = Vec::new();
        if let Some(written) = written.filter(|written| !written.lifetimes.is_empty())
            && is_direct
            && let Some(slots) =
                crate::regions::named_call_lifetimes(self.items, self.sigs, instance.function)
        {
            let want = slots.len();
            if written.lifetimes.len() != want {
                self.error(
                    written.segment,
                    format!(
                        "function takes {want} lifetime arguments but {} were supplied",
                        written.lifetimes.len()
                    ),
                );
            } else {
                let mut walker = self.body_walker();
                let row = written
                    .lifetimes
                    .iter()
                    .map(|&lifetime| walker.named(lifetime))
                    .collect();
                self.report_walker_errors(walker.errors);
                tables.push((crate::regions::FUNCTION_LIFETIMES_ARG, row));
            }
        }
        for (index, written, receiver) in written_types {
            let Some(&ty) = instance.args.get(index as usize) else {
                continue;
            };
            let regions = if receiver {
                self.written_associated_receiver_regions(expr, written, ty, None)
            } else {
                self.written_type_regions(written, ty)
            };
            let Some(regions) = regions else {
                continue;
            };
            if regions.iter().any(|r| *r != Region::Erased) {
                tables.push((index, regions));
            }
        }
        let segment_self = match self.body.exprs[expr] {
            Expr::Path(Res::Function(_)) => self
                .body
                .generic_args
                .get(expr)
                .and_then(|g| g.ty.as_ref())
                .zip(self.items.impl_of(instance.function)),
            _ => None,
        };
        if let Expr::Path(Res::Assoc {
            trait_: Some(t), ..
        }) = self.body.exprs[expr]
            && let Some(written) = self.body.generic_args.get(expr).and_then(|g| g.ty.as_ref())
            && self.items.functions[instance.function].owner == Some(flux_hir::Owner::Trait(t))
            && let Some(regions) = self.written_trait_lifetimes(t, written)
            && regions.iter().any(|r| *r != Region::Erased)
        {
            tables.push((crate::regions::TRAIT_LIFETIMES_ARG, regions));
        }
        if impl_self.is_some() || segment_self.is_some() {
            let imp = impl_self.map_or_else(|| segment_self.unwrap().1, |(imp, _)| imp);
            let count = self.items.impls[imp].generics.len();
            let self_ty = self
                .sigs
                .impls
                .get(imp)
                .copied()
                .unwrap_or(Ty::ERROR)
                .subst(&instance.args[..count.min(instance.args.len())]);
            let regions = match (impl_self, segment_self) {
                (Some((_, written)), _) => {
                    self.written_associated_receiver_regions(expr, written, self_ty, None)
                }
                (None, Some((written, _))) => self.written_adt_regions(written, self_ty),
                (None, None) => unreachable!("checked above"),
            };
            if let Some(regions) = regions
                && regions.iter().any(|r| *r != Region::Erased)
            {
                tables.push((crate::regions::IMPL_SELF_ARG, regions));
            }
        }
        tables
    }

    /// The lifetimes of the item `expr` names, a stored function item's
    /// value, from `tables`, those written for its arguments.
    fn function_item_regions(
        &mut self,
        expr: ExprId,
        instance: &Instance,
        tables: TypeArgRegions,
    ) -> Option<Box<[Region]>> {
        use crate::regions::{IMPL_SELF_ARG, TRAIT_LIFETIMES_ARG, slots};
        let stored = self.expr_types.get(expr).copied();
        let Some((ty, def)) = stored.and_then(|ty| match ty.kind() {
            TyKind::FnDef(def) if slots(self.items, ty) != 0 => Some((ty, def)),
            _ => None,
        }) else {
            // A discarded transmute item asserts that the two layouts
            // have equal size. It cannot escape or use erased lifetimes.
            let assert_size = self.items.functions[instance.function].intrinsic
                == Some(flux_hir::Intrinsic::Transmute)
                && self.body.exprs.values().any(|body| {
                    let Expr::Block { stmts, .. } = body else {
                        return false;
                    };
                    self.body.lists[*stmts].iter().any(|stmt| {
                        matches!(stmt,
                        Stmt::Let { pat, ty: None, init: Some(init), else_branch: None }
                        if *init == expr && matches!(self.body.pats[*pat], Pat::Wild))
                    })
                });
            if !assert_size {
                self.error(
                    self.range(expr),
                    "lifetimes in function item values are not supported yet",
                );
            }
            return None;
        };
        let owner = def.owner_lifetimes as usize;
        let mut row = vec![Region::Erased; slots(self.items, ty)];
        for (index, written) in tables {
            if index == IMPL_SELF_ARG {
                if self
                    .function_item_self_regions(def, &written, &mut row)
                    .is_none()
                {
                    self.error(
                        self.range(expr),
                        "unrepresented function item self type lifetimes",
                    );
                }
                continue;
            }
            let span = if index == TRAIT_LIFETIMES_ARG {
                Some(0..owner)
            } else {
                def.args.get(index as usize).map(|&arg| {
                    let start = def.fixed_region_count()
                        + def.args[..index as usize]
                            .iter()
                            .map(|&t| slots(self.items, t))
                            .sum::<usize>();
                    start..start + slots(self.items, arg)
                })
            };
            match span.filter(|span| span.len() == written.len()) {
                Some(span) => row[span].copy_from_slice(&written),
                None => self.error(
                    self.range(expr),
                    "unrepresented function item lifetime arguments",
                ),
            }
        }
        Some(row.into_boxed_slice())
    }

    /// The lifetimes written in `let` and closure parameter annotations,
    /// and for each parameter of a closure without an expected signature,
    /// which of its lifetimes are left to its context.
    #[expect(clippy::type_complexity)]
    fn let_annotation_regions(
        &mut self,
        reported: &mut FxHashSet<InferVar>,
    ) -> (
        ArenaMap<Pat, (Ty, Box<[Region]>)>,
        ArenaMap<Pat, Box<[u32]>>,
    ) {
        // Walk after inference so placeholders and substituted aliases have the
        // same slot layout as the locals MIR will build.
        let annotations = std::mem::take(&mut self.let_annotations);
        let mut let_regions = ArenaMap::new();
        let closure_params: rustc_hash::FxHashSet<_> = self
            .closure_infos
            .iter()
            .filter(|(_, info)| !info.hinted)
            .flat_map(|(&expr, _)| match &self.body.exprs[expr] {
                Expr::Closure { params, .. } => &self.body.lists[*params],
                _ => &[],
            })
            .copied()
            .collect();
        let mut closure_context_regions = ArenaMap::new();
        for (pat, &(written, ty)) in annotations.iter() {
            let ty = self.resolve(ty, reported);
            let module = self
                .type_modules
                .get(written)
                .copied()
                .unwrap_or(self.module);
            let inferred = self.inferred_body_alias(written);
            let mut walker = self.body_walker();
            if (ty.has_aliases() || inferred.is_some())
                && let Some(f) = self.owner_fn
            {
                // The annotation can be inside a block with its own imports.
                // Resolve owner bounds in the function's declaration scope.
                let function = &self.items.functions[f];
                walker.module = function.loc.module;
                for generics in self
                    .items
                    .owner_generics(function.owner)
                    .into_iter()
                    .chain([&function.generics])
                {
                    walker.add_projection_bounds(generics);
                }
            }
            walker.module = module;
            walker.inferred_root_alias = inferred;
            walker.infer_unknown_owners = false;
            if closure_params.contains(&pat) {
                // The borrow in `&mut _` has a written elision, while all
                // of the pointee's own regions are left to type inference.
                let mut probe = walker.clone();
                let first_elided = (probe.names.len() + probe.fresh.len()) as u32;
                probe.elided = crate::regions::Elided::Fresh;
                let row = probe.regions(&self.body.types[written], ty);
                let context = row
                    .iter()
                    .enumerate()
                    .filter_map(|(index, region)| {
                        (!matches!(region, Region::Param(n) if *n >= first_elided))
                            .then_some(index as u32)
                    })
                    .collect();
                closure_context_regions.insert(pat, context);
            }
            let regions = walker.regions(&self.body.types[written], ty);
            for (range, message) in walker.errors {
                // Normalization may reveal a selected projection only after
                // inference. Preserve its lifetime and membership errors too.
                if !self
                    .diagnostics
                    .iter()
                    .any(|d| d.range == range && d.message == message)
                {
                    self.error(range, message);
                }
            }
            if regions
                .iter()
                .any(|r| matches!(r, Region::Static | Region::Param(_)))
            {
                let_regions.insert(pat, (ty, regions));
            }
        }
        (let_regions, closure_context_regions)
    }

    fn resolved_closures(
        &mut self,
        reported: &mut FxHashSet<InferVar>,
    ) -> ArenaMap<Expr, ClosureInfo> {
        let infos = std::mem::take(&mut self.closure_infos);
        let mut closures = ArenaMap::new();
        for (expr, info) in infos {
            let ty = self.resolve(info.ty, reported);
            let captures = info
                .captures
                .iter()
                .map(|c| Capture {
                    ty: self.resolve(c.ty, reported),
                    ..c.clone()
                })
                .collect();
            let return_regions = match (&self.body.exprs[expr], ty.kind()) {
                (
                    Expr::Closure {
                        ret: Some(written), ..
                    },
                    TyKind::Closure(_, args),
                ) => {
                    let ret = crate::ClosureArgs::split(args).ret();
                    self.written_type_regions(*written, ret)
                        .filter(|row| row.iter().any(|region| *region != Region::Erased))
                        .map(|row| {
                            let range = self
                                .source_map
                                .types
                                .get(*written)
                                .copied()
                                .unwrap_or_default();
                            (row, range)
                        })
                }
                _ => None,
            };
            closures.insert(
                expr,
                ClosureInfo {
                    ty,
                    kind: info.kind,
                    captures,
                    return_regions,
                    hinted: info.hinted,
                },
            );
        }
        closures
    }

    fn resolved_auto_traits(
        &mut self,
        reported: &mut FxHashSet<InferVar>,
    ) -> Vec<DeferredAutoTrait> {
        let mut deferred_auto_traits = Vec::new();
        let pending = std::mem::take(&mut self.deferred_auto_traits);
        if !pending.is_empty() {
            let caller_bounds: Box<[_]> = self
                .param_env
                .clone()
                .into_iter()
                .map(|p| self.resolve_auto_trait_predicate(p, reported))
                .collect();
            let caller_projections = self.caller_projections.clone();
            let caller_projections: Box<[_]> = caller_projections
                .iter()
                .map(|p| crate::Projection {
                    alias: p.alias.map_args(|ty| self.resolve(ty, reported)),
                    ty: self.resolve(p.ty, reported),
                })
                .collect();
            for goal in pending {
                deferred_auto_traits.push(DeferredAutoTrait {
                    predicate: self.resolve_auto_trait_predicate(goal.pred, reported),
                    root: Some(self.resolve_auto_trait_predicate(goal.root, reported)),
                    range: goal.range,
                    caller_bounds: caller_bounds.clone(),
                    caller_projections: caller_projections.clone(),
                    unsized_params: self.unsized_params.clone().into_boxed_slice(),
                });
            }
        }
        deferred_auto_traits
    }
}
