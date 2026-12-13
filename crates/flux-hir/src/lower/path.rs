//! Value, struct, variant, and qualified path resolution inside bodies.

use super::*;

impl<'a> Ctx<'a> {
    /// The generic arguments of a path to a struct, or to a variant if
    /// `is_enum`, which may follow the enum (`E::<T>::A`) or the variant
    /// (`E::A::<T>`). `Self` has none of its own.
    pub(super) fn variant_generics(
        &mut self,
        path: &Path,
        range: TextRange,
        is_enum: bool,
    ) -> Option<PathGenerics> {
        let last = path.segments.len() - 1;
        let is_self = |i: usize| {
            path.anchor == PathAnchor::Plain && path.segments.get(i) == Some(&kw::SelfUpper)
        };
        let (item, ty) = match (is_enum, last) {
            (true, 0) => (Some(0), None),
            (true, _) => (Some(last), Some(last - 1)),
            (false, _) => (Some(last), None),
        };
        let self_type = match (is_enum, last) {
            (true, 0) => false,
            (true, _) => is_self(last - 1),
            (false, _) => is_self(last),
        };
        let item = item.filter(|&i| !is_self(i));
        let ty = ty.filter(|&i| !is_self(i));
        // A type alias for the struct or enum: its arguments are the
        // alias's.
        let alias_len = match (is_enum, last) {
            (true, 0) => None,
            (true, _) => Some(last),
            (false, _) => Some(last + 1),
        };
        if let Some(len) = alias_len
            && let Some(alias) = self.alias_prefix(path, len, range)
        {
            // The alias's own arguments are in its type.
            let (item, ty) = if is_enum {
                (item, Some(len - 1))
            } else {
                (Some(len - 1), None)
            };
            let mut generics = self
                .path_generics(path, range, item, ty, Res::Err)
                .unwrap_or_default();
            if is_enum {
                generics.ty = None;
            } else {
                generics.item = None;
            }
            generics.alias = Some(alias);
            return Some(generics);
        }
        let mut generics = self.path_generics(path, range, item, ty, Res::Err);
        if self_type {
            generics.get_or_insert_default().self_type = true;
        }
        generics
    }

    /// Resolves a concrete associated record constructor in its impl scope.
    pub(super) fn self_associated_struct(&self, name: Symbol) -> Option<StructId> {
        let imp = &self.items.impls[self.owner?.as_impl()?];
        let ty = &imp.types.iter().find(|ty| ty.name == name)?.ty;
        let TypeRef::Path(path) = ty else { return None };
        if path.as_name() == Some(kw::SelfUpper) {
            return self.self_struct();
        }
        let target = match self.items.resolve(imp.module, path, Ns::Types) {
            Ok(Resolved::Def(Def::Struct(id)))
            | Err(ResolveError::Private {
                resolved: Resolved::Def(Def::Struct(id)),
                ..
            }) => Some(ImplTarget::Struct(id)),
            Ok(Resolved::Def(Def::TypeAlias(id)))
            | Err(ResolveError::Private {
                resolved: Resolved::Def(Def::TypeAlias(id)),
                ..
            }) => self.items.alias_target(id),
            _ => None,
        };
        match target {
            Some(ImplTarget::Struct(id)) => Some(id),
            _ => None,
        }
    }

    /// If the first `len` segments of `path` name a type alias, a type of
    /// the body for them, with the alias's generic arguments.
    pub(super) fn alias_prefix(
        &mut self,
        path: &Path,
        len: usize,
        range: TextRange,
    ) -> Option<TypeRefId> {
        if path.qself.is_some() || len == 0 || len > path.segments.len() {
            return None;
        }
        let prefix = Path {
            segments: path.segments[..len].into(),
            ranges: path.ranges[..len.min(path.ranges.len())].into(),
            args: path.args[..len.min(path.args.len())].into(),
            ..path.clone()
        };
        let associated = prefix.anchor == PathAnchor::Plain
            && prefix.segments.len() == 2
            && prefix.segments[0] == kw::SelfUpper
            && self.self_associated_struct(prefix.segments[1]).is_some();
        if !associated {
            let resolved = match self.items.resolve(self.module, &prefix, Ns::Types) {
                Ok(resolved) | Err(ResolveError::Private { resolved, .. }) => resolved,
                Err(_) => return None,
            };
            if !matches!(resolved, Resolved::Def(Def::TypeAlias(_))) {
                return None;
            }
        }
        let ty_range = TextRange::new(
            range.start(),
            path.range(len - 1, range).end().max(range.start()),
        );
        let ty = self.alloc_type(TypeRef::Path(prefix));
        self.source_map.types.insert(ty, ty_range);
        Some(ty)
    }

