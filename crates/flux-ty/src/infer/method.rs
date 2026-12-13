//! Method call probing, autoderef resolution, and method checking.

use super::*;

impl Ctx<'_> {
    /// "no associated function or constant named `name` found for struct
    /// `S` in the current scope", and for an enum, whose variants are
    /// looked for too, "no variant, associated function, or constant".
    pub(super) fn not_found(&mut self, target: Option<Ty>, name: Symbol) -> String {
        let is_enum = target.is_some_and(|t| {
            matches!(self.shallow(t).kind(), TyKind::Adt(adt, _) if self.sigs.is_enum(adt.strukt))
        });
        let what = target.map_or("this type".to_owned(), |t| self.describe_kind(t));
        let items = if is_enum {
            "variant, associated function, or constant"
        } else {
            "associated function or constant"
        };
        format!("no {items} named `{name}` found for {what} in the current scope")
    }

    /// Reports the fields of struct `name` that are private here, in one
    /// error, as rustc does.
    pub(super) fn private_fields(&mut self, name: Symbol, private: &[(Symbol, TextRange)]) {
        let Some(&(_, range)) = private.first() else {
            return;
        };
        let names: Vec<Symbol> = private.iter().map(|&(n, _)| n).collect();
        let message = match names.as_slice() {
            [one] => format!("field `{one}` of struct `{name}` is private"),
            _ => format!("{} of struct `{name}` are private", list_fields(&names)),
        };
        self.error(range, message);
    }

    /// `receiver.method(args)`
    pub(super) fn infer_method_call(
        &mut self,
        id: ExprId,
        receiver: ExprId,
        method: Symbol,
        args: &[ExprId],
    ) -> Ty {
        let ty = self.probe_method_call(id, receiver, method, args);
        // The arguments not inferred with the method's signature, which
        // was not found.
        for &arg in args {
            if self.expr_types.get(arg).is_none() {
                self.infer_expr(arg);
            }
        }
        ty
    }

    pub(super) fn probe_method_call(
        &mut self,
        id: ExprId,
        receiver: ExprId,
        method: Symbol,
        args: &[ExprId],
    ) -> Ty {
        // The arguments wait for the method's signature, which says
        // what each should be.
        let receiver_ty = self.infer_expr(receiver);
        let mut receiver_ty = self.shallow(receiver_ty);
        if let TyKind::Infer(var) = receiver_ty.kind() {
            if self.general_var(var) {
                // A pattern can fix the iterator's item shape before its
                // associated equality fixes the method receiver.
                self.select_obligations();
            } else if (0..self.projections.len())
                .any(|index| self.shallow(self.projections[index].var) == receiver_ty)
            {
                self.select_projections();
            }
            receiver_ty = self.shallow(receiver_ty);
        }
        if receiver_ty == Ty::ERROR {
            return Ty::ERROR;
        }
        let name_range = self
            .source_map
            .expr_fields
            .get(id)
            .and_then(|names| names.first())
            .copied()
            .unwrap_or_else(|| self.range(id));
        // Each type the receiver dereferences to, outermost first, as
        // rustc probes: methods whose `self` is that type, then a
        // reference to it; at each, its inherent methods before those of
        // traits.
        let mut base = receiver_ty;
        let mut derefs = 0;
        let mut steps: Vec<OverloadedDeref> = Vec::new();
        let receiver_range = self.range(receiver);
        // The autoderef chain probed for this call; only queried for unmet
        // trait bounds if method resolution fails.
        let mut probed: Vec<Ty> = Vec::new();
        let mut fallback = None;
        let mut private_method = false;
        let items = self.items;
        // What a type has is the same whatever borrows it.
        let mut traits = items
            .trait_fns
            .contains_key(&method)
            .then(TraitMethods::default);
        let inherent = |ty: Ty| {
            impl_target(items, ty)
                .and_then(|t| items.assoc.get(&(t, method)))
                .map_or(&[][..], |v| v)
        };
        loop {
            for mode in [None, Some(Mutability::Not), Some(Mutability::Mut)] {
                let mut blocked = None;
                match self.probe_method(
                    base,
                    mode,
                    method,
                    inherent(base),
                    traits.as_mut(),
                    (method.as_str() == "into_iter").then(|| self.expression_edition(id)),
                    &mut private_method,
                    &mut blocked,
                ) {
                    Ok(Some((function, trait_args, target, through))) => {
                        let (d, mode) = if through {
                            let TyKind::Ref(m, _) = base.kind() else {
                                unreachable!()
                            };
                            (derefs + 1, Some(m))
                        } else {
                            (derefs, mode)
                        };
                        self.record_overloaded_derefs(id, &steps);
                        return self.check_method(
                            id,
                            receiver,
                            function,
                            (target, d, false, mode),
                            trait_args,
                            args,
                            name_range,
                        );
                    }
                    Ok(None) => {}
                    Err(()) => {
                        self.error(name_range, "multiple applicable items in scope");
                        return Ty::ERROR;
                    }
                }
                if let Some((function, target, through)) = blocked
                    && fallback.is_none()
                {
                    let (depth, borrow) = match base.kind() {
                        TyKind::Ref(m, _) if through => (derefs + 1, Some(m)),
                        _ => (derefs, mode),
                    };
                    fallback = Some((function, (target, depth, false, borrow), steps.len()));
                }
            }
            probed.push(base);
            // Not past the recursion limit, as rustc's autoderef stops.
            match self
                .deref_step(base, receiver_range)
                .filter(|_| derefs < 128)
            {
                Some((next, overloaded)) => {
                    if overloaded {
                        steps.push(OverloadedDeref {
                            step: derefs,
                            mutability: Mutability::Not,
                            ty: base,
                            target: next,
                        });
                    }
                    base = next;
                    derefs += 1;
                }
                None => break,
            }
        }
        // Past the last dereference, an array unsizes to a slice, which
        // only a reference may take (rustc's probe's final step).
        if let TyKind::Array(elem, _) = base.kind() {
            let slice = Ty::new(TyKind::Slice(elem));
            for mode in [Mutability::Not, Mutability::Mut] {
                let mut blocked = None;
                match self.probe_method(
                    slice,
                    Some(mode),
                    method,
                    inherent(slice),
                    traits.as_mut(),
                    None,
                    &mut private_method,
                    &mut blocked,
                ) {
                    Ok(Some((function, trait_args, target, _))) => {
                        self.record_overloaded_derefs(id, &steps);
                        return self.check_method(
                            id,
                            receiver,
                            function,
                            (target, derefs, true, Some(mode)),
                            trait_args,
                            args,
                            name_range,
                        );
                    }
                    Ok(None) => {}
                    Err(()) => {
                        self.error(name_range, "multiple applicable items in scope");
                        return Ty::ERROR;
                    }
                }
                if let Some((function, target, _)) = blocked
                    && fallback.is_none()
                {
                    fallback = Some((function, (target, derefs, true, Some(mode)), steps.len()));
                }
            }
            probed.push(slice);
        }
        // Check the rejected candidate with the call's full inference context
        // if probing found no alternative receiver. That check can resolve
        // projections using the arguments or report the unsatisfied bound.
        if let Some((function, adjustment, depth)) = fallback {
            self.record_overloaded_derefs(id, &steps[..depth]);
            return self.check_method(id, receiver, function, adjustment, None, args, name_range);
        }
        // A type made of an error was reported where the error is.
        if receiver_ty.has_error() {
            return Ty::ERROR;
        }
        if private_method {
            self.error(name_range, format!("method `{method}` is private"));
            return Ty::ERROR;
        }
        let unmet = probed.into_iter().find(|&candidate| {
            self.exists_unmet(candidate, method, true)
                || self.exists_unmet_for_ref(candidate, method)
        });
        // A receiver whose type is not known after other errors is not
        // reported, as below.
        if let Some(ty) = unmet
            && matches!(self.shallow(ty).kind(), TyKind::Infer(_))
            && self.tainted()
        {
            return Ty::ERROR;
        }
        if let Some(ty) = unmet {
            let what = self.describe_kind(ty);
            self.error(
                name_range,
                format!(
                    "the method `{method}` exists for {what}, but its trait bounds were not satisfied"
                ),
            );
            return Ty::ERROR;
        }
        // A method some trait has is missing, as rustc would say;
        // flux's `core` has only some of the primitive types' methods.
        let in_some_trait = self.items.trait_fns.get(&method).is_some_and(|traits| {
            traits.iter().any(|&t| {
                self.items.traits[t]
                    .function(self.items, method)
                    .is_some_and(|f| self.items.functions[f].has_self)
            })
        });
        let other = matches!(base.kind(), TyKind::Tuple(_) | TyKind::RawPtr(..));
        if in_some_trait && (other || impl_target(self.items, base).is_some())
            || base.has_params()
            || matches!(base.kind(), TyKind::Opaque(_) | TyKind::Dynamic(_))
        {
            let what = match base.kind() {
                TyKind::Adt(adt, _)
                    if receiver_ty == base && self.other_instance_has(base, method) =>
                {
                    let data = &self.items.structs[adt.strukt];
                    let kind = if data.is_enum() { "enum" } else { "struct" };
                    format!("{kind} `{}{}`", adt.name, data.generics)
                }
                _ => self.describe_kind(receiver_ty),
            };
            self.error(
                name_range,
                format!("no method named `{method}` found for {what} in the current scope"),
            );
            return Ty::ERROR;
        }
        if let Some(target) = impl_target(self.items, base) {
            if matches!(target, flux_hir::ImplTarget::Primitive(_)) {
                let what = self.describe(receiver_ty);
                self.error(
                    name_range,
                    format!("the method `{method}` on `{what}` is not supported yet"),
                );
                return Ty::ERROR;
            }
            let what = self.describe_kind(receiver_ty);
            self.error(
                name_range,
                format!("no method named `{method}` found for {what} in the current scope"),
            );
            return Ty::ERROR;
        }
        // A receiver whose type is not known, after other errors (whose
        // types are errors), is not reported, as rustc reports what needs
        // annotations only in bodies without errors.
        if matches!(self.shallow(base).kind(), TyKind::Infer(_)) && self.tainted() {
            return Ty::ERROR;
        }
        let ty = self.describe(receiver_ty);
        let message = match receiver_ty.kind() {
            TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Bool
            | TyKind::Tuple(_)
            | TyKind::RawPtr(..) => {
                format!("methods on `{ty}` are not supported yet")
            }
            _ => format!("the method `{method}` on `{ty}` is not supported yet"),
        };
        self.error(name_range, message);
        Ty::ERROR
    }

    /// [`Self::trait_items`] of `ty`, kept in `known`.
    pub(super) fn trait_methods<'m>(
        &mut self,
        ty: Ty,
        name: Symbol,
        known: &'m mut TraitMethods,
    ) -> &'m [(FunctionId, Option<crate::TraitRef>)] {
        known
            .entry(ty)
            .or_insert_with(|| self.trait_items(ty, name, true))
    }

    /// The method at receiver candidate `ty`, borrowed as `mode` says:
    /// inherent, else of a trait (with the trait's generic arguments if
    /// a bound gives them). The final flag requests a pointee reborrow
    /// when the candidate itself is a reference. `Err` if several (E0034).
    #[allow(clippy::type_complexity)]
    #[expect(
        clippy::too_many_arguments,
        reason = "method probing shares receiver adjustments and rejected-candidate diagnostics"
    )]
    pub(super) fn probe_method(
        &mut self,
        ty: Ty,
        mode: Option<Mutability>,
        name: Symbol,
        inherent: &[flux_hir::AssocItem],
        mut traits: Option<&mut TraitMethods>,
        into_iter_edition: Option<flux_syntax::Edition>,
        private_seen: &mut bool,
        blocked: &mut Option<(FunctionId, Ty, bool)>,
    ) -> Result<Option<(FunctionId, Option<crate::GenericArgs>, Ty, bool)>, ()> {
        let (items, sigs) = (self.items, self.sigs);
        // A candidate is the actual receiver type, not just impl Self:
        // `self` on `&T` and `&self` on `T` compete at the same step.
        // Keep impl Self separate from the receiver adjustment: a
        // method on the pointee reborrows rather than moving it.
        let through = match (mode, ty.kind()) {
            (None, TyKind::Ref(m, pointee)) => Some((self.shallow(pointee), Some(m), true)),
            _ => None,
        };
        let candidates = [Some((ty, mode, false)), through];
        let mut inherent_found = None;
        for (target, mode, through) in candidates.into_iter().flatten() {
            let inherent = if through {
                impl_target(items, target)
                    .and_then(|t| items.assoc.get(&(t, name)))
                    .map_or(&[][..], |v| v)
            } else {
                inherent
            };
            let functions = inherent.iter().filter_map(|&item| match item {
                flux_hir::AssocItem::Function(f)
                    if items.functions[f].has_self
                        && self_mode(sigs, f) == mode
                        && !wrapped_self(items, sigs, f) =>
                {
                    Some(f)
                }
                _ => None,
            });
            let (functions, hidden): (Vec<_>, Vec<_>) =
                functions.partition(|&f| items.is_visible(items.functions[f].loc.vis, self.module));
            *private_seen |= self.select(hidden.into_iter(), Some(target)).is_ok();
            match self.select(functions.into_iter(), Some(target)) {
                Ok(function) => {
                    if inherent_found.is_some() {
                        return Err(());
                    }
                    inherent_found = Some((function, None, target, through));
                }
                Err(2..) => return Err(()),
                Err(_) => {}
            }
        }
        if let Some((function, _, target, through)) = inherent_found {
            if self.inherent_bounds_possible(function, target) {
                return Ok(inherent_found);
            }
            // An unavailable inherent method must not prevent a trait method
            // at a later receiver adjustment from being selected.
            blocked.get_or_insert((function, target, through));
        }
        // A receiver that wraps Self in pointers (`self: Box<Self>`,
        // `self: &Arc<Self>`) belongs to the wrapped type's impl, while
        // the argument is this candidate, borrowed as `mode` says.
        let mut outer = match mode {
            None => ty,
            Some(m) => Ty::new(TyKind::Ref(m, ty)),
        };
        let mut shape = Vec::new();
        while let Some((wrap, inner)) = flux_solve::receiver_wrap(items, outer) {
            shape.push(wrap);
            let pointee = self.shallow(inner);
            outer = pointee;
            if !flux_solve::is_wrapped_receiver(&shape) {
                continue;
            }
            let wrapped = |f: FunctionId| {
                items.functions[f].has_self
                    && receiver_shape(items, sigs, f).as_deref() == Some(&shape[..])
            };
            let functions = impl_target(items, pointee)
                .and_then(|target| items.assoc.get(&(target, name)))
                .into_iter()
                .flatten()
                .filter_map(|&item| match item {
                    flux_hir::AssocItem::Function(f) if wrapped(f) => Some(f),
                    _ => None,
                })
                .collect::<Vec<_>>();
            let (functions, hidden): (Vec<_>, Vec<_>) = functions
                .into_iter()
                .partition(|&f| items.is_visible(items.functions[f].loc.vis, self.module));
            *private_seen |= self.select(hidden.into_iter(), Some(pointee)).is_ok();
            match self.select(functions.into_iter(), Some(pointee)) {
                Ok(function) if self.inherent_bounds_possible(function, pointee) => {
                    return Ok(Some((function, None, pointee, false)));
                }
                Ok(function) => {
                    blocked.get_or_insert((function, pointee, false));
                }
                Err(2..) => return Err(()),
                Err(_) => {}
            }
            if let Some(traits) = &mut traits {
                let functions: Vec<_> = self
                    .trait_methods(pointee, name, traits)
                    .iter()
                    .copied()
                    .filter(|&(f, _)| wrapped(f))
                    .collect();
                match functions.as_slice() {
                    [(f, args)] => {
                        return Ok(Some((*f, args.map(|args| args.args), pointee, false)));
                    }
                    [] => {}
                    _ => return Err(()),
                }
            }
        }
        let Some(traits) = traits else {
            return Ok(None);
        };
        let mut found = Vec::new();
        for (target, mode, through) in candidates.into_iter().flatten() {
            found.extend(
                self.trait_methods(target, name, traits)
                    .iter()
                    .copied()
                    .filter(|&(f, _)| self_mode(sigs, f) == mode && !wrapped_self(items, sigs, f))
                    .map(|(f, t)| (f, t, target, through)),
            );
            // An autoref also admits a by-value method whose Self is
            // the borrowed type; it borrows the original place.
            if let Some(m) = mode
                && !through
            {
                let borrowed = Ty::new(TyKind::Ref(m, target));
                found.extend(
                    self.trait_methods(borrowed, name, traits)
                        .iter()
                        .copied()
                        .filter(|&(f, _)| {
                            self_mode(sigs, f).is_none() && !wrapped_self(items, sigs, f)
                        })
                        .map(|(f, t)| (f, t, borrowed, false)),
                );
            }
        }
        if let Some(edition) = into_iter_edition {
            found.retain(|&(function, _, target, _)| {
                let skip_owned = match target.kind() {
                    TyKind::Array(..) => matches!(
                        edition,
                        flux_syntax::Edition::E2015 | flux_syntax::Edition::E2018
                    ),
                    _ => {
                        edition != flux_syntax::Edition::E2024
                            && flux_solve::box_pointee(target)
                                .is_some_and(|ty| matches!(ty.kind(), TyKind::Slice(_)))
                    }
                };
                if !skip_owned {
                    return true;
                }
                let owner = match items.functions[function].owner {
                    Some(flux_hir::Owner::Trait(trait_)) => Some(trait_),
                    Some(flux_hir::Owner::Impl(imp)) => sigs.impl_traits.get(imp).map(|t| t.trait_),
                    None => None,
                };
                !owner.is_some_and(|trait_| {
                    items.traits[trait_]
                        .lang
                        .is_some_and(|name| name.as_str() == "IntoIterator")
                })
            });
        }
        // Caller bounds on a type parameter and the principal/supertrait
        // members of an object precede unrelated in-scope extension traits.
        // Keep every preferred method so genuine ambiguity remains an error.
        let mut preferred = |&(_, t, target, _): &(_, Option<crate::TraitRef>, Ty, bool)| {
            t.is_some_and(|bound| match self.shallow(target).kind() {
                TyKind::Param(_) => true,
                TyKind::Dynamic(object) => {
                    flux_solve::objects::supertraits_of(items, object.trait_)
                        .contains(&bound.trait_)
                }
                _ => false,
            })
        };
        if found.iter().any(&mut preferred) {
            found.retain(preferred);
        }
        match found.as_slice() {
            [] => Ok(None),
            [(function, trait_ref, target, through)] => Ok(Some((
                *function,
                trait_ref.map(|t| t.args),
                *target,
                *through,
            ))),
            _ => Err(()),
        }
    }

    /// A call of `function` with `base` as Self. The receiver adjustment
    /// is separate: borrowing may produce Self itself, or a reference to it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn check_method(
        &mut self,
        id: ExprId,
        receiver: ExprId,
        function: FunctionId,
        (base, derefs, unsize, autoref): (Ty, u32, bool, Option<Mutability>),
        trait_args: Option<&[Ty]>,
        args: &[ExprId],
        name_range: TextRange,
    ) -> Ty {
        let data = &self.items.functions[function];
        if flux_solve::traits::is_destructor(self.items, function) {
            self.error(name_range, "explicit use of destructor method");
        }
        // A trait object has its trait's methods but those that need
        // `Self: Sized`, and cannot be moved into one taking `self`.
        if let TyKind::Dynamic(d) = self.shallow(base).kind()
            && matches!(data.owner, Some(flux_hir::Owner::Trait(_)))
        {
            if !flux_solve::objects::is_dispatchable(self.items, function) {
                self.error(
                    name_range,
                    format!(
                        "the `{}` method cannot be invoked on a trait object",
                        data.name
                    ),
                );
                return Ty::ERROR;
            }
            if flux_solve::traits::self_by_value(self.items, function) {
                let object = Ty::new(TyKind::Dynamic(d));
                self.error(
                    self.range(receiver),
                    format!("cannot move a value of type `{object}`"),
                );
                return Ty::ERROR;
            }
        }
        self.check_fn_trait_method(function, name_range);
        let generic_args = self.instantiate_fn(id, function, Some(base), trait_args, name_range);
        if self.pending_const_arguments(&generic_args) {
            self.infer_args(args);
            return Ty::ERROR;
        }
        if !self.items.is_visible(data.loc.vis, self.module) {
            self.error(name_range, format!("method `{}` is private", data.name));
        }
        let mut sig = self.instance_sig(function, &generic_args);
        // Otherwise it stays the same as inference goes on.
        let projects = self.signature_projects(function, &generic_args);
        self.check_signature_privacy(&sig, id);
        if let Some(flux_hir::Owner::Trait(trait_)) = data.owner
            && matches!(self.shallow(sig.ret).kind(), TyKind::Infer(_))
            && let Some(&expected) = self.expected.get(id)
            && matches!(self.shallow(expected).kind(), TyKind::Adt(..))
            && !self.sigs.is_unsized(self.shallow(expected))
        {
            let goal =
                flux_solve::traits::trait_self_predicate(self.items, trait_).subst(&generic_args);
            // Prefer a viable impl with the expected result. If that shape
            // cannot satisfy the trait, select an impl before coercing its
            // output, as for Box<T> coerced to Box<dyn Trait>.
            if self.probe(|cx| {
                cx.unify(sig.ret, expected)
                    && cx.may_hold(goal.self_ty, trait_, Some(goal.trait_ref.args), 0)
            }) {
                self.meet_expectation(id, sig.ret, &sig.params);
            }
        }
        // The bounds first: an `impl` block they select may tell the
        // trait's generic arguments, and so the parameters' and return
        // types (`str: PartialOrd<?R>` is `str: PartialOrd<str>`, so
        // `a.partial_cmp(&b)` coerces `&&str` to `&str`).
        let site = CallSite {
            callee: name_range,
            whole: self.range(id),
            receiver: Some(receiver),
            args,
            qself: None,
            expr: id,
        };
        if !self.register_call_bounds(function, &generic_args, site, Some(base)) {
            self.select_obligations();
        }
        if projects {
            sig = self.instance_sig(function, &generic_args);
        }
        // The result context constrains generic parameters before defaults
        // such as `&[]` fix them to an array reference (`map_or`).
        self.meet_expectation(id, sig.ret, &sig.params);
        // The arguments other than closures, each coerced to its
        // parameter, as rustc checks them; closures follow, once the
        // others told what they can (`fold(0i32, |acc, x| ..)`'s `acc`).
        let of_trait = matches!(data.owner, Some(flux_hir::Owner::Trait(_)));
        for (i, &arg) in args.iter().enumerate() {
            if self.is_closure(arg) {
                continue;
            }
            let param = sig.params.get(i + 1).copied();
            let before = param
                .filter(|param| of_trait && i + 1 < args.len() && param.has_infer())
                .map(|param| self.known(param));
            if let Some(param) = param {
                self.expect(arg, param);
            }
            let ty = self.infer_expr(arg);
            if let Some(param) = param {
                self.coerce_call_argument(ty, param, arg, function, i + 1);
                // An earlier argument can select the trait impl and supply
                // the coercion target for the next argument.
                if before.is_some_and(|before| before != self.known(param)) {
                    self.select_obligations();
                }
            }
        }
        if let Some(context) = self.const_context
            && (data.const_unstable || of_trait)
        {
            self.deferred.push(Deferred::ConstUnstable {
                function,
                args: Ty::list(&generic_args),
                call: TextRange::new(name_range.start(), self.range(id).end()),
                whole: self.range(id),
                context,
            });
        } else if let Some(context) = self.const_context
            && !data.is_const
        {
            let range = TextRange::new(name_range.start(), self.range(id).end());
            self.report_non_const_call(function, range, context);
        }
        if projects {
            sig = self.instance_sig(function, &generic_args);
        }
        self.meet_expectation(id, sig.ret, &sig.params);
        // A by-value method on `&mut T` reborrows its receiver, just as
        // passing that reference to an ordinary `&mut T` parameter does.
        let (derefs, autoref) = if autoref.is_none()
            && !wrapped_self(self.items, self.sigs, function)
            && matches!(self.shallow(base).kind(), TyKind::Ref(Mutability::Mut, _))
        {
            (derefs + 1, Some(Mutability::Mut))
        } else {
            (derefs, autoref)
        };
        if autoref == Some(Mutability::Mut) {
            // As rustc's `convert_place_derefs_to_mutable` of the
            // receiver: its overloaded dereferences, and if it is used
            // as it is, the overloaded indexing in it.
            let range = self.range(receiver);
            self.make_derefs_mutable(id, range);
            // Built-in Box dereferences still own the indexed value. Only a
            // real reference boundary stops conversion to IndexMut.
            let through_ref = self.derefs_through_ref(id, receiver, derefs);
            self.mutable_place_in(receiver, false, range, through_ref);
        }
        self.methods.insert(
            id,
            Method {
                function,
                derefs,
                autoref,
                unsize,
            },
        );
        let params = &sig.params[1..];
        self.hint_closure_args(function, &generic_args, params, args, name_range);
        // What can be selected first, as rustc does before checking
        // closures: their parameters may be associated types that an
        // `impl` block's bounds decide (`Copied<I>`'s `Item`).
        if args.iter().any(|&arg| self.is_closure(arg)) {
            self.select_obligations();
        }
        for (&arg, &param) in args.iter().zip(params) {
            if self.is_closure(arg) {
                self.expect(arg, param);
                self.infer_expr(arg);
            }
        }
        self.check_arity(name_range, "method", (params.len(), args.len()), false);
        for (&arg, &param) in args.iter().zip(params) {
            if self.is_closure(arg) {
                let ty = self.expr_types.get(arg).copied().unwrap_or(Ty::ERROR);
                self.coerce(ty, param, arg);
            }
        }
        self.select_obligations();
        if self.function_needs_unsafe(function, id) && self.unsafe_depth == 0 {
            let name = self.items.function_path(&self.items.functions[function]);
            self.error(
                self.range(id),
                format!("call to unsafe function `{name}` is unsafe and requires unsafe function or block"),
            );
        }
        sig.ret
    }
}
