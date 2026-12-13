//! Syntax restrictions for reusing a consumer across an unused export edit.

use flux_hir::{
    ItemTree, ModuleId, Path,
    def_map::{Ns, Resolved},
};
use flux_intern::Symbol;
use flux_syntax::{
    Edition, SyntaxKind,
    ast::{AstNode, Expr, Fn, Pat},
};

/// Only the last item can change, so byte offsets and declaration order in
/// the rest of the file stay fixed. Check both revisions in the same scope.
pub(super) fn changed_in_scope(
    before: &str,
    after: &str,
    edition: Edition,
    scope: Option<(&ItemTree, ModuleId)>,
) -> Option<String> {
    if before == after {
        return None;
    }
    let old = flux_syntax::parse_source_text_with_edition(before.into(), edition);
    let new = flux_syntax::parse_source_text_with_edition(after.into(), edition);
    if !old.errors().is_empty() || !new.errors().is_empty() {
        return None;
    }
    let old_item = old.root().children().last()?;
    let new_item = new.root().children().last()?;
    let old_range = old_item.raw_range();
    let new_range = new_item.raw_range();
    let start = old_range.start() as usize;
    let old_end = old_range.end() as usize;
    let new_end = new_range.end() as usize;
    let suffix = &before[old_end..];
    if old_item.id() != new_item.id()
        || old_range.start() != new_range.start()
        || before[..start] != after[..start]
        || suffix != &after[new_end..]
        || !suffix.trim().is_empty()
    {
        return None;
    }
    let name = function_name(Fn::cast(old_item)?, scope)?;
    (name == function_name(Fn::cast(new_item)?, scope)?).then(|| name.to_owned())
}

pub(super) fn last_export(
    text: &str,
    edition: Edition,
    scope: (&ItemTree, ModuleId),
) -> Option<String> {
    let parsed = flux_syntax::parse_source_text_with_edition(text.into(), edition);
    let function = Fn::cast(parsed.root().children().last()?)?;
    function_name(function, Some(scope)).map(str::to_owned)
}

fn function_name<'a>(function: Fn<'a>, scope: Option<(&ItemTree, ModuleId)>) -> Option<&'a str> {
    use SyntaxKind::*;

    let syntax = function.syntax();
    let parts = syntax
        .children_with_tokens()
        .map(|part| part.kind())
        .filter(|&kind| kind != WHITESPACE);
    if !parts.eq([VISIBILITY, FN_KW, NAME, PARAM_LIST, RET_TYPE, BLOCK_EXPR])
        || !syntax.text().is_ascii()
        || syntax.text().contains(['\r', '\n'])
        || syntax.tokens().any(|token| token.kind() == COMMENT)
        || syntax.descendants().any(|node| node.kind() == ATTR)
        || function.visibility()?.syntax().text() != "pub"
    {
        return None;
    }
    let name = function.name()?.syntax().text();
    let ty = function.ret_type()?.ty()?.syntax().text();
    let max = match ty {
        "u8" => u8::MAX.into(),
        "u16" => u16::MAX.into(),
        "u32" => u32::MAX.into(),
        "u64" => u64::MAX.into(),
        "u128" => u128::MAX,
        "i8" => i8::MAX as u128,
        "i16" => i16::MAX as u128,
        "i32" => i32::MAX as u128,
        "i64" => i64::MAX as u128,
        "i128" => i128::MAX as u128,
        _ => return None,
    };
    if let Some((items, module)) = scope {
        let symbol = Symbol::intern(ty);
        if items.resolve(module, &Path::single(symbol), Ns::Types)
            != Ok(Resolved::Primitive(symbol))
        {
            return None;
        }
    }
    let params = function.param_list()?;
    if !plain_name(name) || params.self_param().is_some() {
        return None;
    }
    let mut bindings = Vec::new();
    for param in params.params() {
        let Pat::IdentPat(pattern) = param.pat()? else {
            return None;
        };
        let binding = pattern.name()?.syntax().text();
        if !plain_name(binding)
            || pattern.syntax().text() != binding
            || param.ty()?.syntax().text() != ty
            || bindings.contains(&binding)
            || scope.is_some_and(|(items, module)| {
                items
                    .lookup(module, Symbol::intern(binding), Ns::Values)
                    .is_some()
            })
        {
            return None;
        }
        bindings.push(binding);
    }

    let body = function.body()?;
    let tail = body.tail_expr()?;
    let parts = body
        .syntax()
        .children_with_tokens()
        .map(|part| part.kind())
        .filter(|&kind| kind != WHITESPACE);
    if !parts.eq([L_CURLY, tail.syntax().kind(), R_CURLY]) {
        return None;
    }
    if bindings.is_empty() {
        let Expr::Literal(literal) = tail else {
            return None;
        };
        let number = literal.value()?;
        return (number.kind() == INT_NUMBER && number.text().parse::<u128>().ok()? <= max)
            .then_some(name);
    }
    let mut stack = vec![tail];
    let mut used = vec![false; bindings.len()];
    while let Some(expr) = stack.pop() {
        match expr {
            Expr::PathExpr(path) => {
                let index = bindings
                    .iter()
                    .position(|&name| name == path.syntax().text())?;
                used[index] = true;
            }
            Expr::BinExpr(binary) if binary.op()?.kind() == PLUS => {
                stack.push(binary.rhs()?);
                stack.push(binary.lhs()?);
            }
            _ => return None,
        }
    }
    used.into_iter().all(|used| used).then_some(name)
}