    /// The struct or variant a path in a pattern names, and the path.
    pub(super) fn resolve_struct(
        &mut self,
        path: Option<ast::Path<'_>>,
        range: TextRange,
        record: bool,
    ) -> Option<(StructId, u32, Path)> {
        let range = path.map_or(range, |p| p.syntax().text_range());
        let path = path.and_then(|p| self.lower_body_path(p))?;
        path.reject_bindings(&mut self.diagnostics);
        let (strukt, variant) = self.resolve_struct_path(&path, range, record)?;
        Some((strukt, variant, path))
    }

    pub(super) fn resolve_pattern_variant(
        &mut self,
        node: Option<ast::Path<'_>>,
        record: bool,
    ) -> Option<(PatternVariant, Path)> {
        let node = node?;
        let range = node.syntax().text_range();
        let path = self.lower_body_path(node)?;
        path.reject_bindings(&mut self.diagnostics);
        if let Ok(Resolved::TypeRelative(last)) = self.items.resolve(self.module, &path, Ns::Values)
            && last + 1 == path.segments.len()
            && let Some(owner) = self.alias_prefix(&path, last, range)
        {
            if let Some(args) = path.args(last) {
                self.error(
                    args.range,
                    "generic arguments are not allowed on this variant",
                );
            }
            let name = path.segments[last];
            return Some((PatternVariant::Projected(owner, name), path));
        }
        let (strukt, variant) = self.resolve_struct_path(&path, range, record)?;
        Some((PatternVariant::Nominal(strukt, variant), path))
    }

    /// The struct, or the enum and variant, a path in a struct
    /// expression or pattern (with braces if `record`) names.
    pub(super) fn resolve_struct_path(
        &mut self,
        path: &Path,
        range: TextRange,
        record: bool,
    ) -> Option<(StructId, u32)> {
        let found = self.resolve_struct_or_enum(path, range, record)?;
        match found {
            Ok(variant) => Some(variant),
            Err(e) => {
                let message = format!(
                    "expected struct, variant or union type, found enum `{}`",
                    if path.as_name() == Some(kw::SelfUpper) {
                        kw::SelfUpper
                    } else {
                        self.items.structs[e].name
                    }
                );
                self.error(range, message);
                None
            }
        }
    }

