//! Prints HIR as Rust-like text for snapshot tests: every binary and unary
//! expression in parentheses, locals as `name@index`, and loops numbered
//! so that `break#3` names the `loop#3` it leaves.

use std::fmt::Write;

use flux_syntax::ast::{ArithOp, BinaryOp, CmpOp, LogicOp, UnaryOp};

use crate::{
    AsmOptions, AsmTemplatePiece, Body, Diagnostic, Discriminant, Expr, ExprId, Function, Hir,
    Literal, LoopSource, Pat, PatId, PathGenerics, RecordTarget, Res, Stmt, StructKind, TypeRef,
    VariantPatternFields,
};

pub(crate) fn file(hir: &Hir) -> String {
    let mut out = String::new();
    let items = &hir.items;
    for s in items
        .structs
        .values()
        .filter(|s| items.in_main_crate(s.loc.module))
    {
        let fields: Vec<String> = s
            .fields
            .iter()
            .map(|f| match s.kind {
                StructKind::Tuple => type_ref(&f.ty),
                _ => format!("{}: {}", f.name, type_ref(&f.ty)),
            })
            .collect();
        let fields = fields.join(", ");
        let (name, generics, bounds) = (s.name, &s.generics, where_clause(&s.generics));
        if s.repr_align > 1 {
            write!(out, "#[repr(align({}))] ", s.repr_align).unwrap();
        }
        if let Some(variants) = &s.variants {
            let variants: Vec<String> = variants
                .iter()
                .map(|v| {
                    let fields: Vec<String> = v
                        .fields
                        .iter()
                        .map(|f| match v.kind {
                            StructKind::Tuple => type_ref(&f.ty),
                            _ => format!("{}: {}", f.name, type_ref(&f.ty)),
                        })
                        .collect();
                    let fields = fields.join(", ");
                    let fields = match v.kind {
                        StructKind::Record => format!(" {{ {fields} }}"),
                        StructKind::Tuple => format!("({fields})"),
                        StructKind::Unit => String::new(),
                    };
                    let discriminant = match v.discriminant {
                        Discriminant::Value(value) => value.to_string(),
                        // The variant's own expression, or the variant's
                        // whose expression it counts from.
                        Discriminant::Const { konst, offset } => {
                            let (_, written) = items.consts[konst]
                                .discriminant
                                .expect("discriminants' constants");
                            if offset > 0 {
                                format!("{} + {offset}", variants[written as usize].name)
                            } else if let Some((body, _)) = hir.const_body(konst) {
                                let mut out = String::new();
                                Printer {
                                    hir,
                                    body,
                                    out: &mut out,
                                    indent: 0,
                                }
                                .expr(body.root);
                                out
                            } else {
                                "<error>".to_owned()
                            }
                        }
                    };
                    format!("{}{fields} = {discriminant}", v.name)
                })
                .collect();
            let repr = s.repr.map_or(String::new(), |r| format!("#[repr({r})] "));
            writeln!(
                out,
                "{repr}enum {name}{generics}{bounds} {{ {} }}\n",
                variants.join(", ")
            )
            .unwrap();
            continue;
        }
        match s.kind {
            StructKind::Record => writeln!(
                out,
                "{} {name}{generics}{bounds} {{ {fields} }}",
                if s.is_union { "union" } else { "struct" }
            ),
            StructKind::Tuple => writeln!(out, "struct {name}{generics}({fields}){bounds};"),
            StructKind::Unit => writeln!(out, "struct {name}{generics}{bounds};"),
        }
        .unwrap();
        out.push('\n');
    }
    for a in items
        .type_aliases
        .values()
        .filter(|a| items.in_main_crate(a.loc.module))
    {
        let (name, generics, bounds) = (a.name, &a.generics, where_clause(&a.generics));
        writeln!(
            out,
            "type {name}{generics}{bounds} = {};\n",
            type_ref(&a.ty)
        )
        .unwrap();
    }
    for t in items
        .traits
        .values()
        .filter(|t| items.in_main_crate(t.loc.module))
    {
        let unsafety = if t.is_unsafe { "unsafe " } else { "" };
        write!(out, "{unsafety}trait {}{}", t.name, t.generics).unwrap();
        let supertraits: Vec<String> = t.supertraits.iter().map(|b| b.path.to_string()).collect();
        if !supertraits.is_empty() {
            write!(out, ": {}", supertraits.join(" + ")).unwrap();
        }
        writeln!(out, "{};\n", where_clause(&t.generics)).unwrap();
    }
    for imp in items
        .impls
        .values()
        .filter(|i| items.in_main_crate(i.module))
    {
        let unsafety = if imp.is_unsafe { "unsafe " } else { "" };
        write!(out, "{unsafety}impl{} ", imp.generics).unwrap();
        if let Some(t) = &imp.trait_ref {
            write!(out, "{} for ", t.path).unwrap();
        }
        writeln!(out, "{}{};\n", imp.self_ty, where_clause(&imp.generics)).unwrap();
    }
    let functions = items
        .functions
        .iter()
        .filter(|(_, f)| items.in_main_crate(f.loc.module) && f.ctor.is_none());
    for (id, function) in functions {
        match hir.bodies.get(id) {
            Some((body, _)) => {
                let mut p = Printer {
                    hir,
                    body,
                    out: &mut out,
                    indent: 0,
                };
                p.function(function);
            }
            None => {
                let mut params: Vec<String> =
                    function.params.iter().map(|p| type_ref(&p.ty)).collect();
                if function.is_variadic {
                    params.push("...".to_owned());
                }
                let unsafety = if function.is_unsafe { "unsafe " } else { "" };
                let external = if function.is_extern { "extern " } else { "" };
                writeln!(
                    out,
                    "{unsafety}{external}fn {}({}) -> {};",
                    function.name,
                    params.join(", "),
                    type_ref(&function.ret)
                )
                .unwrap();
            }
        }
        out.push('\n');
    }
    write_diagnostics(&mut out, hir, &hir.diagnostics);
    out
}