fn plain_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed(before: &str, after: &str) -> Option<String> {
        changed_in_scope(before, after, Edition::E2024, None)
    }

    #[test]
    fn accepts_consecutive_arity_changes_after_other_items() {
        let prefix = "mod lexer;\nuse lexer::LexedStr;\n#[cfg(test)] mod tests {}\n\n";
        let mut before = format!("{prefix}pub fn benchmark_api() -> u64 {{ 0 }}\n");
        for arity in 1..=4 {
            let parameters = (0..arity)
                .map(|i| format!("n{i}: u64"))
                .collect::<Vec<_>>()
                .join(", ");
            let sum = (0..arity)
                .map(|i| format!("n{i}"))
                .collect::<Vec<_>>()
                .join(" + ");
            let after = format!("{prefix}pub fn benchmark_api({parameters}) -> u64 {{ {sum} }}\n");
            assert_eq!(changed(&before, &after).as_deref(), Some("benchmark_api"));
            before = after;
        }
    }

    #[test]
    fn rejects_interior_and_multiline_edits() {
        let before = "pub fn api() -> u64 { 0 }\nfn later() {}\n";
        let after = "pub fn api() -> u64 { 1 }\nfn later() {}\n";
        assert_eq!(changed(before, after), None);

        let before = "pub fn api() -> u64 { 0 }\n";
        let after = "pub fn api() -> u64 {\n1 }\n";
        assert_eq!(changed(before, after), None);
    }

    #[test]
    fn rejects_edits_outside_one_function() {
        let before = "fn first() {}\npub fn api() -> u64 { 0 }\n";
        for after in [
            before,
            "fn first() { 2; }\npub fn api() -> u64 { 1 }\n",
            "fn first() {}\npub fn api() -> u64 { 1 }",
            "fn first() {}\n pub fn api() -> u64 { 1 }\n",
            "fn first() {}\npub fn renamed() -> u64 { 1 }\n",
        ] {
            assert_eq!(changed(before, after), None, "{after}");
        }
    }

    #[test]
    fn checks_primitive_and_parameter_resolution() {
        for (prefix, expected) in [
            ("fn other() {}\n", true),
            ("type u64 = u8;\n", false),
            ("const n0: u64 = 1;\n", false),
        ] {
            let before = format!("{prefix}pub fn api() -> u64 {{ 0 }}\n");
            let after = format!("{prefix}pub fn api(n0: u64) -> u64 {{ n0 }}\n");
            let mut db = flux_hir::SourceDb::new();
            let root = db.add("lib.rs", before.as_str());
            let items = ItemTree::new(&mut db, root, Symbol::intern("example"), false);
            let module = items.module_of(items.main_crate());
            assert_eq!(
                changed_in_scope(&before, &after, Edition::E2024, Some((&items, module))).is_some(),
                expected,
                "{prefix}"
            );
        }
    }

    #[test]
    fn rejects_unsupported_function_shapes() {
        for (before, after) in [
            (
                "mod inner { pub fn api() -> u64 { 0 } }",
                "mod inner { pub fn api() -> u64 { 1 } }",
            ),
            (
                "impl Thing { pub fn api() -> u64 { 0 } }",
                "impl Thing { pub fn api() -> u64 { 1 } }",
            ),
            (
                "#[cfg(unix)] pub fn api() -> u64 { 0 }",
                "#[cfg(unix)] pub fn api() -> u64 { 1 }",
            ),
            (
                "/// Docs\npub fn api() -> u64 { 0 }",
                "/// Docs\npub fn api() -> u64 { 1 }",
            ),
            (
                "pub(crate) fn api() -> u64 { 0 }",
                "pub(crate) fn api() -> u64 { 1 }",
            ),
            (
                "pub fn api<T>() -> u64 { 0 }",
                "pub fn api<T>() -> u64 { 1 }",
            ),
            ("pub fn api() -> u64 { 0 }", "pub fn api() -> u64 { m!() }"),
            ("pub fn api() -> u64 { 0 }", "pub fn api() -> u64 { VALUE }"),
            ("pub fn api() -> u8 { 0 }", "pub fn api() -> u8 { 256 }"),
        ] {
            assert_eq!(changed(before, after), None, "{after}");
        }
    }
}