    /// What a struct path names: a struct or variant, or an enum (`Err`).
    pub(super) fn resolve_struct_or_enum(
        &mut self,
        path: &Path,
        range: TextRange,
        record: bool,
    ) -> Option<Result<(StructId, u32), StructId>> {
        if path.segments.is_empty() {
            self.error_module_path(path, range, |name| {
                if record {
                    format!("expected struct, variant or union type, found module `{name}`")
                } else {
                    format!("cannot find tuple struct or tuple variant `{name}` in this scope")
                }
            });
            return None;
        }
        let found = |items: &ItemTree, strukt: StructId| {
            if items.structs[strukt].is_enum() {
                Err(strukt)
            } else {
                Ok((strukt, 0))
            }
        };
        // `Self::A`: a variant of the enum this block is for.
        if path.anchor == PathAnchor::Plain
            && path.segments.len() == 2
            && path.segments[0] == kw::SelfUpper
            && self.in_impl
        {
            let name = path.segments[1];
            if record
                && !self
                    .self_struct()
                    .is_some_and(|id| self.items.structs[id].variant_named(name).is_some())
                && let Some(id) = self.self_associated_struct(name)
            {
                return Some(found(self.items, id));
            }
            let e = self.self_struct()?;
            return match self.items.structs[e].variant_named(name) {
                Some(v) => Some(Ok((e, v))),
                None => {
                    self.no_variant(e, name, path.range(1, range), record);
                    None
                }
            };
        }
        // `E::Z`, where `E` has no variant `Z`.
        if path.segments.len() >= 2 {
            let last = path.segments.len() - 1;
            let prefix = Path {
                segments: path.segments[..last].into(),
                ranges: path.ranges[..last.min(path.ranges.len())].into(),
                args: path.args[..last.min(path.args.len())].into(),
                ..path.clone()
            };
            let prefix_struct = match self.items.resolve(self.module, &prefix, Ns::Types) {
                Ok(Resolved::Def(Def::Struct(e))) => Some(e),
                Ok(Resolved::Def(Def::TypeAlias(a))) => match self.items.alias_target(a) {
                    Some(ImplTarget::Struct(e)) => Some(e),
                    _ => None,
                },
                _ => None,
            };
            if let Some(e) = prefix_struct
                && self.items.structs[e].is_enum()
                && self.items.structs[e]
                    .variant_named(path.segments[last])
                    .is_none()
            {
                self.no_variant(e, path.segments[last], path.range(last, range), record);
                return None;
            }
        }
        // An unqualified tuple constructor is in the value namespace. A
        // generic type parameter with the same name cannot shadow it.
        if path.anchor == PathAnchor::Plain
            && (record || path.segments.len() > 1)
            && self.is_generic_param(path.segments[0])
        {
            let message = match path.segments.len() {
                1 => format!(
                    "expected struct, variant or union type, found type parameter `{}`",
                    path.segments[0]
                ),
                _ => "ambiguous associated type".to_owned(),
            };
            self.error(range, message);
            return None;
        }
        if path.as_name() == Some(kw::SelfUpper) {
            if !self.in_impl {
                self.error(
                    range,
                    "cannot find struct, variant or union type `Self` in this scope",
                );
            }
            return self.self_struct().map(|s| found(self.items, s));
        }
        let mut resolved = self.items.resolve(
            self.module,
            path,
            if record { Ns::Types } else { Ns::Values },
        );
        // Keep diagnostics for type-only names, without bypassing a private
        // tuple constructor or replacing a value binding with a type binding.
        if !record && matches!(resolved, Err(ResolveError::NotFound { .. })) {
            match self.items.resolve(self.module, path, Ns::Types) {
                Ok(ty @ Resolved::Def(Def::TypeAlias(_))) => resolved = Ok(ty),
                Ok(ty @ Resolved::Def(Def::Struct(id)))
                    if self.items.structs[id].kind == StructKind::Record =>
                {
                    resolved = Ok(ty)
                }
                Ok(ty @ Resolved::Def(Def::Variant(id, variant)))
                    if self.items.structs[id].variant(variant).kind == StructKind::Record =>
                {
                    resolved = Ok(ty)
                }
                _ => {}
            }
        }
        match self.reported(resolved, path, range) {
            Ok(Resolved::Def(Def::Struct(strukt))) => Some(found(self.items, strukt)),
            Ok(Resolved::Def(Def::Variant(e, v))) => Some(Ok((e, v))),
            // A struct with braces may be named through an alias, a tuple
            // or unit struct's constructor may not.
            Ok(Resolved::Def(Def::TypeAlias(a))) if record => match self.items.alias_target(a) {
                Some(ImplTarget::Struct(strukt)) => Some(found(self.items, strukt)),
                _ => {
                    let last = path.segments.len() - 1;
                    let message = format!(
                        "expected struct, variant or union type, found type alias `{}`",
                        path.segments[last]
                    );
                    self.error(path.range(last, range), message);
                    None
                }
            },
            Ok(Resolved::Def(Def::Module(m))) => {
                let last = path.segments.len() - 1;
                let message = format!(
                    "expected struct, variant or union type, found module `{}`",
                    self.items.modules[m].name
                );
                self.error(path.range(last, range), message);
                None
            }
            Err(e @ ResolveError::Failed { .. }) => {
                let ResolveError::Failed { message, .. } = &e else {
                    unreachable!()
                };
                self.error(e.range(path, range), message.clone());
                None
            }
            Ok(Resolved::Def(Def::TypeAlias(_))) => {
                let last = path.segments.len() - 1;
                let message = format!(
                    "cannot find tuple struct or tuple variant `{}` in this scope",
                    path.segments[last]
                );
                self.error(path.range(last, range), message);
                None
            }
            // A name whose import failed, which was reported there.
            Err(ResolveError::Reported) => None,
            result => {
                let segment = match &result {
                    Err(e) => e.segment(),
                    Ok(_) => path.segments.len() - 1,
                };
                let place = match result {
                    Err(ResolveError::NotFound {
                        module: Some(module),
                        ..
                    }) => self.items.in_module(module),
                    _ => "this scope".to_owned(),
                };
                let name = path.segments[segment];
                self.error(
                    path.range(segment, range),
                    format!("cannot find struct, variant or union type `{name}` in {place}"),
                );
                None
            }
        }
    }

    /// Reports that `strukt`, an enum `Self` or a path names, has no
    /// variant `name`, as rustc does for a path with braces after it
    /// (`record`) or without.
    pub(super) fn no_variant(
        &mut self,
        strukt: StructId,
        name: Symbol,
        at: TextRange,
        record: bool,
    ) {
        let data = &self.items.structs[strukt];
        let what = if data.is_enum() { "enum" } else { "struct" };
        let message = if record {
            format!("no variant named `{name}` found for {what} `{}`", data.name)
        } else {
            format!(
                "no variant, associated function, or constant named `{name}` found for {what} `{}` in the current scope",
                data.name
            )
        };
        self.error(at, message);
    }