/// `error 12..34: message`, with the file's number for files other than
/// the program's root.
pub(crate) fn write_diagnostics(out: &mut String, hir: &Hir, diagnostics: &[Diagnostic]) {
    let items = &hir.items;
    let root = items.modules[items.module_of(items.main_crate())].file;
    for d in diagnostics {
        let file = items.real_file(d.file);
        if file == root {
            writeln!(out, "error {:?}: {}", d.range, d.message).unwrap();
        } else {
            writeln!(out, "error file{} {:?}: {}", file.0, d.range, d.message).unwrap();
        }
    }
}

fn type_ref(ty: &TypeRef) -> String {
    ty.to_string()
}

/// ` where T: A, U: B`, or nothing.
fn where_clause(generics: &crate::Generics) -> String {
    if generics.predicates.is_empty() {
        return String::new();
    }
    let predicates: Vec<String> = generics
        .predicates
        .iter()
        .map(|p| format!("{}: {}", p.ty, p.bound.path))
        .collect();
    format!(" where {}", predicates.join(", "))
}

struct Printer<'a> {
    hir: &'a Hir,
    body: &'a Body,
    out: &'a mut String,
    indent: usize,
}

impl Printer<'_> {
    fn function(&mut self, function: &Function) {
        let unsafety = if function.is_unsafe { "unsafe " } else { "" };
        let name = self.hir.items.function_path(function);
        let generics = &function.generics;
        write!(self.out, "{unsafety}fn {name}{generics}(").unwrap();
        for (i, &pat) in self.body.lists[self.body.params].iter().enumerate() {
            if i > 0 {
                self.out.push_str(", ");
            }
            self.pat(pat);
            let ty = function
                .params
                .get(i)
                .map_or(TypeRef::Error, |p| p.ty.clone());
            write!(self.out, ": {}", type_ref(&ty)).unwrap();
        }
        write!(
            self.out,
            ") -> {}{} ",
            type_ref(&function.ret),
            where_clause(generics)
        )
        .unwrap();
        self.expr(self.body.root);
        self.out.push('\n');
    }

    /// The generic arguments written in expression `id`.
    fn generic_args(&mut self, id: ExprId) {
        self.path_generics(self.body.generic_args.get(id));
    }

    /// `::<A>` for the item, then `[Self<B>]` for its type's, if any.
    fn path_generics(&mut self, generics: Option<&PathGenerics>) {
        let Some(generics) = generics else {
            return;
        };
        let list = |args: &crate::SegmentArgs| {
            let lifetimes = args.lifetimes.iter().map(|l| l.name.to_string());
            let types = args.types.iter().map(|&t| type_ref(&self.body.types[t]));
            lifetimes.chain(types).collect::<Vec<_>>().join(", ")
        };
        let (item, ty) = (
            generics.item.as_ref().map(list),
            generics.ty.as_ref().map(list),
        );
        if let Some(item) = item {
            write!(self.out, "::<{item}>").unwrap();
        }
        if let Some(ty) = ty {
            write!(self.out, "[Self<{ty}>]").unwrap();
        }
        if let Some(written) = generics.qualified_constructor.or(generics.alias) {
            write!(self.out, "[{}]", type_ref(&self.body.types[written])).unwrap();
        }
    }

    fn newline(&mut self) {
        self.out.push('\n');
        for _ in 0..self.indent {
            self.out.push_str("    ");
        }
    }

    /// A pattern, an or-pattern in parentheses.
    fn pat(&mut self, pat: PatId) {
        let alternatives = matches!(self.body.pats[pat], Pat::Or(_));
        if alternatives {
            self.out.push('(');
        }
        self.top_pat(pat);
        if alternatives {
            self.out.push(')');
        }
    }

    fn top_pat(&mut self, pat: PatId) {
        match &self.body.pats[pat] {
            Pat::Missing => self.out.push_str("<missing>"),
            Pat::Wild => self.out.push('_'),
            Pat::Bind { binding, sub } => {
                let b = &self.body.bindings[*binding];
                let by_ref = self.body.alt_by_ref.get(pat).copied();
                let by_ref = match by_ref.unwrap_or(b.by_ref) {
                    Some(true) => "ref mut ",
                    Some(false) => "ref ",
                    None => "",
                };
                let mutability = if b.mutable { "mut " } else { "" };
                let captured = match self.body.move_captures.get(*binding) {
                    Some(()) => "/* captured */ ",
                    None => "",
                };
                write!(
                    self.out,
                    "{captured}{by_ref}{mutability}{}@{}",
                    b.name,
                    binding.index()
                )
                .unwrap();
                if let Some(sub) = sub {
                    self.out.push_str(" @ ");
                    self.pat(*sub);
                }
            }
            Pat::Expr(expr) => self.expr(*expr),
            Pat::Range {
                start,
                end,
                inclusive,
            } => {
                if let Some(start) = start {
                    self.expr(*start);
                }
                self.out.push_str(if *inclusive { "..=" } else { ".." });
                if let Some(end) = end {
                    self.expr(*end);
                }
            }
            Pat::Or(alternatives) => {
                for (i, &alt) in self.body.lists[*alternatives].iter().enumerate() {
                    if i > 0 {
                        self.out.push_str(" | ");
                    }
                    self.pat(alt);
                }
            }
            Pat::Ref { pat, mutable } => {
                self.out.push_str(if *mutable { "&mut " } else { "&" });
                self.pat(*pat);
            }
            Pat::Slice {
                prefix,
                slice,
                suffix,
            } => {
                self.out.push('[');
                let mut first = true;
                for &p in self.body.lists[*prefix].iter() {
                    if !first {
                        self.out.push_str(", ");
                    }
                    self.pat(p);
                    first = false;
                }
                if let Some(slice) = slice {
                    if !first {
                        self.out.push_str(", ");
                    }
                    if let Pat::Bind { .. } = self.body.pats[*slice] {
                        // `rest @ ..`, whose `..` is a wildcard.
                        self.pat(*slice);
                        if self.out.ends_with(" @ _") {
                            self.out.truncate(self.out.len() - " @ _".len());
                        }
                        self.out.push_str(" @ ..");
                    } else {
                        self.out.push_str("..");
                    }
                    first = false;
                }
                for &p in self.body.lists[*suffix].iter() {
                    if !first {
                        self.out.push_str(", ");
                    }
                    self.pat(p);
                    first = false;
                }
                self.out.push(']');
            }
            Pat::Tuple { pats, rest } => {
                self.out.push('(');
                self.tuple_pats(&self.body.lists[*pats], *rest);
                if pats.len() == 1 && rest.is_none() {
                    self.out.push(',');
                }
                self.out.push(')');
            }
            Pat::TupleStruct {
                strukt,
                variant,
                pats,
                rest,
            } => {
                let path = self.variant_path(*strukt, *variant);
                self.out.push_str(&path);
                self.path_generics(self.body.pat_generic_args.get(pat));
                self.out.push('(');
                self.tuple_pats(&self.body.lists[*pats], *rest);
                self.out.push(')');
            }
            Pat::Record {
                strukt,
                variant,
                fields,
                rest,
            } => {
                let path = self.variant_path(*strukt, *variant);
                self.out.push_str(&path);
                self.path_generics(self.body.pat_generic_args.get(pat));
                self.record_pat(&self.body.lists[*fields], *rest);
            }
            Pat::Unit(strukt, variant) => {
                let path = self.variant_path(*strukt, *variant);
                self.out.push_str(&path);
                self.path_generics(self.body.pat_generic_args.get(pat));
            }
            Pat::ProjectedVariant {
                owner,
                name,
                fields,
            } => {
                write!(self.out, "{}::{name}", type_ref(&self.body.types[*owner])).unwrap();
                match fields {
                    VariantPatternFields::Tuple { pats, rest } => {
                        self.out.push('(');
                        self.tuple_pats(&self.body.lists[*pats], *rest);
                        self.out.push(')');
                    }
                    VariantPatternFields::Record { fields, rest } => {
                        self.record_pat(&self.body.lists[*fields], *rest);
                    }
                }
            }
        }
    }

    fn record_pat(&mut self, fields: &[(flux_intern::Symbol, PatId)], rest: bool) {
        self.out.push_str(" { ");
        for (i, &(name, pat)) in fields.iter().enumerate() {
            if i > 0 {
                self.out.push_str(", ");
            }
            write!(self.out, "{name}: ").unwrap();
            self.pat(pat);
        }
        if rest {
            self.out
                .push_str(if fields.is_empty() { ".." } else { ", .." });
        }
        self.out.push_str(" }");
    }

    /// `S`, or `E::A` for a variant.
    fn variant_path(&self, strukt: flux_arena::Idx<crate::Struct>, variant: u32) -> String {
        self.hir.items.structs[strukt].variant(variant).path()
    }

    fn tuple_pats(&mut self, pats: &[PatId], rest: Option<u32>) {
        let mut first = true;
        for i in 0..=pats.len() {
            if rest == Some(i as u32) {
                self.out.push_str(if first { ".." } else { ", .." });
                first = false;
            }
            if let Some(&pat) = pats.get(i) {
                if !first {
                    self.out.push_str(", ");
                }
                self.pat(pat);
                first = false;
            }
        }
    }

    fn exprs(&mut self, exprs: &[ExprId]) {
        for (i, &e) in exprs.iter().enumerate() {
            if i > 0 {
                self.out.push_str(", ");
            }
            self.expr(e);
        }
    }

    fn expr(&mut self, id: ExprId) {
        match &self.body.exprs[id] {
            Expr::Missing => self.out.push_str("<missing>"),
            Expr::Literal(Literal::Float { text, suffix }) => {
                self.out.push_str(text.as_str());
                if let Some(suffix) = suffix {
                    self.out.push_str(suffix.as_str());
                }
            }
            Expr::Literal(Literal::Int { value, suffix }) => {
                write!(self.out, "{value}").unwrap();
                if let Some(suffix) = suffix {
                    write!(self.out, "{suffix}").unwrap();
                }
            }
            Expr::Literal(Literal::Bool(value)) => write!(self.out, "{value}").unwrap(),
            Expr::Literal(Literal::Char(c)) => write!(self.out, "{c:?}").unwrap(),
            Expr::Literal(Literal::Str(text)) => write!(self.out, "{text:?}").unwrap(),
            Expr::Literal(Literal::ByteStr(bytes)) => {
                write!(self.out, "b\"{}\"", bytes.escape_ascii()).unwrap();
            }
            Expr::Literal(Literal::CStr(bytes)) => {
                write!(self.out, "c\"{}\"", bytes.escape_ascii()).unwrap();
            }
            Expr::Path(Res::Local(binding)) => {
                let name = self.body.bindings[*binding].name;
                write!(self.out, "{name}@{}", binding.index()).unwrap();
            }
            Expr::Path(Res::Function(f)) => {
                let function = &self.hir.items.functions[*f];
                write!(self.out, "{}", self.hir.items.function_path(function)).unwrap();
                self.generic_args(id);
            }
            Expr::Path(Res::Struct(s)) => {
                write!(self.out, "{}", self.hir.items.structs[*s].name).unwrap();
                self.generic_args(id);
            }
            Expr::Path(Res::Variant(s, v)) => {
                let path = self.variant_path(*s, *v);
                self.out.push_str(&path);
                self.generic_args(id);
            }
            Expr::Path(Res::ConstParam(name)) => write!(self.out, "{name}").unwrap(),
            Expr::Path(Res::Const(c) | Res::Static(c)) => {
                let name = self.hir.items.consts[*c].name;
                write!(
                    self.out,
                    "{}",
                    name.map_or("_".to_owned(), |n| n.to_string())
                )
                .unwrap();
            }
            Expr::Path(Res::Assoc { ty, trait_, name }) => {
                let trait_ = trait_.map(|t| self.hir.items.traits[t].name);
                match (ty, trait_) {
                    (Some(ty), Some(t)) => {
                        write!(self.out, "<{} as {t}>", type_ref(&self.body.types[*ty])).unwrap()
                    }
                    (Some(ty), None) => {
                        write!(self.out, "<{}>", type_ref(&self.body.types[*ty])).unwrap()
                    }
                    (None, Some(t)) => write!(self.out, "{t}").unwrap(),
                    (None, None) => {}
                }
                write!(self.out, "::{name}").unwrap();
                self.generic_args(id);
            }
            Expr::Path(Res::Err) => self.out.push_str("<error>"),
            Expr::Pin(expr) => {
                self.out.push_str("pin!(");
                self.expr(*expr);
                self.out.push(')');
            }
            Expr::OffsetOf { container, fields } => {
                write!(
                    self.out,
                    "offset_of!({}, {})",
                    type_ref(&self.body.types[*container]),
                    fields
                        .iter()
                        .map(|f| f.as_str())
                        .collect::<Vec<_>>()
                        .join(".")
                )
                .unwrap();
            }
            Expr::InlineAsm(asm) => {
                self.out.push_str("asm!(\"");
                for piece in &asm.template {
                    match piece {
                        AsmTemplatePiece::Text(text) => {
                            write!(self.out, "{}", text.as_str().escape_debug()).unwrap()
                        }
                        AsmTemplatePiece::Operand { index, modifier } => {
                            write!(self.out, "{{{index}").unwrap();
                            if let Some(modifier) = modifier {
                                write!(self.out, ":{modifier}").unwrap();
                            }
                            self.out.push('}');
                        }
                    }
                }
                self.out.push('"');
                for (i, &expr) in self.body.lists[asm.operands].iter().enumerate() {
                    self.out.push_str(", ");
                    if let Some(register) = asm.registers.get(i) {
                        write!(self.out, "{register:?} ").unwrap();
                    }
                    self.expr(expr);
                    if let Some((_, output)) =
                        asm.outputs.iter().find(|(index, _)| *index as usize == i)
                    {
                        self.out.push_str(" => ");
                        match output {
                            Some(output) => self.expr(*output),
                            None => self.out.push('_'),
                        }
                    }
                }
                let AsmOptions {
                    nomem,
                    readonly,
                    preserves_flags,
                    nostack,
                    pure,
                    noreturn,
                    naked,
                } = asm.options;
                let options = [
                    (nomem, "nomem"),
                    (readonly, "readonly"),
                    (preserves_flags, "preserves_flags"),
                    (nostack, "nostack"),
                    (pure, "pure"),
                    (noreturn, "noreturn"),
                    (naked, "naked"),
                ];
                for (_, name) in options.into_iter().filter(|(set, _)| *set) {
                    write!(self.out, ", {name}").unwrap();
                }
                self.out.push(')');
            }
            Expr::Tuple(fields) => {
                self.out.push('(');
                self.exprs(&self.body.lists[*fields]);
                if fields.len() == 1 {
                    self.out.push(',');
                }
                self.out.push(')');
            }
            Expr::Block {
                stmts,
                tail,
                is_unsafe,
            } => {
                if self.body.block_modules.get(id).is_some() {
                    self.out.push_str("/* items */ ");
                }
                if self.body.const_blocks.get(id).is_some() {
                    self.out.push_str("const ");
                }
                if *is_unsafe {
                    self.out.push_str("unsafe ");
                }
                if stmts.is_empty() && tail.is_none() {
                    self.out.push_str("{}");
                    return;
                }
                self.out.push('{');
                self.indent += 1;
                for stmt in self.body.lists[*stmts].iter() {
                    self.newline();
                    match stmt {
                        Stmt::Let {
                            pat,
                            ty,
                            init,
                            else_branch,
                        } => {
                            self.out.push_str("let ");
                            self.pat(*pat);
                            if let Some(ty) = ty {
                                let ty = type_ref(&self.body.types[*ty]);
                                write!(self.out, ": {ty}").unwrap();
                            }
                            if let Some(init) = init {
                                self.out.push_str(" = ");
                                self.expr(*init);
                            }
                            if let Some(else_branch) = else_branch {
                                self.out.push_str(" else ");
                                self.expr(*else_branch);
                            }
                            self.out.push(';');
                        }
                        Stmt::Expr {
                            expr,
                            has_semicolon,
                        } => {
                            self.expr(*expr);
                            if *has_semicolon {
                                self.out.push(';');
                            }
                        }
                    }
                }
                if let Some(tail) = tail {
                    self.newline();
                    self.expr(*tail);
                }
                self.indent -= 1;
                self.newline();
                self.out.push('}');
            }
            Expr::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.out.push_str("if ");
                self.expr(*condition);
                self.out.push(' ');
                self.expr(*then_branch);
                if let Some(else_branch) = else_branch {
                    self.out.push_str(" else ");
                    self.expr(*else_branch);
                }
            }
            Expr::Let { pat, expr } => {
                self.out.push_str("let ");
                self.top_pat(*pat);
                self.out.push_str(" = ");
                self.expr(*expr);
            }
            Expr::Match { scrutinee, arms } => {
                self.out.push_str("match ");
                self.expr(*scrutinee);
                self.out.push_str(" {");
                self.indent += 1;
                for arm in self.body.lists[*arms].iter() {
                    self.newline();
                    self.top_pat(arm.pat);
                    if let Some(guard) = arm.guard {
                        self.out.push_str(" if ");
                        self.expr(guard);
                    }
                    self.out.push_str(" => ");
                    self.expr(arm.body);
                    self.out.push(',');
                }
                self.indent -= 1;
                self.newline();
                self.out.push('}');
            }
            Expr::Loop { body, source } => {
                write!(
                    self.out,
                    "{}#{} ",
                    if *source == LoopSource::Block {
                        "block"
                    } else {
                        "loop"
                    },
                    id.index()
                )
                .unwrap();
                match source {
                    LoopSource::While => self.out.push_str("/* while */ "),
                    LoopSource::For => self.out.push_str("/* for */ "),
                    LoopSource::Loop | LoopSource::Block => {}
                }
                self.expr(*body);
            }
            Expr::Break { value, target } => {
                self.out.push_str("break");
                if let Some(target) = target {
                    write!(self.out, "#{}", target.index()).unwrap();
                }
                if let Some(value) = value {
                    self.out.push(' ');
                    self.expr(*value);
                }
            }
            Expr::Continue { target } => {
                self.out.push_str("continue");
                if let Some(target) = target {
                    write!(self.out, "#{}", target.index()).unwrap();
                }
            }
            Expr::Return { value } => {
                self.out.push_str("return");
                if let Some(value) = value {
                    self.out.push(' ');
                    self.expr(*value);
                }
            }
            Expr::Call { callee, args } => {
                self.expr(*callee);
                self.out.push('(');
                self.exprs(&self.body.lists[*args]);
                self.out.push(')');
            }
            Expr::MethodCall {
                receiver,
                method,
                args,
            } => {
                self.expr(*receiver);
                write!(self.out, ".{method}").unwrap();
                self.generic_args(id);
                self.out.push('(');
                self.exprs(&self.body.lists[*args]);
                self.out.push(')');
            }
            Expr::Unary { op, operand } => {
                let op = match op {
                    UnaryOp::Neg => "-",
                    UnaryOp::Not => "!",
                    UnaryOp::Deref => "*",
                };
                write!(self.out, "({op}").unwrap();
                self.expr(*operand);
                self.out.push(')');
            }
            Expr::Binary { op, lhs, rhs } => {
                self.out.push('(');
                self.expr(*lhs);
                write!(self.out, " {} ", binary_op(*op)).unwrap();
                self.expr(*rhs);
                self.out.push(')');
            }
            Expr::Array(elements) => {
                self.out.push('[');
                self.exprs(&self.body.lists[*elements]);
                self.out.push(']');
            }
            Expr::Repeat { value, count } => {
                self.out.push('[');
                self.expr(*value);
                if let Some(count) = count {
                    write!(self.out, "; {count}]").unwrap();
                } else {
                    self.out.push_str("; _]");
                }
            }
            Expr::Index { base, index } => {
                self.expr(*base);
                self.out.push('[');
                self.expr(*index);
                self.out.push(']');
            }
            Expr::Cast { expr, ty } => {
                self.out.push('(');
                self.expr(*expr);
                write!(self.out, " as {})", type_ref(&self.body.types[*ty])).unwrap();
            }
            Expr::Try { expr } => {
                self.expr(*expr);
                self.out.push('?');
            }
            Expr::Ref { mutable, expr } => {
                self.out.push_str(if *mutable { "(&mut " } else { "(&" });
                self.expr(*expr);
                self.out.push(')');
            }
            Expr::RawRef { mutable, expr } => {
                self.out.push_str(if *mutable {
                    "(&raw mut "
                } else {
                    "(&raw const "
                });
                self.expr(*expr);
                self.out.push(')');
            }
            Expr::Field { expr, name } => {
                self.expr(*expr);
                write!(self.out, ".{name}").unwrap();
            }
            Expr::Record {
                target,
                fields,
                spread,
            } => {
                match *target {
                    RecordTarget::Nominal(strukt, variant) => {
                        self.out.push_str(&self.variant_path(strukt, variant));
                        self.generic_args(id);
                    }
                    RecordTarget::Associated(ty) => {
                        self.out.push_str(&type_ref(&self.body.types[ty]))
                    }
                }
                self.out.push_str(" { ");
                for (i, (name, value)) in self.body.lists[*fields].iter().enumerate() {
                    if i > 0 {
                        self.out.push_str(", ");
                    }
                    write!(self.out, "{name}: ").unwrap();
                    self.expr(*value);
                }
                if let Some(spread) = spread {
                    self.out
                        .push_str(if fields.is_empty() { ".." } else { ", .." });
                    self.expr(*spread);
                }
                self.out.push_str(" }");
            }
            Expr::Closure {
                params,
                param_types,
                ret,
                body,
                is_move,
                is_async,
            } => {
                if *is_async {
                    self.out.push_str("async ");
                }
                match self.body.async_closure_bodies.get(id) {
                    Some(true) => self.out.push_str("/* move closure */ "),
                    Some(false) => self.out.push_str("/* closure */ "),
                    None => {}
                }
                if *is_move {
                    self.out.push_str("move ");
                }
                self.out.push('|');
                for (i, (&pat, ty)) in self.body.lists[*params]
                    .iter()
                    .zip(self.body.lists[*param_types].iter())
                    .enumerate()
                {
                    if i > 0 {
                        self.out.push_str(", ");
                    }
                    self.pat(pat);
                    if let Some(ty) = ty {
                        write!(self.out, ": {}", type_ref(&self.body.types[*ty])).unwrap();
                    }
                }
                self.out.push_str("| ");
                if let Some(ret) = ret {
                    write!(self.out, "-> {} ", type_ref(&self.body.types[*ret])).unwrap();
                }
                self.expr(*body);
            }
        }
    }
}

fn binary_op(op: BinaryOp) -> String {
    let arith = |op: ArithOp| match op {
        ArithOp::Add => "+",
        ArithOp::Sub => "-",
        ArithOp::Mul => "*",
        ArithOp::Div => "/",
        ArithOp::Rem => "%",
        ArithOp::Shl => "<<",
        ArithOp::Shr => ">>",
        ArithOp::BitXor => "^",
        ArithOp::BitOr => "|",
        ArithOp::BitAnd => "&",
    };
    match op {
        BinaryOp::Logic(LogicOp::And) => "&&".to_owned(),
        BinaryOp::Logic(LogicOp::Or) => "||".to_owned(),
        BinaryOp::Arith(op) => arith(op).to_owned(),
        BinaryOp::Cmp(op) => match op {
            CmpOp::Eq => "==",
            CmpOp::Ne => "!=",
            CmpOp::Lt => "<",
            CmpOp::Le => "<=",
            CmpOp::Gt => ">",
            CmpOp::Ge => ">=",
        }
        .to_owned(),
        BinaryOp::Assign(None) => "=".to_owned(),
        BinaryOp::Assign(Some(op)) => format!("{}=", arith(op)),
    }
}
