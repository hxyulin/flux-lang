//! Deferred checks, sizedness validation, const-context checks, and final resolution.

use super::*;

impl Ctx<'_> {
    pub(super) fn resolve_auto_trait_predicate(
        &mut self,
        pred: Predicate,
        reported: &mut FxHashSet<InferVar>,
    ) -> Predicate {
        Predicate {
            self_ty: self.resolve(pred.self_ty, reported),
            trait_ref: crate::TraitRef {
                args: crate::ty::map_list(pred.trait_ref.args, |ty| self.resolve(ty, reported)),
                ..pred.trait_ref
            },
        }
    }

    /// In a constant or `const fn`, operators that call trait methods:
    /// rustc's `core` implements the operator traits for the integers,
    /// `bool`, references to them, `Option` and `Result` as `const`, but
    /// unstably (E0658, and that the trait is not stable as a const
    /// trait); other types' `impl` blocks are not `const` (E0015).
    pub(super) fn check_const_operators(&mut self, overloads: &ArenaMap<Expr, Instance>) {
        let found: Vec<_> = self
            .const_operators
            .iter()
            .filter_map(|(expr, &context)| {
                let instance = overloads.get(expr)?;
                let function = &self.items.functions[instance.function];
                let trait_name = match function.owner {
                    Some(flux_hir::Owner::Trait(t)) => self.items.traits[t].name,
                    _ => function.name,
                };
                let core = instance.args.iter().all(|&ty| self.const_operand(ty));
                Some((expr, context, core.then_some(trait_name)))
            })
            .collect();
        for (expr, context, const_trait) in found {
            // rustc points at an index's `[index]`.
            let range = match self.body.exprs[expr] {
                Expr::Index { base, .. } => {
                    TextRange::new(self.range(base).end(), self.range(expr).end())
                }
                _ => self.range(expr),
            };
            match const_trait {
                Some(name) => {
                    self.error(
                        range,
                        format!("cannot call conditionally-const operator in {context}"),
                    );
                    self.error(
                        range,
                        format!("`{name}` is not yet stable as a const trait"),
                    );
                }
                None => self.error(
                    range,
                    format!("cannot call non-const operator in {context}"),
                ),
            }
        }
    }

    /// Whether `core`'s operator impls for `ty` are `const` in rustc's.
    pub(super) fn const_operand(&self, ty: Ty) -> bool {
        match ty.kind() {
            TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Bool
            | TyKind::Tuple([])
            | TyKind::Error => true,
            TyKind::Ref(_, pointee) | TyKind::Slice(pointee) | TyKind::Array(pointee, _) => {
                self.const_operand(pointee)
            }
            TyKind::Adt(adt, args) => {
                let data = &self.items.structs[adt.strukt];
                self.items.is_core(data.loc.module) && args.iter().all(|&a| self.const_operand(a))
            }
            _ => false,
        }
    }

    /// Reports that `expr`'s type, variable `var`, must be known by now:
    /// at the `let` that bound it if it is a local declared without a
    /// type, as rustc does, else at `range`.
    pub(super) fn annotations_needed(&mut self, expr: ExprId, var: InferVar, range: TextRange) {
        let root = self.root(var);
        if !self.reported_vars.insert(root) {
            return;
        }
        let body = self.body;
        let let_pat = match body.exprs[self.blame(expr)] {
            // A closure's parameter, where rustc asks for its type.
            Expr::Path(Res::Local(binding))
                if let Some(pat) = body.exprs.values().find_map(|e| match e {
                    Expr::Closure { params, .. } => self.body.lists[*params].iter().copied().find(
                        |&p| matches!(body.pats[p], Pat::Bind { binding: b, .. } if b == binding),
                    ),
                    _ => None,
                }) =>
            {
                Some(pat)
            }
            Expr::Path(Res::Local(binding)) => body.exprs.values().find_map(|e| {
                let Expr::Block { stmts, .. } = e else {
                    return None;
                };
                self.body.lists[*stmts].iter().find_map(|stmt| match *stmt {
                    Stmt::Let { pat, ty: None, .. } => {
                        let mut bound = Vec::new();
                        body.pat_bindings(pat, &mut bound);
                        bound.contains(&binding).then_some(pat)
                    }
                    _ => None,
                })
            }),
            _ => None,
        };
        let range = let_pat
            .and_then(|pat| self.source_map.pats.get(pat).copied())
            .unwrap_or(range);
        self.error(range, "type annotations needed");
    }

    /// Reports `let` bindings without a type whose type is not fully
    /// known, as rustc does, rather than where the unknown part came
    /// from: `let x = f();` for a generic `f`.
    pub(super) fn report_unknown_lets(&mut self, reported: &mut FxHashSet<InferVar>) {
        // As rustc's writeback, a body with errors reports no unknown
        // types: they likely come from those errors.
        if self.tainted {
            return;
        }
        let body = self.body;
        for (_, expr) in body.exprs.iter() {
            let Expr::Block { stmts, .. } = expr else {
                continue;
            };
            for stmt in self.body.lists[*stmts].iter() {
                let Stmt::Let {
                    pat,
                    ty: None,
                    init: Some(init),
                    ..
                } = *stmt
                else {
                    continue;
                };
                let ty = self.expr_types.get(init).copied().unwrap_or(Ty::ERROR);
                let mut unknown = Vec::new();
                self.unknown_vars(ty, &mut unknown);
                if unknown.is_empty() || unknown.iter().any(|v| reported.contains(v)) {
                    continue;
                }
                let message = match self.shallow(ty).kind() {
                    TyKind::Infer(_) => "type annotations needed".to_owned(),
                    _ => format!("type annotations needed for `{}`", self.describe(ty)),
                };
                let range = self.source_map.pats.get(pat).copied().unwrap_or_default();
                self.error(range, message);
                reported.extend(unknown);
            }
        }
    }

    /// The variables in `ty` that nothing gave a type and that have no
    /// default.
    pub(super) fn unknown_vars(&mut self, ty: Ty, out: &mut Vec<InferVar>) {
        let ty = self.shallow(ty);
        match ty.kind() {
            TyKind::Infer(var) => {
                if self.general_var(var) && !self.unknown(var).1 {
                    out.push(var);
                }
            }
            _ => {
                for child in ty.children() {
                    self.unknown_vars(child, out);
                }
            }
        }
    }

    /// Follows the structural tail of `ty` through shallowly resolved
    /// inference variables (tuples and single-tail structs).
    pub(super) fn structural_tail(&mut self, mut ty: Ty) -> Ty {
        for _ in 0..256 {
            let shallow = self.shallow(ty);
            let tail = self.sigs.structural_tail(shallow);
            let tail = self.shallow(tail);
            if tail == shallow {
                return tail;
            }
            ty = tail;
        }
        self.shallow(ty)
    }

    /// Whether values of `ty` may have no size known at compile time
    /// here: a slice, `str`, or a parameter without an implicit `Sized`
    /// bound that no bound makes `Sized`.
    pub(super) fn is_unsized(&mut self, ty: Ty) -> bool {
        let ty = self.shallow(ty);
        if self.param_env.iter().any(|bound| {
            bound.self_ty == ty
                && flux_solve::trait_requires_sized(self.items, bound.trait_ref.trait_)
        }) {
            return false;
        }
        let tail = self.structural_tail(ty);
        // Only projection selection needs resolved inputs. Walking every
        // child here expands shared tuple DAGs even though only the tail
        // determines whether a value can be unsized.
        let ty = if matches!(tail.kind(), TyKind::Alias(_)) {
            self.known(tail)
        } else {
            tail
        };
        flux_solve::maybe_unsized(
            self.items,
            self.sigs,
            ty,
            &self.unsized_params,
            &self.param_env,
        )
    }

    /// A generic parameter is `Sized` unless it is a trait's `Self` or
    /// bounded `?Sized`: a call of `function` at `expr` with an unsized
    /// argument for one is E0277, reported at the argument whose type
    /// names it, as rustc does.
    pub(super) fn check_sized_args(&mut self, expr: ExprId, function: FunctionId, args: &[Ty]) {
        let data = &self.items.functions[function];
        let callee_unsized = flux_solve::unsized_params(self.items, data.owner, &data.generics);
        let Some((index, arg)) = args
            .iter()
            .enumerate()
            .find(|&(i, &a)| callee_unsized.get(i) != Some(&true) && self.is_unsized(a))
            .map(|(i, &a)| (i, a))
        else {
            return;
        };
        let body = self.body;
        let values: Vec<ExprId> = match &body.exprs[expr] {
            Expr::MethodCall { receiver, args, .. } => std::iter::once(*receiver)
                .chain(self.body.lists[*args].iter().copied())
                .collect(),
            _ => body
                .exprs
                .values()
                .find_map(|e| match e {
                    Expr::Call { callee, args } if *callee == expr => {
                        Some(self.body.lists[*args].to_vec())
                    }
                    _ => None,
                })
                .unwrap_or_default(),
        };
        let params = &self.sigs[function].params;
        let at = params
            .iter()
            .position(|&p| crate::constrains_param(p, index as u32))
            .and_then(|i| values.get(i))
            .map_or(self.range(expr), |&v| self.range(v));
        self.error(at, crate::unsized_error(arg));
    }

    /// Values must have a size known at compile time (E0277): a slice is
    /// only a place, behind a pointer, that may be borrowed, indexed or
    /// asked its length; a binding of one is reported at its pattern, as
    /// rustc does.
    pub(super) fn check_sized(&mut self) {
        // Constructor items exist for DST tuple structs. Their synthetic body
        // is a schema; every actual call still needs sized argument values.
        if self
            .owner_fn
            .is_some_and(|f| self.items.functions[f].ctor.is_some())
        {
            return;
        }
        let body = self.body;
        let mut places = FxHashSet::default();
        for (id, expr) in body.exprs.iter() {
            match *expr {
                Expr::Ref { expr, .. }
                | Expr::RawRef { expr, .. }
                | Expr::Field { expr, .. }
                | Expr::Unary {
                    op: UnaryOp::Deref,
                    operand: expr,
                }
                | Expr::Index { base: expr, .. } => {
                    places.insert(expr);
                }
                Expr::MethodCall { receiver, .. }
                    if self.methods.get(id).is_some_and(|m| m.autoref.is_some()) =>
                {
                    places.insert(receiver);
                }
                // Fn and FnMut calls borrow their callee just as methods
                // borrow their receiver. FnOnce still consumes the value.
                Expr::Call { callee, .. }
                    if self
                        .methods
                        .get(id)
                        .is_some_and(|method| method.autoref.is_some()) =>
                {
                    places.insert(callee);
                }
                // An unsized `self` passed on is reported with the
                // parameter it came from, as rustc does.
                Expr::MethodCall { receiver, .. }
                    if self
                        .expr_types
                        .get(receiver)
                        .is_some_and(|t| matches!(t.kind(), TyKind::Param(_))) =>
                {
                    places.insert(receiver);
                }
                // A method a trait object cannot have is reported alone,
                // not also its receiver's size (`(*r).peekable()`).
                Expr::MethodCall { receiver, .. }
                    if self.expr_types.get(id) == Some(&Ty::ERROR)
                        && self
                            .expr_types
                            .get(receiver)
                            .is_some_and(|t| matches!(t.kind(), TyKind::Dynamic(_))) =>
                {
                    places.insert(receiver);
                }
                // Comparisons borrow their operands, even if trait selection
                // failed. Do not add a spurious unsized-move diagnostic then.
                Expr::Binary {
                    op: BinaryOp::Cmp(_),
                    lhs,
                    rhs,
                } => {
                    places.insert(lhs);
                    places.insert(rhs);
                }
                // Compound assignment borrows its left operand mutably.
                Expr::Binary {
                    op: BinaryOp::Assign(Some(_)),
                    lhs,
                    ..
                } => {
                    places.insert(lhs);
                }
                // A place matched, which a slice pattern sees into:
                // `match *s { [x, ..] => .. }`.
                Expr::Match {
                    scrutinee: expr, ..
                }
                | Expr::Let { expr, .. }
                    if self.is_place_expr(expr) =>
                {
                    places.insert(expr);
                }
                _ => {}
            }
        }
        for (pat, data) in body.pats.iter() {
            let Pat::Bind { binding, .. } = data else {
                continue;
            };
            // Parameters are reported with the signature.
            if self.body.lists[body.params].contains(&pat) {
                continue;
            }
            let ty = self.binding_types.get(*binding).copied();
            if let Some(ty) = ty.filter(|&t| self.is_unsized(t))
                && self.pat_refs.get(pat).is_none()
            {
                let range = self.source_map.pats.get(pat).copied().unwrap_or_default();
                self.error(range, crate::unsized_error(ty));
            }
        }
        // A `let`'s value is reported with its binding.
        for expr in body.exprs.values() {
            if let Expr::Block { stmts, .. } = expr {
                for stmt in self.body.lists[*stmts].iter() {
                    if let Stmt::Let {
                        pat,
                        init: Some(init),
                        ..
                    } = *stmt
                        // Destructuring a place observes its elements; it
                        // does not materialize an unsized slice value. An
                        // unsized by-value binding is still rejected above.
                        && (matches!(body.pats[pat], Pat::Bind { .. }) || self.is_place_expr(init))
                        // A call's value must be sized, wherever it goes.
                        && !matches!(body.exprs[init], Expr::Call { .. } | Expr::MethodCall { .. })
                    {
                        places.insert(init);
                    }
                }
            }
        }
        let values: Vec<(ExprId, Ty)> = self
            .expr_types
            .iter()
            .filter(|&(id, ty)| {
                (self.sigs.is_unsized(*ty) || matches!(ty.kind(), TyKind::Param(_)))
                    && (!places.contains(&id)
                        || matches!(body.exprs[id], Expr::Call { .. } | Expr::MethodCall { .. }))
            })
            .map(|(id, ty)| (id, *ty))
            .collect();
        let unsized_values: Vec<(ExprId, Ty)> = values
            .into_iter()
            .filter(|&(_, ty)| self.is_unsized(ty))
            .collect();
        for (expr, ty) in unsized_values {
            self.error(self.range(expr), crate::unsized_error(ty));
        }
    }

    /// `ty` with every variable replaced, at any depth: integer variables
    /// default to `i32`, diverging ones to `!`, and any other unknown
    /// variable is reported once and becomes an error.
    pub(super) fn resolve(&mut self, ty: Ty, reported: &mut FxHashSet<InferVar>) -> Ty {
        let ty = self.shallow(ty);
        match ty.kind() {
            TyKind::Infer(var) => {
                let (value, origin) = self.vars[var.0 as usize];
                let ty = match value {
                    VarValue::Unknown { float: true, .. } => Ty::float(FloatTy::F64),
                    VarValue::Unknown { int: true, .. } => Ty::int(IntTy::I32),
                    VarValue::Unknown {
                        diverging: true, ..
                    } => Ty::NEVER,
                    _ => {
                        if reported.insert(var) && !self.tainted {
                            self.error(origin, "type annotations needed");
                        }
                        Ty::ERROR
                    }
                };
                self.set_var(var, VarValue::Known(ty));
                ty
            }
            TyKind::FnPtr(sig) if self.inferred_closure_pointers.contains(&ty) => {
                let sig = sig.map(|ty| self.resolve(ty, reported));
                self.closure_pointer_type(sig)
            }
            TyKind::FnPtr(sig)
                if let Some(defs) = self.inferred_item_pointers.get(&ty).cloned() =>
            {
                let sig = sig.map(|ty| self.resolve(ty, reported));
                let args: Vec<_> = defs
                    .iter()
                    .map(|def| {
                        def.args
                            .iter()
                            .map(|&ty| self.resolve(ty, reported))
                            .collect()
                    })
                    .collect();
                self.finish_inferred_item_pointer(sig, &defs, &args)
            }
            _ if ty.has_infer() => ty.map_children(|t| self.resolve(t, reported)),
            _ => ty,
        }
    }

    /// How rustc names `function`, of an inherent `impl` block of a
    /// generic struct or a module of `core`, with generic arguments
    /// `args` (`Option::<i32>::ok_or::<u8>`, `std::cmp::max::<i32>`), and
    /// with its block's parameters (`Option::<T>::ok_or`).
    pub(super) fn unstable_paths(&self, function: FunctionId, args: &[Ty]) -> (String, String) {
        let items = self.items;
        let data = &items.functions[function];
        let imp = data.owner.and_then(flux_hir::Owner::as_impl);
        let (name, params) = match imp.map(|imp| (&items.impls[imp], imp)) {
            Some((block, _)) => {
                let name = match block.target {
                    Some(flux_hir::ImplTarget::Struct(s)) => items.structs[s].name.to_string(),
                    Some(flux_hir::ImplTarget::Primitive(p)) => p.to_string(),
                    Some(flux_hir::ImplTarget::Object(t)) => {
                        format!("dyn {}", items.traits[t].name)
                    }
                    None => String::new(),
                };
                let params: Vec<String> = block
                    .generics
                    .params
                    .iter()
                    .map(|p| p.name.to_string())
                    .collect();
                (name, params)
            }
            // A free function, by its module, which rustc names from
            // `std`, as the program links it: `std::cmp::max`.
            None => {
                let module = items.module_path(data.loc.module);
                let module = module.strip_prefix("core").unwrap_or(&module);
                (format!("std{module}"), Vec::new())
            }
        };
        let turbofish = |list: &[String]| {
            if list.is_empty() {
                String::new()
            } else {
                format!("::<{}>", list.join(", "))
            }
        };
        let shown: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let (owner_args, own_args) = shown.split_at(params.len().min(shown.len()));
        let path = format!(
            "{name}{}::{}{}",
            turbofish(owner_args),
            data.name,
            turbofish(own_args)
        );
        let generic_path = format!("{name}{}::{}", turbofish(&params), data.name);
        (path, generic_path)
    }

    /// A call of trait `t`'s `function` with generic arguments `args`
    /// (`Self` first) in a constant context: as rustc's `core` makes its
    /// traits' impls for its own types conditionally const, unstably,
    /// E0658 for those, and E0015 for other impls.
    pub(super) fn const_trait_call(
        &mut self,
        t: flux_hir::TraitId,
        function: FunctionId,
        args: &[Ty],
        (call, whole): (TextRange, TextRange),
        context: ConstContext,
    ) {
        let items = self.items;
        let data = &items.functions[function];
        let tr = &items.traits[t];
        // `<i32 as PartialEq>::eq`: without trailing arguments that are
        // `Self` by default.
        let params = &tr.generics.params;
        let self_ty = args.first().copied().unwrap_or(Ty::ERROR);
        let mut shown = &args[1.min(args.len())..(1 + params.len()).min(args.len())];
        while let [rest @ .., last] = shown
            && *last == self_ty
            && params[rest.len()].default.is_some()
        {
            shown = rest;
        }
        let trait_args = if shown.is_empty() {
            String::new()
        } else {
            let list: Vec<String> = shown.iter().map(|a| a.to_string()).collect();
            format!("<{}>", list.join(", "))
        };
        let path = format!("<{self_ty} as {}{trait_args}>::{}", tr.name, data.name);
        let what = function_kind(data);
        let core = items.is_core(tr.loc.module);
        if core && args.iter().all(|&a| self.const_operand(a)) {
            self.error(
                call,
                format!("cannot call conditionally-const {what} `{path}` in {context}"),
            );
            self.error(
                whole,
                format!("`{}` is not yet stable as a const trait", tr.name),
            );
        } else {
            self.error(
                call,
                format!("cannot call non-const {what} `{path}` in {context}"),
            );
        }
    }

    pub(super) fn run_deferred(&mut self, reported: &mut FxHashSet<InferVar>) {
        // Operands of `-`, where a literal may reach one past the maximum,
        // with the negation, where rustc reports one out of range.
        let negated: FxHashMap<ExprId, ExprId> = self
            .body
            .exprs
            .iter()
            .filter_map(|(id, e)| match e {
                Expr::Unary {
                    op: UnaryOp::Neg,
                    operand,
                } => Some((*operand, id)),
                _ => None,
            })
            .collect();
        for deferred in std::mem::take(&mut self.deferred) {
            match deferred {
                Deferred::OpaqueBorrow { .. } => {
                    unreachable!("opaque borrows are handled during inference")
                }
                Deferred::RepeatCopy { value, elem, len } => {
                    let len = self.resolve(len, reported);
                    let elem = self.resolve(elem, reported);
                    if len != Ty::ERROR
                        && elem != Ty::ERROR
                        && len.as_usize().is_none_or(|n| n > 1)
                        && !self.is_copy_ty(elem)
                    {
                        let ty = self.describe(elem);
                        self.error(
                            self.range(value),
                            format!("the trait bound `{ty}: Copy` is not satisfied"),
                        );
                    }
                }
                Deferred::ConstUnstable {
                    function,
                    args,
                    call,
                    whole,
                    context,
                } => {
                    let args = crate::ty::map_list(args, |a| self.resolve(a, reported));
                    let data = &self.items.functions[function];
                    if let Some(flux_hir::Owner::Trait(t)) = data.owner {
                        self.const_trait_call(t, function, args, (call, whole), context);
                        continue;
                    }
                    let what = match data.owner {
                        Some(_) if data.has_self => "method",
                        Some(_) => "associated function",
                        None => "function",
                    };
                    let (path, generic_path) = self.unstable_paths(function, args);
                    self.error(
                        call,
                        format!("cannot call conditionally-const {what} `{path}` in {context}"),
                    );
                    self.error(
                        whole,
                        format!("`{generic_path}` is not yet stable as a const fn"),
                    );
                }
                Deferred::ConstPat { expr, in_range } => {
                    let range = self.range(expr);
                    if matches!(self.body.exprs[expr], Expr::Path(Res::ConstParam(_))) {
                        self.error(
                            range,
                            "constant parameters cannot be referenced in patterns",
                        );
                        continue;
                    }
                    let args = self.consts.get(expr).map(|(_, args)| args.clone());
                    let generic = args.into_iter().flatten().any(|a| {
                        let a = self.resolve(a, reported);
                        a.has_params()
                    });
                    if generic {
                        self.error(
                            range,
                            "constant pattern cannot depend on generic parameters",
                        );
                        continue;
                    }
                    let ty = self.expr_types.get(expr).copied().unwrap_or(Ty::ERROR);
                    let ty = self.resolve(ty, reported);
                    // A range reports its other types itself.
                    let string = ty == Ty::new(TyKind::Ref(Mutability::Not, Ty::STR));
                    if !in_range
                        && !string
                        && !crate::structural_pattern_type(self.items, self.sigs, ty)
                    {
                        self.error(
                            range,
                            format!("constants of type `{ty}` in patterns are not supported yet"),
                        );
                    }
                }
                Deferred::RangePat { pat, ty } => {
                    let ty = self.resolve(ty, reported);
                    if !matches!(
                        ty.kind(),
                        TyKind::Int(_) | TyKind::Float(_) | TyKind::Char | TyKind::Error
                    ) {
                        let range = self.source_map.pats.get(pat).copied().unwrap_or_default();
                        self.error(
                            range,
                            "only `char` and numeric types are allowed in range patterns",
                        );
                    }
                }
                Deferred::InlineAsm { expr } => {
                    let Expr::InlineAsm(asm) = &self.body.exprs[expr] else {
                        unreachable!()
                    };
                    for (&operand, &register) in self.body.lists[asm.operands]
                        .iter()
                        .zip(asm.registers.iter())
                    {
                        let ty = self.resolve(self.expr_types[operand], reported);
                        if let Some((_, Some(output))) = asm.outputs.iter().find(|(index, _)| {
                            self.body.lists[asm.operands][*index as usize] == operand
                        }) {
                            let output_ty = self.resolve(self.expr_types[*output], reported);
                            if ty != Ty::ERROR && output_ty != Ty::ERROR && ty != output_ty {
                                self.error(self.range(*output), "different types for split assembly operands are not supported yet");
                            }
                        }
                        if register == flux_hir::AsmRegister::Sym {
                            let symbol = match self.body.exprs[operand] {
                                Expr::Path(Res::Static(_)) => true,
                                Expr::Path(_) => matches!(ty.kind(), TyKind::FnDef(_)),
                                _ => false,
                            };
                            if ty != Ty::ERROR && !symbol {
                                self.error(
                                    self.range(operand),
                                    "expected a function or static symbol",
                                );
                            }
                        } else if ty != Ty::ERROR
                            && !crate::inline_asm::supports(self.items, self.sigs, ty, register)
                        {
                            self.error(
                                self.range(operand),
                                format!(
                                    "type `{ty}` cannot be used with this assembly register class"
                                ),
                            );
                        }
                    }
                    for piece in &asm.template {
                        if let flux_hir::AsmTemplatePiece::Operand {
                            index,
                            modifier: Some(modifier),
                        } = *piece
                        {
                            let valid = match asm.registers[index as usize].class() {
                                flux_hir::AsmRegister::Reg => {
                                    if cfg!(target_arch = "x86_64") {
                                        matches!(modifier, 'l' | 'x' | 'e' | 'r')
                                    } else {
                                        matches!(modifier, 'w' | 'x')
                                    }
                                }
                                flux_hir::AsmRegister::Vreg => {
                                    matches!(modifier, 'v' | 'b' | 'h' | 's' | 'd' | 'q')
                                }
                                flux_hir::AsmRegister::RegByte => false,
                                flux_hir::AsmRegister::XmmReg => modifier == 'x',
                                flux_hir::AsmRegister::Const | flux_hir::AsmRegister::Sym => false,
                                _ => unreachable!(),
                            };
                            if !valid {
                                self.error(
                                    self.range(expr),
                                    "invalid assembly template modifier for register class",
                                );
                            }
                        }
                    }
                }
                Deferred::FloatLiteral { expr, text } => {
                    if let Some(float) = self.expr_types.get(expr).and_then(|ty| ty.as_float()) {
                        let overflow = match float {
                            FloatTy::F32 => {
                                text.as_str().parse::<f32>().is_ok_and(|v| v.is_infinite())
                            }
                            FloatTy::F64 => {
                                text.as_str().parse::<f64>().is_ok_and(|v| v.is_infinite())
                            }
                        };
                        if overflow {
                            self.lint(
                                expr,
                                "overflowing_literals",
                                self.range(expr),
                                format!("literal out of range for `{}`", float.name()),
                            );
                        }
                    }
                }
                Deferred::IntLiteral { expr, value } => {
                    let Some(int) = self.expr_types.get(expr).and_then(|ty| ty.as_int()) else {
                        continue;
                    };
                    let max = int.max();
                    let negation = negated.get(&expr).copied();
                    let limit = if negation.is_some() && int.is_signed() {
                        max + 1
                    } else {
                        max
                    };
                    if value > limit {
                        // rustc's lint points at the literal (or its
                        // negation) without parentheses around it.
                        let at = negation.unwrap_or(expr);
                        let range = self
                            .source_map
                            .unparenthesized
                            .get(at)
                            .copied()
                            .unwrap_or_else(|| self.range(at));
                        self.lint(
                            expr,
                            "overflowing_literals",
                            range,
                            format!("literal out of range for `{int}`", int = int.name()),
                        );
                    }
                }
                Deferred::Unary { expr, op, ty } => {
                    let ty = self.resolve(ty, reported);
                    let ok = match (op, ty.kind()) {
                        (_, TyKind::Error | TyKind::Never) => true,
                        (UnaryOp::Neg, TyKind::Int(int)) => int.is_signed(),
                        (UnaryOp::Neg, TyKind::Float(_)) => true,
                        (UnaryOp::Not, TyKind::Int(_) | TyKind::Bool) => true,
                        _ => false,
                    };
                    if !ok && self.negated_pats.contains(&expr) {
                        self.error(
                            self.range(expr),
                            format!("the trait bound `{ty}: Neg` is not satisfied"),
                        );
                    } else if !ok {
                        let op = if op == UnaryOp::Neg { "-" } else { "!" };
                        self.error(
                            self.range(expr),
                            format!("cannot apply unary operator `{op}` to type `{ty}`"),
                        );
                    }
                }
                Deferred::Binary { expr, op, ty, rhs } => {
                    let ty = self.resolve(ty, reported);
                    let rhs = self.resolve(rhs, reported);
                    let ok = match (op, ty.kind()) {
                        (_, TyKind::Error | TyKind::Never) => true,
                        (
                            BinaryOp::Cmp(_),
                            TyKind::Int(_) | TyKind::Bool | TyKind::Char | TyKind::Tuple([]),
                        ) => true,
                        (BinaryOp::Cmp(_), TyKind::RawPtr(..)) => true,
                        (BinaryOp::Arith(op) | BinaryOp::Assign(Some(op)), TyKind::Bool) => {
                            matches!(op, ArithOp::BitAnd | ArithOp::BitOr | ArithOp::BitXor)
                        }
                        (BinaryOp::Cmp(_), TyKind::Float(_)) => true,
                        (
                            BinaryOp::Arith(
                                ArithOp::Add
                                | ArithOp::Sub
                                | ArithOp::Mul
                                | ArithOp::Div
                                | ArithOp::Rem,
                            )
                            | BinaryOp::Assign(Some(
                                ArithOp::Add
                                | ArithOp::Sub
                                | ArithOp::Mul
                                | ArithOp::Div
                                | ArithOp::Rem,
                            )),
                            TyKind::Float(_),
                        ) => true,
                        (_, TyKind::Int(_)) => true,
                        _ => false,
                    };
                    if !ok {
                        // rustc points at the operator, except for compound
                        // assignments.
                        let range = match op {
                            BinaryOp::Assign(_) => self.range(expr),
                            _ => self.source_map.ops.get(expr).copied().unwrap_or_default(),
                        };
                        // `&i32 + i32` and `&a == &b` are valid, through
                        // trait implementations.
                        self.error(range, binary_error(op, &ty, &rhs));
                    }
                }
                Deferred::ShiftAmount { expr, ty } => {
                    let ty = self.resolve(ty, reported);
                    if !matches!(ty.kind(), TyKind::Int(_) | TyKind::Error | TyKind::Never) {
                        self.error(
                            self.range(expr),
                            format!("cannot shift by a value of type `{ty}`"),
                        );
                    }
                }
                Deferred::Cast { expr, from, to } => {
                    let from = self.resolve(from, reported);
                    let to = self.resolve(to, reported);
                    let ok = match (from.kind(), to.kind()) {
                        (TyKind::Error | TyKind::Never, _) | (_, TyKind::Error) => true,
                        (TyKind::Int(_) | TyKind::Bool | TyKind::Char, TyKind::Int(_)) => true,
                        (TyKind::Float(_), TyKind::Float(_) | TyKind::Int(_))
                        | (TyKind::Int(_), TyKind::Float(_)) => true,
                        (TyKind::Int(IntTy::U8), TyKind::Char) => true,
                        // A reference as a pointer to what it points to,
                        // or to an array's first element.
                        (TyKind::Ref(m, pointee), TyKind::RawPtr(to_m, target)) => {
                            (m == to_m || m == Mutability::Mut)
                                && (pointee == target
                                    || pointee.sequence_elem() == Some(target)
                                        && matches!(pointee.kind(), TyKind::Array(..)))
                        }
                        // A pointer to a sized type takes no length; a
                        // pointer to a slice or `str` keeps its length.
                        (TyKind::RawPtr(_, a), TyKind::RawPtr(_, b)) => {
                            let source = if self.is_unsized(a) {
                                self.sigs.metadata(a)
                            } else {
                                crate::Metadata::Thin
                            };
                            let target = if self.is_unsized(b) {
                                self.sigs.metadata(b)
                            } else {
                                crate::Metadata::Thin
                            };
                            (target == crate::Metadata::Thin || source == target)
                                && match (a.kind(), b.kind()) {
                                    (TyKind::Dynamic(x), TyKind::Dynamic(y)) => {
                                        crate::objects::same_principal(a, b)
                                            && y.auto_traits
                                                .iter()
                                                .all(|marker| x.auto_traits.contains(marker))
                                    }
                                    (_, TyKind::Dynamic(_)) => false,
                                    _ => true,
                                }
                        }
                        (TyKind::RawPtr(_, pointee), TyKind::Int(_)) => !self.is_unsized(pointee),
                        (TyKind::FnPtr(_), TyKind::Int(_)) => true,
                        (TyKind::FnPtr(_), TyKind::RawPtr(_, pointee)) => !self.is_unsized(pointee),
                        (TyKind::Int(_), TyKind::RawPtr(_, pointee)) => !self.is_unsized(pointee),
                        // A fieldless enum, to its discriminant.
                        (TyKind::Adt(adt, _), TyKind::Int(_)) => {
                            flux_solve::variants(self.sigs, from).is_some_and(|variants| {
                                variants.iter().all(|fields| fields.is_empty())
                            }) && flux_solve::traits::drop_impl(self.items, self.sigs, adt.strukt)
                                .is_none()
                        }
                        _ => from == to,
                    };
                    if !ok {
                        let message = if from.fn_sig().is_some() || to.fn_sig().is_some() {
                            "casts of function items and pointers are not supported yet".to_owned()
                        } else if let (TyKind::RawPtr(..), TyKind::RawPtr(_, b)) =
                            (from.kind(), to.kind())
                            && self.is_unsized(b)
                        {
                            format!("cannot cast thin pointer `{from}` to wide pointer `{to}`")
                        } else if let TyKind::Ref(..) = to.kind() {
                            // Not a coercion, and not a cast either.
                            format!("non-primitive cast: `{from}` as `{to}`")
                        } else if to == Ty::BOOL && from.is_pointer() {
                            format!("cannot cast `{from}` as `bool`")
                        } else if from.is_pointer() || to.is_pointer() {
                            format!("casting `{from}` as `{to}` is invalid")
                        } else if to == Ty::BOOL && (from.as_int().is_some() || from == Ty::CHAR) {
                            format!("cannot cast `{from}` as `bool`")
                        } else if to == Ty::CHAR && (from.as_int().is_some() || from == Ty::BOOL) {
                            format!("only `u8` can be cast as `char`, not `{from}`")
                        } else {
                            format!("non-primitive cast: `{from}` as `{to}`")
                        };
                        self.error(self.range(expr), message);
                    }
                }
                Deferred::VariadicArg { expr, ty } => {
                    let ty = self.resolve(ty, reported);
                    // C promotes narrower arguments to `int`, and rustc makes
                    // the caller write that conversion.
                    let cast_to = match ty.kind() {
                        TyKind::Int(int) if int.bits() < 32 => {
                            Some(if int.is_signed() { "c_int" } else { "c_uint" })
                        }
                        TyKind::Bool => Some("c_int"),
                        TyKind::Float(FloatTy::F32) => Some("c_double"),
                        TyKind::Int(int) if int.bits() == 128 => {
                            self.error(
                                self.range(expr),
                                format!("passing `{ty}` to a variadic function is not supported"),
                            );
                            None
                        }
                        _ => None,
                    };
                    // A reference to a sized value is a pointer, as a raw
                    // pointer is.
                    let ok = match ty.kind() {
                        TyKind::Ref(_, pointee) => !matches!(
                            pointee.kind(),
                            TyKind::Slice(_) | TyKind::Str | TyKind::CStr
                        ),
                        TyKind::Int(_)
                        | TyKind::Float(_)
                        | TyKind::Char
                        | TyKind::RawPtr(..)
                        | TyKind::Error
                        | TyKind::Never => true,
                        _ => false,
                    };
                    if let Some(cast_to) = cast_to {
                        self.error(
                            self.range(expr),
                            format!(
                                "can't pass `{ty}` to variadic function; cast it to `{cast_to}`"
                            ),
                        );
                    } else if let TyKind::FnDef(_) = ty.kind() {
                        self.error(
                            self.range(expr),
                            "can't pass a function item to a variadic function",
                        );
                    } else if !ok {
                        // rustc passes anything else as it is.
                        self.error(
                            self.range(expr),
                            format!("passing `{ty}` to a variadic function is not supported yet"),
                        );
                    }
                }
            }
        }
    }
}