    /// A path expression, called if `call` is the call's range.
    pub(super) fn lower_path_expr(
        &mut self,
        path: ast::PathExpr<'_>,
        call: Option<TextRange>,
    ) -> ExprId {
        self.lower_value_path(path.path(), path.syntax().text_range(), call)
    }

    /// A path in the value namespace, at `range`, as a `Path` expression.
    pub(super) fn lower_value_path(
        &mut self,
        path: Option<ast::Path<'_>>,
        range: TextRange,
        call: Option<TextRange>,
    ) -> ExprId {
        let segment = path
            .filter(|p| p.qualifier().is_some())
            .and_then(|p| p.segment()?.name_ref())
            .map(|n| n.syntax().text_range());
        let (res, generics) = self.resolve_path(path, range, call);
        let id = self.alloc_expr(Expr::Path(res), range);
        if let Some(generics) = generics {
            self.generic_args.insert(id, generics);
        }
        if let Some(segment) = segment {
            self.source_map.segments.insert(id, segment);
        }
        id
    }

    /// Reports `path`, a lone `crate` or `super`, where it cannot name a
    /// module. `message` makes the error from the path's text.
    pub(super) fn error_module_path(
        &mut self,
        path: &Path,
        range: TextRange,
        message: impl FnOnce(&str) -> String,
    ) {
        let message = match self.items.resolve(self.module, path, Ns::Types) {
            Err(ResolveError::Failed { message, .. }) => message.to_string(),
            _ => message(path.to_string().trim_end_matches("::")),
        };
        self.error(range, message);
    }

    /// A path expression's meaning and generic arguments.
    pub(super) fn resolve_path(
        &mut self,
        path: Option<ast::Path<'_>>,
        range: TextRange,
        call: Option<TextRange>,
    ) -> (Res, Option<PathGenerics>) {
        self.path_ctxt = path.map_or(0, |p| p.syntax().ctxt());
        // Most paths are one token naming a local, and need no `Path`.
        if let Some(path) = path.filter(|p| p.syntax().tokens().len() == 1)
            && let Some(name) = path.segment().and_then(|s| s.name_ref())
            && let Some(binding) = self.lookup_local(Symbol::intern(name.text()), self.path_ctxt)
        {
            return (Res::Local(binding), None);
        }
        let Some(path) = path.and_then(|p| self.lower_body_path(p)) else {
            return (Res::Err, None);
        };
        if path.segments.is_empty() {
            let what = if call.is_some() { "function" } else { "value" };
            self.error_module_path(&path, range, |name| {
                format!("cannot find {what} `{name}` in this scope")
            });
            return (Res::Err, None);
        }
        path.reject_bindings(&mut self.diagnostics);
        if let Some(candidate) = self.qualified_variant_path(&path) {
            if let Some(args) = path
                .args(0)
                .filter(|args| !args.types.is_empty() || !args.lifetimes.is_empty())
            {
                self.error(args.range, "type arguments are not allowed on this type");
            }
            let res = self.resolve_value(&candidate, range, call);
            let qself = path.qself.as_ref().expect("qualified constructor");
            let written = self.alloc_type(qself.ty.clone());
            self.source_map.types.insert(written, qself.ty_range);
            return (
                res,
                Some(PathGenerics {
                    qualified_constructor: Some(written),
                    ..PathGenerics::default()
                }),
            );
        }
        let res = self.resolve_value(&path, range, call);
        let last = path.segments.len() - 1;
        let (item, ty) = match res {
            Res::Assoc { .. } if path.qself.is_none() && last > 0 => (Some(last), Some(last - 1)),
            Res::Assoc { .. } => (Some(last), None),
            Res::Function(f) if self.items.functions[f].owner.is_some() && last > 0 => {
                (Some(last), Some(last - 1))
            }
            Res::Function(_) | Res::Struct(_) => (Some(last), None),
            Res::Variant(..) if last > 0 => (Some(last), Some(last - 1)),
            Res::Variant(..) => (Some(last), None),
            Res::Const(c) if self.items.consts[c].owner.is_some() && last > 0 => {
                (None, Some(last - 1))
            }
            Res::Local(_) | Res::Const(_) | Res::Static(_) | Res::ConstParam(_) => (None, None),
            Res::Err => return (res, None),
        };
        // `Self` has no generic arguments of its own.
        let is_self = |i: usize| {
            path.anchor == PathAnchor::Plain && i == 0 && path.segments[0] == kw::SelfUpper
        };
        let self_type = match res {
            Res::Struct(_) => item.is_some_and(is_self),
            _ => ty.is_some_and(is_self),
        };
        let ty = ty.filter(|&i| !is_self(i));
        let item = item.filter(|&i| !is_self(i));
        // A variant through a type alias, `A::V`: the alias's arguments.
        if let Res::Variant(..) = res
            && last > 0
            && let Some(alias) = self.alias_prefix(&path, last, range)
        {
            let mut generics = self
                .path_generics(&path, range, item, ty, res)
                .unwrap_or_default();
            generics.ty = None;
            generics.alias = Some(alias);
            return (res, Some(generics));
        }
        // A constant has no generic parameters.
        let last_args = path.args(last).filter(|_| matches!(res, Res::Const(_)));
        if let Some(args) = last_args {
            let got = args.types.len();
            let (s, verb) = if got == 1 { ("", "was") } else { ("s", "were") };
            let what = match res {
                Res::Const(c) if self.items.consts[c].owner.is_some() => "associated constant",
                _ => "constant",
            };
            self.error(
                path.range(last, range),
                format!(
                    "{what} takes 0 generic arguments but {got} generic argument{s} {verb} supplied"
                ),
            );
        }
        let mut generics = self.path_generics(&path, range, item, ty, res);
        if self_type {
            generics.get_or_insert_default().self_type = true;
        }
        if path.qself.is_some() && path.segments.len() == 1 && matches!(res, Res::Assoc { .. }) {
            generics.get_or_insert_default().qualified = true;
        }
        // `<T as Tr<A>>::f`: the trait's arguments.
        if let Res::Assoc {
            trait_: Some(_), ..
        } = res
            && let Some(trait_path) = path.qself.as_ref().and_then(|q| q.trait_.as_ref())
        {
            let last = trait_path.segments.len().saturating_sub(1);
            for (i, args) in trait_path.args.iter().enumerate() {
                let Some(args) = args else {
                    continue;
                };
                if i == last {
                    let segment = trait_path.range(i, range);
                    generics.get_or_insert_default().ty = Some(self.segment_args(segment, args));
                } else {
                    let name = trait_path.segments[i];
                    let at = args.ranges.first().copied().unwrap_or(args.range);
                    self.error(
                        at,
                        format!("type arguments are not allowed on module `{name}`"),
                    );
                }
            }
        }
        (res, generics)
    }

