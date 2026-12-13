//! Inference variables, unification, opaques, expectations, and type descriptions.

use super::*;

impl Ctx<'_> {
    // Variables and unification.

    pub(super) fn new_var(&mut self, int: bool, origin: TextRange) -> Ty {
        let var = InferVar(self.vars.len() as u32);
        self.vars.push((
            VarValue::Unknown {
                int,
                float: false,
                diverging: false,
            },
            origin,
        ));
        Ty::infer(var)
    }

    /// Gives `var` value `value`, for an open probe to undo.
    pub(super) fn set_var(&mut self, var: InferVar, value: VarValue) {
        let old = std::mem::replace(&mut self.vars[var.0 as usize].0, value);
        match self.undo_floor {
            Some(floor) if (var.0 as usize) < floor => self.undo.push((var.0, old)),
            Some(_) => {}
            None => match (old, value) {
                (VarValue::Unknown { .. }, VarValue::Link(root))
                    if self.vars[root.0 as usize].0 == old =>
                {
                    self.stalled.rename(var, root)
                }
                (VarValue::Unknown { .. }, _) if old != value => self.stalled.wake(var),
                _ => {}
            },
        }
    }

    pub(super) fn float_var(&self, var: InferVar) -> bool {
        matches!(
            self.vars[var.0 as usize].0,
            VarValue::Unknown { float: true, .. }
        )
    }
    pub(super) fn accepts_var(&self, var: InferVar, ty: Ty) -> bool {
        (!self.unknown(var).0 || ty.as_int().is_some())
            && (!self.float_var(var) || ty.as_float().is_some())
    }
    pub(super) fn new_float_var(&mut self, origin: TextRange) -> Ty {
        let ty = self.new_var(false, origin);
        let TyKind::Infer(var) = ty.kind() else {
            unreachable!()
        };
        self.set_var(
            var,
            VarValue::Unknown {
                int: false,
                float: true,
                diverging: false,
            },
        );
        ty
    }

    pub(super) fn root(&mut self, var: InferVar) -> InferVar {
        match self.vars[var.0 as usize].0 {
            VarValue::Link(next) => {
                let root = self.root(next);
                self.set_var(var, VarValue::Link(root));
                root
            }
            _ => var,
        }
    }

    /// Whether `var`, unresolved, may be any type: it is not a numeric
    /// literal's.
    pub(super) fn general_var(&self, var: InferVar) -> bool {
        !self.unknown(var).0 && !self.float_var(var)
    }

    /// Whether `var`, unresolved, is an integer literal's and whether it
    /// is the type of a diverging expression. [`Self::general_var`] says
    /// whether nothing constrains it.
    pub(super) fn unknown(&self, var: InferVar) -> (bool, bool) {
        match self.vars[var.0 as usize].0 {
            VarValue::Unknown { int, diverging, .. } => (int, diverging),
            _ => unreachable!("roots of unresolved variables are unknown"),
        }
    }

    /// `ty` with a known variable at the top replaced by its value.
    pub(super) fn shallow(&mut self, ty: Ty) -> Ty {
        let TyKind::Infer(var) = ty.kind() else {
            return ty;
        };
        let root = self.root(var);
        match self.vars[root.0 as usize].0 {
            VarValue::Known(ty) => self.shallow(ty),
            _ if root == var => ty,
            _ => Ty::infer(root),
        }
    }

    /// `ty` with every known variable replaced, at any depth.
    pub(super) fn known(&mut self, ty: Ty) -> Ty {
        #[cfg(test)]
        solve::tests::resolution_step();
        let given = ty;
        let ty = self.shallow(ty);
        if !ty.has_infer() {
            return ty;
        }
        if let TyKind::FnPtr(sig) = ty.kind()
            && self.inferred_closure_pointers.contains(&ty)
        {
            let sig = sig.map(|ty| self.known(ty));
            if sig.inputs_output.iter().any(|ty| ty.has_infer()) {
                // Keep the inference identity until the binder recipe is ready.
                return ty;
            }
            return self.closure_pointer_type(sig);
        }
        if let TyKind::FnPtr(sig) = ty.kind()
            && let Some(defs) = self.inferred_item_pointers.get(&ty).cloned()
        {
            let sig = sig.map(|ty| self.known(ty));
            let args: Vec<_> = defs
                .iter()
                .map(|def| {
                    def.args
                        .iter()
                        .map(|&ty| self.known(ty))
                        .collect::<Vec<_>>()
                })
                .collect();
            if sig
                .inputs_output
                .iter()
                .chain(args.iter().flatten())
                .any(|ty| ty.has_infer())
            {
                // Keep the original identity until its region rows can be built.
                return ty;
            }
            return self.finish_inferred_item_pointer(sig, &defs, &args);
        }
        let known = ty.map_children(|t| self.known(t));
        // Kept, so that the next use does not resolve it again. Pointers
        // whose signature is being inferred are told by identity.
        if known != ty
            && let TyKind::Infer(var) = given.kind()
            && self.inferred_closure_pointers.is_empty()
            && self.inferred_item_pointers.is_empty()
        {
            let root = self.root(var);
            self.set_var(root, VarValue::Known(known));
        }
        known
    }

    /// Whether `ty` contains variable `var`.
    pub(super) fn occurs(&mut self, var: InferVar, ty: Ty) -> bool {
        let ty = self.shallow(ty);
        match ty.kind() {
            TyKind::Infer(other) => self.root(other) == self.root(var),
            _ if !ty.has_infer() => false,
            _ => ty.children().any(|t| self.occurs(var, t)),
        }
    }

    /// Takes the generic parameters whose names the block `module` declares
    /// or imports out of scope, and returns them with their positions.
    pub(super) fn hide_generics(&mut self, module: flux_hir::ModuleId) -> Vec<(usize, Symbol)> {
        let scope = &self.items.def_map.scopes[module.index()];
        let mut hidden = Vec::new();
        for (index, name) in self.generics.iter_mut().enumerate() {
            let names = match self.const_params.get(index) {
                Some(Some(_)) => &scope.values,
                _ => &scope.types,
            };
            if names.contains_key(name) {
                hidden.push((index, std::mem::replace(name, flux_intern::kw::Empty)));
            }
        }
        hidden
    }

    /// Makes the opaque types of `function`, whose body this is,
    /// variables for their hidden types, with their bounds as
    /// obligations: what the body returns must meet them.
    pub(super) fn hide_opaques(&mut self, function: FunctionId) {
        let (items, sigs) = (self.items, self.sigs);
        let decls = &items.functions[function].opaques;
        if decls.is_empty() {
            return;
        }
        let identity: Vec<Ty> = (self.generics.iter().enumerate())
            .map(|(i, &name)| Ty::param(i as u32, name))
            .collect();
        self.own_opaque_args = Ty::list(&identity);
        self.own_opaques = decls.iter().map(|d| self.new_var(false, d.range)).collect();
        let Some(opaque_sigs) = sigs.opaques.get(function) else {
            return;
        };
        for ((decl, sig), &var) in decls
            .iter()
            .zip(opaque_sigs.iter())
            .zip(&self.own_opaques.clone())
        {
            let mut args = identity.clone();
            args.push(var);
            for p in sig.predicates.iter() {
                self.register(p.subst(&args), decl.range, solve::ObligationKind::Bound);
            }
            for p in sig.projections.iter() {
                self.register_projection(p.subst(&args), decl.range);
            }
        }
    }

    /// `ty` with the body's own opaque types replaced by their hidden
    /// types' variables.
    pub(super) fn reveal_own(&self, ty: Ty) -> Ty {
        if self.own_opaques.is_empty() || !ty.has_opaques() {
            return ty;
        }
        let owner = self.owner_fn;
        ty.map_opaques(&mut |o| {
            if Some(o.function) == owner && o.args == self.own_opaque_args {
                self.own_opaques[o.index as usize]
            } else {
                Ty::opaque(o)
            }
        })
    }

    /// Once the body is inferred, the hidden types of its opaque types.
    pub(super) fn hidden_types(&mut self, reported: &mut FxHashSet<InferVar>) -> Vec<Ty> {
        let vars = self.own_opaques.clone();
        vars.into_iter()
            .map(|var| self.resolve(var, reported))
            .collect()
    }

    pub(super) fn unify(&mut self, a: Ty, b: Ty) -> bool {
        let (a, b) = (self.shallow(a), self.shallow(b));
        if a == b {
            return true;
        }
        match (a.kind(), b.kind()) {
            (TyKind::Error, _) | (_, TyKind::Error) => true,
            (TyKind::Infer(x), TyKind::Infer(y)) => {
                let ((xi, xd), (yi, yd)) = (self.unknown(x), self.unknown(y));
                let (xf, yf) = (self.float_var(x), self.float_var(y));
                if (xi || yi) && (xf || yf) {
                    return false;
                }
                self.set_var(
                    y,
                    VarValue::Unknown {
                        int: xi || yi,
                        float: xf || yf,
                        diverging: xd || yd,
                    },
                );
                self.set_var(x, VarValue::Link(y));
                true
            }
            (TyKind::Infer(var), _) => self.bind_var(var, b),
            (_, TyKind::Infer(var)) => self.bind_var(var, a),
            (TyKind::RawPtr(m, x), TyKind::RawPtr(n, y))
            | (TyKind::Ref(m, x), TyKind::Ref(n, y)) => m == n && self.unify(x, y),
            // The elements learn their type even if the lengths differ.
            (TyKind::Array(x, m), TyKind::Array(y, n)) => self.unify(x, y) && self.unify(m, n),
            (TyKind::Slice(x), TyKind::Slice(y)) => self.unify(x, y),
            (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
                // Every element is unified, even after a mismatch, so that
                // each learns what it can.
                let mut ok = xs.len() == ys.len();
                for (&x, &y) in xs.iter().zip(ys) {
                    ok &= self.unify(x, y);
                }
                ok
            }
            (TyKind::Adt(a, xs), TyKind::Adt(b, ys)) if a == b => {
                let mut ok = true;
                for (&x, &y) in xs.iter().zip(ys) {
                    ok &= self.unify(x, y);
                }
                ok
            }
            (TyKind::Closure(a, xs), TyKind::Closure(b, ys)) if a == b => {
                let mut ok = true;
                for (&x, &y) in xs.iter().zip(ys) {
                    ok &= self.unify(x, y);
                }
                ok
            }
            (TyKind::Alias(a), TyKind::Alias(b))
                if a.trait_ == b.trait_
                    && a.name == b.name
                    && a.args.len() == b.args.len()
                    && a.family_args.len() == b.family_args.len() =>
            {
                let mut ok = a.owner_lifetimes == b.owner_lifetimes
                    && a.family_lifetimes == b.family_lifetimes;
                for (&x, &y) in a
                    .args
                    .iter()
                    .chain(a.family_args)
                    .zip(b.args.iter().chain(b.family_args))
                {
                    ok &= self.unify(x, y);
                }
                ok
            }
            (TyKind::Opaque(a), TyKind::Opaque(b))
                if (a.function, a.index) == (b.function, b.index) =>
            {
                let mut ok = true;
                for (&x, &y) in a.args.iter().zip(b.args) {
                    ok &= self.unify(x, y);
                }
                ok
            }
            (TyKind::FnPtr(x), TyKind::FnPtr(y)) => {
                let mut ok = x.is_variadic == y.is_variadic
                    && x.is_unsafe == y.is_unsafe
                    && x.abi == y.abi
                    && x.inputs_output.len() == y.inputs_output.len();
                for (&a, &b) in x.inputs_output.iter().zip(y.inputs_output) {
                    ok &= self.unify(a, b);
                }
                ok
            }
            (TyKind::FnDef(x), TyKind::FnDef(y)) if x.function == y.function => {
                let mut ok = true;
                for (&a, &b) in x.args.iter().zip(y.args) {
                    ok &= self.unify(a, b);
                }
                for (&a, &b) in x.sig.inputs_output.iter().zip(y.sig.inputs_output) {
                    ok &= self.unify(a, b);
                }
                ok
            }
            (TyKind::Dynamic(x), TyKind::Dynamic(y))
                if x.trait_ == y.trait_
                    && x.auto_traits == y.auto_traits
                    && x.assoc_traits == y.assoc_traits
                    && x.assoc_names == y.assoc_names
                    && x.args.len() == y.args.len()
                    && x.assoc_tys.len() == y.assoc_tys.len() =>
            {
                let mut ok = true;
                for (&a, &b) in x
                    .args
                    .iter()
                    .chain(x.assoc_tys)
                    .zip(y.args.iter().chain(y.assoc_tys))
                {
                    ok &= self.unify(a, b);
                }
                ok
            }
            _ => false,
        }
    }

    pub(super) fn bind_var(&mut self, var: InferVar, ty: Ty) -> bool {
        if !self.accepts_var(var, ty) {
            return false;
        }
        // A type that would contain itself (`x = Some(x)`) is no type.
        // A hidden type that does (`(f(),)` in `f`) is E0720.
        if ty.has_infer() && self.occurs(var, ty) {
            if self.undo_floor.is_some() {
                return false;
            }
            let root = self.root(var);
            let hidden = (0..self.own_opaques.len()).any(|i| {
                let h = self.own_opaques[i];
                matches!(self.shallow(h).kind(), TyKind::Infer(v) if self.root(v) == root)
            });
            if !hidden {
                return false;
            }
            let origin = self.vars[var.0 as usize].1;
            self.error(origin, "cannot resolve opaque type");
            self.set_var(root, VarValue::Known(Ty::ERROR));
            return true;
        }
        self.set_var(var, VarValue::Known(ty));
        true
    }

    /// Gives `expr`, and the blocks between it and the value it ends with,
    /// `blamed`, type `ty`: what a tuple has once its elements are
    /// coerced.
    pub(super) fn retype(&mut self, mut expr: ExprId, blamed: ExprId, ty: Ty) {
        loop {
            self.expr_types.insert(expr, ty);
            match self.body.exprs[expr] {
                Expr::Block {
                    tail: Some(tail), ..
                } if expr != blamed => expr = tail,
                _ => return,
            }
        }
    }

    /// The expression a type mismatch in `expr` is best reported at: the
    /// value a block ends with rather than the whole block.
    pub(super) fn blame(&self, expr: ExprId) -> ExprId {
        match self.body.exprs[expr] {
            Expr::Block {
                tail: Some(tail), ..
            } => self.blame(tail),
            _ => expr,
        }
    }

    /// Notes that `expr`'s context wants a value of type `ty`.
    pub(super) fn expect(&mut self, expr: ExprId, ty: Ty) {
        let expr = self.blame(expr);
        self.expected.insert(expr, ty);
    }

    /// Unifies `ty`, the type of expression `expr` before its parts are
    /// inferred, with the type its context wants, if they can be. `inputs`
    /// are the parameters of the function `expr` calls, if it is a call.
    pub(super) fn meet_expectation(&mut self, expr: ExprId, ty: Ty, inputs: &[Ty]) {
        // Divergence is a coercion, not equality with an unconstrained result.
        if self.shallow(ty) == Ty::NEVER {
            return;
        }
        // The arguments determine an associated output such as Index::Output.
        // Equating its borrowed inference variable with the expected pointee
        // now would prevent a later deref coercion, for example &Vec<T> to &[T].
        if let TyKind::Ref(_, pointee) = self.shallow(ty).kind() {
            let pointee = self.shallow(pointee);
            if matches!(pointee.kind(), TyKind::Infer(_)) {
                for i in 0..self.projections.len() {
                    if self.shallow(self.projections[i].var) == pointee {
                        return;
                    }
                }
            }
        }
        // Pin::from has an unknown pointer type before its argument is inferred.
        // Keep that argument free to select the sized owner before unsizing.
        if let Some(&expected) = self.expected.get(expr)
            && let Some(pointee) = flux_solve::pin_pointee(self.items, self.known(expected))
            && self.sigs.is_unsized(pointee)
            && let Some(pointer) = flux_solve::pin_pointer(self.items, self.shallow(ty))
            && matches!(self.shallow(pointer).kind(), TyKind::Infer(_))
            && matches!(self.body.exprs[expr], Expr::Call { callee, .. }
            if self.calls.get(callee).is_some_and(|(function, _)| {
                let data = &self.items.functions[*function];
                let owner = match data.owner {
                    Some(flux_hir::Owner::Trait(trait_)) => Some(trait_),
                    Some(flux_hir::Owner::Impl(imp)) => self.sigs.impl_traits.get(imp).map(|tr| tr.trait_),
                    None => None,
                };
                data.name.as_str() == "from"
                    && owner.is_some_and(|trait_| self.items.traits[trait_].lang.is_some_and(|lang| lang.as_str() == "From"))
            }))
        {
            return;
        }
        let Some(&expected) = self.expected.get(expr) else {
            return;
        };
        // An unsized place is wanted of a value: it coerces once it is
        // known, as rustc's `rvalue_hint` has it.
        if self.sigs.is_unsized(self.shallow(expected)) || !self.can_unify(ty, expected) {
            return;
        }
        // A Box, Arc, Rc or NonNull, possibly pinned, of an unsized type is
        // wanted: `From::from`, whose parameter does not name the pointee,
        // still makes a sized owner, coerced after.
        let (wanted, made) = (self.shallow(expected), self.shallow(ty));
        if let Some((e, t)) = self.pinned_pointees(wanted, made).or_else(|| {
            flux_solve::box_pointee(wanted)
                .zip(flux_solve::box_pointee(made))
                .or_else(|| crate::shared_pointees(self.items, wanted, made))
                .or_else(|| {
                    crate::nonnull_pointee(self.items, wanted)
                        .zip(crate::nonnull_pointee(self.items, made))
                })
        }) && self.sigs.is_unsized(self.shallow(e))
            && !self.sigs.is_unsized(self.shallow(t))
        {
            return;
        }
        // What is wanted is only a hint for the arguments, which rustc
        // ignores if it makes their parameters ill-formed.
        if inputs.iter().any(|input| input.has_infer())
            && !self.probe(|cx| {
                cx.unify(ty, expected) && inputs.iter().all(|&t| cx.well_formed_input(t))
            })
        {
            return;
        }
        self.unify(ty, expected);
    }

    /// Whether parameter type `ty`, some of whose variables an expected
    /// result bound, is sized and meets the bounds of the types it names.
    /// The variables' own types are well-formed. Call it in a probe.
    pub(super) fn well_formed_input(&mut self, ty: Ty) -> bool {
        !self.is_unsized(ty) && self.well_formed_around_vars(ty)
    }

    pub(super) fn well_formed_around_vars(&mut self, ty: Ty) -> bool {
        if !ty.has_infer() {
            return true;
        }
        match ty.kind() {
            TyKind::Ref(_, t) | TyKind::RawPtr(_, t) => self.well_formed_around_vars(t),
            TyKind::Array(t, _) | TyKind::Slice(t) => self.well_formed_input(t),
            TyKind::Tuple(elements) => elements.iter().all(|&t| self.well_formed_input(t)),
            TyKind::Adt(adt, args) => {
                let (items, sigs) = (self.items, self.sigs);
                let params = &items.structs[adt.strukt].generics.params;
                args.iter().enumerate().all(|(i, &arg)| {
                    (params.get(i).is_none_or(|p| p.maybe_unsized) || !self.is_unsized(arg))
                        && self.well_formed_around_vars(arg)
                }) && (sigs.struct_predicates.get(adt.strukt).into_iter().flatten()).all(|p| {
                    self.probe(|cx| {
                        let p = cx.normalize_predicate(p.subst(args), TextRange::default());
                        cx.may_hold(p.self_ty, p.trait_ref.trait_, Some(p.trait_ref.args), 0)
                    })
                })
            }
            _ => true,
        }
    }

    /// Whether `a` and `b` would unify, without unifying them.
    pub(super) fn can_unify(&mut self, a: Ty, b: Ty) -> bool {
        self.probe(|cx| cx.unify(a, b))
    }

    /// A type for messages: known variables replaced, `{integer}` for an
    /// integer variable and `_` for any other.
    pub(super) fn describe(&mut self, ty: Ty) -> String {
        let ty = self.shallow(ty);
        match ty.kind() {
            TyKind::Infer(var) if self.float_var(var) => "{float}".to_owned(),
            TyKind::Infer(var) => match self.unknown(var) {
                (true, _) => "{integer}".to_owned(),
                _ => "_".to_owned(),
            },
            TyKind::RawPtr(m, pointee) => {
                let m = if m == Mutability::Mut { "mut" } else { "const" };
                format!("*{m} {}", self.describe(pointee))
            }
            TyKind::Ref(m, pointee) => {
                let m = if m == Mutability::Mut { "mut " } else { "" };
                format!("&{m}{}", self.describe(pointee))
            }
            TyKind::Array(elem, len) => {
                format!("[{}; {}]", self.describe(elem), self.describe(len))
            }
            TyKind::Slice(elem) => format!("[{}]", self.describe(elem)),
            TyKind::Tuple(elements) if !elements.is_empty() => {
                let elements: Vec<String> = elements.iter().map(|&e| self.describe(e)).collect();
                if elements.len() == 1 {
                    format!("({},)", elements[0])
                } else {
                    format!("({})", elements.join(", "))
                }
            }
            TyKind::Dynamic(object) => {
                flux_ty_ir::ty::describe_dyn(object, &mut |ty| self.describe(ty))
            }
            TyKind::Adt(adt, args) if !args.is_empty() => {
                let args = flux_ty_ir::ty::adt_display_args(adt.strukt, args);
                if args.is_empty() {
                    return adt.name.to_string();
                }
                let args: Vec<String> = args.iter().map(|&a| self.describe(a)).collect();
                format!("{}<{}>", adt.name, args.join(", "))
            }
            TyKind::FnPtr(sig) => self.describe_sig(sig),
            TyKind::FnDef(def) => {
                let mut text = format!("{} {{{}", self.describe_sig(def.sig), def.name);
                if !def.args.is_empty() {
                    let args: Vec<String> = def.args.iter().map(|&a| self.describe(a)).collect();
                    text.push_str(&format!("::<{}>", args.join(", ")));
                }
                text.push('}');
                text
            }
            TyKind::Alias(alias) => {
                let args: Vec<String> = alias.args.iter().map(|&a| self.describe(a)).collect();
                let trait_args = if args.len() > 1 {
                    format!("<{}>", args[1..].join(", "))
                } else {
                    String::new()
                };
                let family_args: Vec<String> =
                    std::iter::repeat_n("'_".to_owned(), alias.family_lifetimes as usize)
                        .chain(alias.family_args.iter().map(|&a| self.describe(a)))
                        .collect();
                let family = if family_args.is_empty() {
                    String::new()
                } else {
                    format!("<{}>", family_args.join(", "))
                };
                format!(
                    "<{} as {}{trait_args}>::{}{family}",
                    args[0], alias.trait_name, alias.name
                )
            }
            _ => ty.to_string(),
        }
    }

    /// `fn(A, B) -> R` for messages, as [`Self::describe`] describes
    /// types.
    pub(super) fn describe_sig(&mut self, sig: crate::FnSigTy) -> String {
        let mut params: Vec<String> = sig.params().iter().map(|&p| self.describe(p)).collect();
        if sig.is_variadic {
            params.push("...".into());
        }
        let unsafety = if sig.is_unsafe { "unsafe " } else { "" };
        let abi = match sig.abi {
            flux_hir::Abi::Rust => String::new(),
            abi => format!("extern \"{}\" ", abi.name()),
        };
        let mut text = format!("{unsafety}{abi}fn({})", params.join(", "));
        if self.shallow(sig.ret()) != Ty::UNIT {
            text.push_str(&format!(" -> {}", self.describe(sig.ret())));
        }
        text
    }

    pub(super) fn mismatch(&mut self, expected: Ty, actual: Ty, range: TextRange) {
        if let (TyKind::Array(x, want), TyKind::Array(y, got)) =
            (self.shallow(expected).kind(), self.shallow(actual).kind())
            && let (want, got) = (self.shallow(want), self.shallow(got))
            && !self.can_unify(want, got)
            && self.can_unify(x, y)
        {
            self.error(
                range,
                format!(
                    "mismatched types: expected an array with a size of {want}, found one with a size of {got}"
                ),
            );
            return;
        }
        // Pending obligations may tell what is not known yet, as in rustc.
        if self.known(expected).has_infer() || self.known(actual).has_infer() {
            self.select_obligations();
        }
        // The unknown parts are not reported again.
        let mut unknown = Vec::new();
        self.unknown_vars(expected, &mut unknown);
        self.unknown_vars(actual, &mut unknown);
        for var in unknown {
            let root = self.root(var);
            self.reported_vars.insert(root);
        }
        // An opaque type is "opaque type" there, as rustc names it.
        let mut name = |ty: Ty| match self.shallow(ty).kind() {
            TyKind::Opaque(_) => "opaque type".to_owned(),
            _ => format!("`{}`", self.describe(ty)),
        };
        let (expected, actual) = (name(expected), name(actual));
        self.error(
            range,
            format!("mismatched types: expected {expected}, found {actual}"),
        );
    }
}
