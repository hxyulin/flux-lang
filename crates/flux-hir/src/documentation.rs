//! Documentation on enabled items, using the same conditional attributes as HIR.
use crate::{CrateId, ItemTree};
use flux_syntax::{
    SyntaxElement, SyntaxKind, SyntaxNode,
    ast::{self, AstNode},
};
use std::path::PathBuf;

/// One item's Markdown and its source location.
#[derive(Debug)]
pub struct Documentation {
    pub path: PathBuf,
    pub line: usize,
    pub markdown: String,
}
/// Reads documentation only from files belonging to this crate. Disabled items
/// and function-local items do not contribute examples.
pub fn documentation(items: &ItemTree, krate: CrateId) -> Result<Vec<Documentation>, String> {
    let files: std::collections::BTreeSet<_> = items
        .modules
        .iter()
        .filter(|(_, m)| m.krate == krate && m.block.is_none())
        .map(|(_, m)| m.file)
        .collect();
    let mut result = Vec::new();
    for file in files {
        let source = &items.files[&file];
        walk(source.parse.tree().root(), &source.path, &mut result)?;
    }
    Ok(result)
}
fn walk(
    node: SyntaxNode<'_>,
    path: &std::path::Path,
    result: &mut Vec<Documentation>,
) -> Result<(), String> {
    if !crate::item_tree::item_enabled(node, &mut Vec::new()) {
        return Ok(());
    }
    let mut fragments = Vec::new();
    for element in node.children_with_tokens() {
        if let SyntaxElement::Token(token) = element {
            let text = token.text();
            if (text.starts_with("///") && !text.starts_with("////")) || text.starts_with("//!") {
                fragments.push(Fragment {
                    text: text[3..].to_owned(),
                    comment: true,
                });
            } else if (text.starts_with("/**") && !text.starts_with("/***"))
                || text.starts_with("/*!")
            {
                fragments.push(Fragment {
                    text: block_comment(text[3..].strip_suffix("*/").unwrap_or(&text[3..])),
                    comment: true,
                });
            }
        } else if let SyntaxElement::Node(child) = element
            && let Some(attr) = ast::Attr::cast(child)
        {
            attribute_markdown(attr, path, &mut fragments)?;
        }
    }
    if !fragments.is_empty() {
        result.push(Documentation {
            path: path.to_owned(),
            line: node.tree().text()
                [..(node.text_range().start() - node.tree().root().text_range().start()) as usize]
                .bytes()
                .filter(|b| *b == b'\n')
                .count()
                + 1,
            markdown: unindent(&fragments),
        });
    }
    for child in node.children() {
        if child.kind() == SyntaxKind::ATTR
            || (node.kind() == SyntaxKind::FN && child.kind() == SyntaxKind::BLOCK_EXPR)
        {
            continue;
        }
        walk(child, path, result)?;
    }
    Ok(())
}

/// One documentation comment or attribute.
struct Fragment {
    text: String,
    comment: bool,
}

/// Removes the `*` column of a block comment. The result keeps every line, so
/// positions in it still match the source.
fn block_comment(text: &str) -> String {
    let mut lines: Vec<_> = text.lines().collect();
    let stars = |line: &str| line.chars().all(|c| c == '*');
    if let Some(first) = lines.first_mut().filter(|line| stars(line)) {
        *first = "";
    }
    if let Some(last) = lines.last_mut().filter(|line| stars(line.trim_start())) {
        *last = "";
    }
    let column = |line: &str| {
        let column = line.len() - line.trim_start_matches([' ', '\t']).len();
        line[column..].starts_with('*').then_some(column)
    };
    // The text after the opening marker is on the first line, outside the column.
    let mut columns = (lines.iter().skip(1))
        .filter(|line| !line.trim().is_empty())
        .map(|line| column(line));
    if let Some(Some(first)) = columns.next()
        && columns.all(|column| column == Some(first))
    {
        for line in lines.iter_mut().skip(1) {
            *line = line.get(first + 1..).unwrap_or("");
        }
    }
    lines.join("\n")
}

/// Joins an item's documentation and removes the indentation common to all of
/// it. A comment's text normally starts with a space that an attribute lacks.
fn unindent(fragments: &[Fragment]) -> String {
    let mixed = fragments.iter().any(|f| f.comment) && fragments.iter().any(|f| !f.comment);
    let added = |fragment: &Fragment| usize::from(mixed && !fragment.comment);
    let mut indent = usize::MAX;
    for fragment in fragments {
        for line in fragment.text.lines().filter(|line| !line.trim().is_empty()) {
            indent = indent.min(line.len() - line.trim_start().len() + added(fragment));
        }
    }
    let mut markdown = String::new();
    for fragment in fragments {
        let indent = indent.saturating_sub(added(fragment));
        for line in fragment.text.lines() {
            markdown.push_str(line.get(indent..).unwrap_or(""));
            markdown.push('\n');
        }
        if fragment.text.is_empty() {
            markdown.push('\n');
        }
    }
    markdown
}

fn attribute_markdown(
    attr: ast::Attr<'_>,
    path: &std::path::Path,
    fragments: &mut Vec<Fragment>,
) -> Result<(), String> {
    let attrs = crate::cfg::Attrs::new(std::iter::once(attr));
    for attr in attrs
        .iter()
        .filter(|attr| crate::item_tree::attr_name(*attr) == Some("doc"))
    {
        if let Some(expr) = attr.meta().and_then(|m| m.expr()) {
            let mut push = |text| {
                fragments.push(Fragment {
                    text,
                    comment: false,
                });
            };
            match expr {
                ast::Expr::Literal(literal) => {
                    if let Some(value) = literal.value() {
                        push(crate::literal::unescape_str(value.text())?);
                    }
                }
                ast::Expr::MacroExpr(call)
                    if call
                        .path()
                        .and_then(|p| p.segment())
                        .and_then(|s| s.name_ref())
                        .is_some_and(|n| n.text() == "include_str") =>
                {
                    let tree = call.token_tree().ok_or("expected include_str path")?;
                    let mut tokens = Vec::new();
                    crate::macros::tt::tokens_of(tree.syntax(), &mut tokens);
                    let token = tokens
                        .iter()
                        .find(|token| token.kind == SyntaxKind::STRING)
                        .ok_or("expected a literal documentation path")?;
                    let relative = crate::literal::unescape_str(token.text.as_str())?;
                    let included = path
                        .parent()
                        .ok_or("documentation has no parent")?
                        .join(relative);
                    push(
                        std::fs::read_to_string(&included)
                            .map_err(|e| format!("{}: {e}", included.display()))?,
                    );
                }
                _ => {
                    return Err(format!(
                        "{}: this macro-valued documentation is not supported yet",
                        path.display()
                    ));
                }
            }
        }
    }
    Ok(())
}