    /// A value constructor `<E<Args>>::Variant` names the same variant and
    /// owner arguments as an ordinary path. Keep trait-qualified and other
    /// type-relative paths for associated-item resolution.
    pub(super) fn qualified_variant_path(&self, path: &Path) -> Option<Path> {
        let qself = path.qself.as_ref()?;
        let TypeRef::Path(prefix) = &qself.ty else {
            return None;
        };
        if qself.trait_.is_some() || prefix.qself.is_some() || path.segments.len() != 1 {
            return None;
        }
        let last = prefix.segments.len();
        let candidate = Path {
            segments: prefix
                .segments
                .iter()
                .chain(&path.segments)
                .copied()
                .collect(),
            ranges: (0..last)
                .map(|i| prefix.range(i, qself.ty_range))
                .chain(path.ranges.iter().copied())
                .collect(),
            args: Box::default(),
            ..prefix.clone()
        };
        matches!(
            self.items.resolve(self.module, &candidate, Ns::Values),
            Ok(Resolved::Def(Def::Variant(..)))
                | Err(ResolveError::Private {
                    resolved: Resolved::Def(Def::Variant(..)),
                    ..
                })
        )
        .then_some(candidate)
    }

    /// The generic arguments of `path`, which resolved to `res`, after its
    /// `item` and `ty` segments, reporting any after other segments.
    pub(super) fn path_generics(
        &mut self,
        path: &Path,
        range: TextRange,
        item: Option<usize>,
        ty: Option<usize>,
        res: Res,
    ) -> Option<PathGenerics> {
        if path.args.is_empty() {
            return None;
        }
        let mut generics = PathGenerics::default();
        for (i, args) in path.args.iter().enumerate() {
            let Some(args) = args else {
                continue;
            };
            let segment = path.range(i, range);
            if Some(i) == item {
                generics.item = Some(self.segment_args(segment, args));
            } else if Some(i) == ty {
                generics.ty = Some(self.segment_args(segment, args));
            } else {
                let name = path.segments[i];
                let last = i + 1 == path.segments.len();
                let what = match res {
                    // Reported with the constant's arguments.
                    Res::Const(_) if last => continue,
                    Res::Struct(_) if last && name == kw::SelfUpper => {
                        "self constructor".to_owned()
                    }
                    _ if name == kw::SelfUpper => "self type".to_owned(),
                    Res::Local(_) => "local variable".to_owned(),
                    _ if crate::is_primitive(name) && i + 2 == path.segments.len() => {
                        format!("builtin type `{name}`")
                    }
                    _ => format!("module `{name}`"),
                };
                let at = args.ranges.first().copied().unwrap_or(args.range);
                self.error(at, format!("type arguments are not allowed on {what}"));
            }
        }
        (generics.item.is_some() || generics.ty.is_some()).then_some(generics)
    }

    /// Generic arguments in an expression, as types of the body.
    pub(super) fn segment_args(&mut self, segment: TextRange, args: &GenericArgs) -> SegmentArgs {
        let types = args
            .types
            .iter()
            .zip(&args.ranges)
            .map(|(ty, &range)| {
                let id = self.alloc_type(ty.clone());
                self.source_map.types.insert(id, range);
                id
            })
            .collect();
        SegmentArgs {
            segment,
            range: args.range,
            lifetimes: args.lifetimes.clone(),
            types,
        }
    }

    /// A path in the value namespace: a local, a function, an associated
    /// function, or a tuple or unit struct. `call` is the call's range if
    /// it is called, which changes rustc's messages.
    pub(super) fn resolve_value(
        &mut self,
        path: &Path,
        range: TextRange,
        call: Option<TextRange>,
    ) -> Res {
        if let Some(name) = path.as_name() {
            if let Some(binding) = self.lookup_local(name, self.path_ctxt) {
                return Res::Local(binding);
            }
            if self.is_const_param(name) {
                return Res::ConstParam(name);
            }
            if name == kw::SelfLower {
                self.error(range, "cannot find value `self` in this scope");
                return Res::Err;
            }
            if name == kw::SelfUpper {
                let Some(strukt) = self.self_type(range) else {
                    return Res::Err;
                };
                if self.items.structs[strukt].is_enum() {
                    self.error(
                        range,
                        "the `Self` constructor can only be used with tuple or unit structs",
                    );
                    return Res::Err;
                }
                if self.items.structs[strukt].kind == StructKind::Record {
                    self.error(
                        range,
                        "the `Self` constructor can only be used with tuple or unit structs",
                    );
                    return Res::Err;
                }
                return Res::Struct(strukt);
            }
        }
        if path.qself.is_some() {
            return self.resolve_qualified(path, range);
        }
        // A trait implementation's concrete enum variants still resolve in
        // the item namespace, including its privacy and availability checks.
        let concrete_self_variant = path.anchor == PathAnchor::Plain
            && path.segments.len() == 2
            && path.segments[0] == kw::SelfUpper
            && self.self_target.is_some_and(|target| {
                matches!(target, ImplTarget::Struct(strukt)
                    if self.items.structs[strukt].variant_named(path.segments[1]).is_some())
            });
        // `T::f`, and `Self::f` in a trait or a trait's block: an item of
        // a trait, or of `Self`'s type, that type checking finds.
        if path.anchor == PathAnchor::Plain
            && path.segments.len() > 1
            && (self.is_generic_param(path.segments[0])
                || (path.segments[0] == kw::SelfUpper
                    && self.self_is_any
                    && !concrete_self_variant))
        {
            if path.segments.len() > 3 {
                self.unsupported(path.range(1, range), "associated types of associated types");
                return Res::Err;
            }
            return self.type_relative(path, path.segments.len() - 1, range);
        }
        // `Self::f`: an associated function of this block's type.
        let resolved = match (path.anchor, path.segments.first()) {
            (PathAnchor::Plain, Some(&first))
                if first == kw::SelfUpper && path.segments.len() > 1 =>
            {
                match self.self_target {
                    Some(target) => {
                        self.items
                            .resolve_assoc(self.module, target, path, 1, Ns::Values)
                    }
                    None => {
                        if !self.in_impl {
                            self.error(path.range(0, range), "cannot find `Self` in this scope");
                        }
                        return Res::Err;
                    }
                }
            }
            _ => self.items.resolve(self.module, path, Ns::Values),
        };
        // Modules may coexist with primitive types. A bare primitive prefix
        // can still name its associated items when module lookup finds none;
        // qualified paths and renamed module bindings remain module-only.
        let resolved = if path.anchor == PathAnchor::Plain
            && path.segments.len() == 2
            && crate::is_primitive(path.segments[0])
            && matches!(
                resolved,
                Err(ResolveError::NotFound { .. } | ResolveError::Failed { .. })
            )
            && matches!(
                self.items.lookup(self.module, path.segments[0], Ns::Types),
                Some(Resolved::Def(Def::Module(_)))
            ) {
            self.items.resolve_assoc(
                self.module,
                ImplTarget::Primitive(path.segments[0]),
                path,
                1,
                Ns::Values,
            )
        } else {
            resolved
        };
        match self.reported(resolved, path, range) {
            Ok(Resolved::TypeRelative(index)) => self.type_relative(path, index, range),
            Ok(Resolved::TraitItem(t, _)) => Res::Assoc {
                ty: None,
                trait_: Some(t),
                name: path.segments[path.segments.len() - 1],
            },
            Ok(Resolved::Def(Def::Function(f)) | Resolved::Assoc(f)) => Res::Function(f),
            Ok(Resolved::Def(Def::Const(c)) | Resolved::AssocConst(c)) => Res::Const(c),
            Ok(Resolved::Def(Def::Static(c))) => Res::Static(c),
            Ok(Resolved::Def(Def::Variant(e, v))) => Res::Variant(e, v),
            Ok(Resolved::Def(Def::Struct(strukt))) if self.items.structs[strukt].is_enum() => {
                self.error(
                    range,
                    format!(
                        "expected value, found enum `{}`",
                        path.segments[path.segments.len() - 1]
                    ),
                );
                Res::Err
            }
            Ok(Resolved::Def(Def::Struct(strukt))) => {
                let s = &self.items.structs[strukt];
                let private = s.kind == StructKind::Tuple
                    && s.fields
                        .iter()
                        .any(|f| !self.items.is_visible(f.vis, self.module));
                if private {
                    let last = path.segments.len() - 1;
                    let message = format!("tuple struct constructor `{}` is private", s.name);
                    self.error(path.range(last, range), message);
                }
                Res::Struct(strukt)
            }
            Ok(Resolved::SelfType) => self.resolve_value(&Path::single(kw::SelfUpper), range, call),
            Ok(_) => {
                self.unsupported(range, "paths like this");
                Res::Err
            }
            Err(e @ ResolveError::Failed { .. }) => {
                let ResolveError::Failed { message, .. } = &e else {
                    unreachable!()
                };
                self.error(e.range(path, range), message.clone());
                Res::Err
            }
            Err(ResolveError::Private { .. } | ResolveError::Reported) => Res::Err,
            Err(ResolveError::NotFound {
                module: None,
                segment: 0,
            }) if path.as_name().is_some_and(|name| self.outer_local(name)) => {
                let message = if self.place.is_some_and(|p| p.function.is_none()) {
                    "attempt to use a non-constant value in a constant"
                } else {
                    "can't capture dynamic environment in a fn item"
                };
                self.error(range, message);
                Res::Err
            }
            Err(ResolveError::NotFound { segment, module }) => {
                // A struct with named fields is only in the type namespace,
                // so is a variant with them.
                let in_types = self.items.resolve(self.module, path, Ns::Types);
                if let Ok(Resolved::Def(Def::Variant(..))) = in_types {
                    self.error(
                        range,
                        format!("expected value, found struct variant `{path}`"),
                    );
                    return Res::Err;
                }
                let is_struct = matches!(in_types, Ok(Resolved::Def(Def::Struct(_))));
                let is_alias = matches!(in_types, Ok(Resolved::Def(Def::TypeAlias(_))));
                let name = path.segments[segment];
                let place = match module {
                    // rustc's wording for `self::f`.
                    Some(_) if path.anchor == PathAnchor::SelfModule && segment == 0 => {
                        "module `self`".to_owned()
                    }
                    Some(module) => self.items.in_module(module),
                    None => "this scope".to_owned(),
                };
                let (message, range) = match call {
                    // rustc reports the whole call for a struct called like
                    // a function.
                    Some(call) if is_struct => (
                        format!(
                            "cannot find function, tuple struct or tuple variant `{name}` in {place}"
                        ),
                        call,
                    ),
                    Some(_) if is_alias => (
                        format!(
                            "cannot find function, tuple struct or tuple variant `{name}` in {place}"
                        ),
                        path.range(segment, range),
                    ),
                    Some(_) => (
                        format!("cannot find function `{name}` in {place}"),
                        path.range(segment, range),
                    ),
                    None => (
                        format!("cannot find value `{name}` in {place}"),
                        path.range(segment, range),
                    ),
                };
                self.error(range, message);
                Res::Err
            }
        }
    }

    /// Whether `name` is a local of a function this item is declared in
    /// (a parameter, or a binding before the item), which it cannot use.
    pub(super) fn outer_local(&self, name: Symbol) -> bool {
        let Some(place) = self.place else {
            return false;
        };
        let mut module = Some(self.module);
        let mut seen: Vec<FunctionId> = Vec::new();
        let mut anon_in = self.anon_in;
        while let Some(m) = module {
            let outer = match anon_in.take() {
                Some(f) => f,
                None => {
                    let data = &self.items.modules[m];
                    module = data.parent;
                    let Some(outer) = data.block.and_then(|b| b.function) else {
                        continue;
                    };
                    outer
                }
            };
            if Some(outer) == place.function || seen.contains(&outer) {
                continue;
            }
            seen.push(outer);
            let function = &self.items.functions[outer];
            if function.loc.file != place.file {
                continue;
            }
            let mut names = Vec::new();
            visible_bindings(place.tree.node(function.node), place.item_start, &mut names);
            let is_self = name == kw::SelfLower && function.has_self;
            if is_self || names.iter().any(|n| *n == name.as_str()) {
                return true;
            }
        }
        false
    }

    /// `T::f`, where the segments before `index` name a type `T`, and
    /// segment `index` is the last.
    pub(super) fn type_relative(&mut self, path: &Path, index: usize, range: TextRange) -> Res {
        let prefix = Path {
            segments: path.segments[..index].into(),
            ranges: path.ranges[..index.min(path.ranges.len())].into(),
            args: path.args[..index.min(path.args.len())].into(),
            ..path.clone()
        };
        let ty_range = TextRange::new(
            range.start(),
            path.range(index - 1, range).end().max(range.start()),
        );
        let ty = self.alloc_type(TypeRef::Path(prefix));
        self.source_map.types.insert(ty, ty_range);
        Res::Assoc {
            ty: Some(ty),
            trait_: None,
            name: path.segments[index],
        }
    }

    /// `<T as Tr>::f` or `<T>::f`.
    pub(super) fn resolve_qualified(&mut self, path: &Path, range: TextRange) -> Res {
        let qself = path.qself.as_ref().expect("a qualified path");
        if path.segments.len() == 2 {
            return self.type_relative(path, 1, range);
        }
        if path.segments.len() != 1 {
            self.unsupported(path.range(0, range), "associated types of associated types");
            return Res::Err;
        }
        let name = path.segments[0];
        let trait_ = match &qself.trait_ {
            None => None,
            Some(trait_path) => {
                let bound = Bound {
                    bound_lifetimes: Box::default(),
                    path: trait_path.clone(),
                    range: qself.range,
                };
                let (t, e) = self.items.resolve_trait(self.module, &bound);
                if let Some((at, message)) = e {
                    self.error(at, message);
                }
                let Some(t) = t else {
                    return Res::Err;
                };
                let data = &self.items.traits[t];
                if data.value(self.items, name).is_none() {
                    let message = format!(
                        "cannot find method or associated constant `{name}` in trait `{}`",
                        data.name
                    );
                    self.error(path.range(0, range), message);
                    return Res::Err;
                }
                Some(t)
            }
        };
        let ty = self.alloc_type(qself.ty.clone());
        self.source_map.types.insert(ty, qself.ty_range);
        Res::Assoc {
            ty: Some(ty),
            trait_,
            name,
        }
    }

    /// A tuple struct's constructor is private wherever any of its fields
    /// is.
    pub(super) fn check_constructor_privacy(
        &mut self,
        strukt: StructId,
        path: Option<ast::Path<'_>>,
        range: TextRange,
    ) {
        let s = &self.items.structs[strukt];
        if s.kind == StructKind::Tuple
            && s.fields
                .iter()
                .any(|f| !self.items.is_visible(f.vis, self.module))
        {
            let message = format!("tuple struct constructor `{}` is private", s.name);
            let range = path
                .and_then(|p| p.segment())
                .and_then(|s| s.name_ref())
                .map_or(range, |n| n.syntax().text_range());
            self.error(range, message);
        }
    }

    /// Reports a private item in `path` and carries on with it, as rustc
    /// does.
    pub(super) fn reported(
        &mut self,
        result: Result<Resolved, ResolveError>,
        path: &Path,
        range: TextRange,
    ) -> Result<Resolved, ResolveError> {
        match result {
            Err(e @ ResolveError::Private { .. }) => {
                let ResolveError::Private {
                    message, resolved, ..
                } = &e
                else {
                    unreachable!()
                };
                self.error(e.range(path, range), message.clone());
                Ok(*resolved)
            }
            result => result,
        }
    }

    /// The struct `Self` names here, as a value.
    pub(super) fn self_type(&mut self, range: TextRange) -> Option<StructId> {
        if !self.in_impl {
            self.error(range, "cannot find value `Self` in this scope");
        }
        self.self_struct()
    }

    pub(super) fn self_struct(&self) -> Option<StructId> {
        match self.self_target {
            Some(ImplTarget::Struct(strukt)) => Some(strukt),
            _ => None,
        }
    }

    /// A name in the value namespace.
    pub(super) fn resolve_name(&mut self, name: Symbol, range: TextRange) -> Res {
        self.resolve_value(&Path::single(name), range, None)
    }
}
