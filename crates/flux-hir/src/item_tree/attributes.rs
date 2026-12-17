//! Attribute admission and representation hints.
use super::{
    AstChildren, AstNode, CrateData, Diagnostic, NativeKind, NativeLibrary, REPR_INTS, SourceDb,
    Symbol, SyntaxElement, SyntaxKind, T, TextRange, ast, cfg_position, macros, unsupported,
};
use crate::source::SourceFile;

/// `non_exhaustive` is a safe, bare attribute; lists and values are errors.
pub(super) fn non_exhaustive_attr(attr: ast::Attr<'_>, diagnostics: &mut Vec<Diagnostic>) -> bool {
    let valid = attr.meta().is_some_and(|m| {
        m.token_tree().is_none() && m.eq_token().is_none() && m.unsafe_token().is_none()
    });
    if !valid {
        diagnostics.push(Diagnostic::new(
            attr.syntax().text_range(),
            "malformed `non_exhaustive` attribute input",
        ));
    }
    valid
}

/// Checks attributes not handled by a specialized semantic consumer.
pub(crate) fn check_attrs(
    attrs: AstChildren<'_, ast::Attr<'_>>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    check_attrs_with(attrs, diagnostics, check_attr);
}

pub(super) fn check_attrs_with(
    attrs: AstChildren<'_, ast::Attr<'_>>,
    diagnostics: &mut Vec<Diagnostic>,
    mut check: impl FnMut(ast::Attr<'_>, &mut Vec<Diagnostic>),
) {
    let attrs = crate::cfg::Attrs::new(attrs);
    diagnostics.extend(
        attrs
            .errors
            .iter()
            .map(|(r, m)| Diagnostic::new(*r, m.clone())),
    );
    for attr in attrs.iter() {
        check(attr, diagnostics);
    }
}

/// A bare attribute has neither arguments nor an unsafe wrapper.
pub(super) fn bare_attr(attr: ast::Attr<'_>) -> bool {
    attr.meta().is_some_and(|m| {
        m.token_tree().is_none() && m.eq_token().is_none() && m.unsafe_token().is_none()
    })
}

/// Checks the macro's debugger hint. Native builds emit no macro debug locations.
pub(super) fn collapse_debuginfo_attr(
    attr: ast::Attr<'_>,
    seen: &mut bool,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let range = attr.syntax().text_range();
    if std::mem::replace(seen, true) {
        diagnostics.push(Diagnostic::new(
            range,
            "multiple `collapse_debuginfo` attributes",
        ));
        return;
    }
    let meta = attr.meta().expect("named attribute");
    let mut tokens = Vec::new();
    if let Some(tree) = meta.token_tree() {
        macros::tt::tokens_of(tree.syntax(), &mut tokens);
    }
    if tokens.len() == 4 && tokens[2].kind == T![,] {
        tokens.remove(2);
    }
    if meta.unsafe_token().is_some()
        || meta.eq_token().is_some()
        || !matches!(tokens.as_slice(), [open, option, close]
            if open.kind == T!['('] && close.kind == T![')']
                && matches!(option.text.as_str(), "yes" | "no" | "external"))
    {
        diagnostics.push(Diagnostic::new(
            range,
            "expected `yes`, `no`, or `external`",
        ));
    }
}

/// rustc parses limit attributes as decimal host-sized integer strings.
pub(super) fn integer_limit_attr(attr: ast::Attr<'_>) -> Option<usize> {
    let token = attr
        .meta()
        .filter(|m| {
            m.unsafe_token().is_none() && m.token_tree().is_none() && m.eq_token().is_some()
        })?
        .expr()
        .and_then(|e| match e {
            ast::Expr::Literal(l) => l.value(),
            _ => None,
        })?;
    if token.kind() != SyntaxKind::STRING {
        return None;
    }
    let value = crate::literal::unescape_str(token.text()).ok()?;
    value.parse().ok()
}

/// A file's or module's own attributes: like [`check_attrs`], and in
/// `core` also the crate attributes rustc needs to compile it, which mean
/// nothing to flux.
pub(super) fn check_inner_attrs(
    attrs: AstChildren<'_, ast::Attr<'_>>,
    is_core: bool,
    crate_root: bool,
    output_overridden: bool,
    source: &SourceFile,
    krate: &CrateData,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let attrs = crate::cfg::Attrs::new(attrs);
    diagnostics.extend(
        attrs
            .errors
            .iter()
            .map(|(r, m)| Diagnostic::new(*r, m.clone())),
    );
    for attr in attrs.iter() {
        if attr_name(attr) == Some("debugger_visualizer") {
            check_debugger_visualizer(attr, source, krate, diagnostics);
            continue;
        }
        if let Some(name @ ("recursion_limit" | "type_length_limit")) = attr_name(attr) {
            if integer_limit_attr(attr).is_none() {
                diagnostics.push(Diagnostic::new(
                    attr.syntax().text_range(),
                    format!(
                        "{} must be a non-negative integer string",
                        name.replace('_', " ")
                    ),
                ));
            }
            // Stable rustc does not enforce type_length_limit. Like its unused
            // attribute warning, non-root occurrences of either have no effect.
            continue;
        }
        if attr_name(attr) == Some("macro_use") {
            if !bare_attr(attr) {
                diagnostics.push(Diagnostic::new(
                    attr.syntax().text_range(),
                    "arguments to `macro_use` are not allowed here",
                ));
            }
            continue;
        }
        if crate_root && matches!(attr_name(attr), Some("crate_name" | "crate_type")) {
            let name = attr_name(attr).unwrap();
            let value = attr
                .meta()
                .filter(|m| {
                    m.unsafe_token().is_none() && m.token_tree().is_none() && m.eq_token().is_some()
                })
                .and_then(|m| m.expr())
                .and_then(|e| match e {
                    ast::Expr::Literal(l) => l.value(),
                    _ => None,
                })
                .filter(|t| t.kind() == SyntaxKind::STRING)
                .and_then(|t| crate::literal::unescape_str(t.text()).ok());
            match value {
                Some(value)
                    if name == "crate_name"
                        && !value.is_empty()
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_') => {}
                Some(value)
                    if name == "crate_type" && matches!(value.as_str(), "lib" | "rlib" | "bin") => {
                }
                Some(value)
                    if name == "crate_type"
                        && matches!(
                            value.as_str(),
                            "dylib" | "staticlib" | "cdylib" | "proc-macro"
                        )
                        && output_overridden => {}
                Some(value)
                    if name == "crate_type"
                        && matches!(
                            value.as_str(),
                            "dylib" | "staticlib" | "cdylib" | "proc-macro"
                        ) =>
                {
                    unsupported(
                        diagnostics,
                        attr.syntax().text_range(),
                        "this crate output kind",
                    )
                }
                Some(_) if name == "crate_type" => diagnostics.push(Diagnostic::new(
                    attr.syntax().text_range(),
                    "invalid `crate_type` value",
                )),
                _ => diagnostics.push(Diagnostic::new(
                    attr.syntax().text_range(),
                    format!("malformed `{name}` attribute input"),
                )),
            }
            continue;
        }
        // These crate-only attributes have no effect on modules, but their
        // spelling is still validated there.
        if let Some(name @ ("no_std" | "no_main")) = attr_name(attr) {
            if !bare_attr(attr) {
                diagnostics.push(Diagnostic::new(
                    attr.syntax().text_range(),
                    format!("malformed `{name}` attribute input"),
                ));
            }
            continue;
        }
        // Rust ignores feature gates placed on a module rather than a crate.
        if !crate_root
            && attr_name(attr) == Some("feature")
            && attr
                .meta()
                .is_some_and(|m| m.token_tree().is_some() && m.unsafe_token().is_none())
        {
            continue;
        }
        if !(is_core && attr_name(attr).is_some_and(|n| ["no_core", "feature"].contains(&n))) {
            check_attr(attr, diagnostics);
        }
    }
}

/// On macOS rustc validates the input without embedding GDB or Natvis data.
pub(super) fn check_debugger_visualizer(
    attr: ast::Attr<'_>,
    source: &SourceFile,
    krate: &CrateData,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let range = attr.syntax().text_range();
    if !cfg!(target_os = "macos") {
        unsupported(
            diagnostics,
            range,
            "`debugger_visualizer` attributes on this target",
        );
        return;
    }
    let result = (|| {
        let malformed = || "malformed `debugger_visualizer` attribute input".to_owned();
        let tree = attr
            .meta()
            .filter(|meta| meta.unsafe_token().is_none() && meta.eq_token().is_none())
            .and_then(|meta| meta.token_tree())
            .ok_or_else(malformed)?;
        let mut tokens = Vec::new();
        macros::tt::tokens_of(tree.syntax(), &mut tokens);
        let [open, key, eq, value, tail @ .., close] = tokens.as_slice() else {
            return Err(malformed());
        };
        let name = key.text.as_str();
        if open.kind != T!['(']
            || !matches!(
                name.strip_prefix("r#").unwrap_or(name),
                "gdb_script_file" | "natvis_file"
            )
            || eq.kind != T![=]
            || value.kind != SyntaxKind::STRING
            || tail.len() > 1
            || tail.first().is_some_and(|comma| comma.kind != T![,])
            || close.kind != T![')']
        {
            return Err(malformed());
        }
        let filename = crate::literal::unescape_str(value.text.as_str())?;
        let bytes = SourceDb::read_include_bytes(source, &filename)?;
        let path = SourceDb::include_path(source, &filename)?;
        krate.record_file_input(path, &bytes)
    })();
    if let Err(message) = result {
        diagnostics.push(Diagnostic::new(range, message));
    }
}

/// The features `target_feature` may enable, each with those it implies
/// directly, as in rustc.
const AARCH64_FEATURES: &[(&str, &[&str])] = &[
    ("neon", &[]),
    ("fp16", &["neon"]),
    ("crc", &[]),
    ("jsconv", &["neon"]),
    ("fhm", &["fp16"]),
    ("dotprod", &["neon"]),
    ("aes", &["neon"]),
    ("sha2", &["neon"]),
    ("sha3", &["sha2"]),
    ("rdm", &["neon"]),
    ("dit", &[]),
    ("sb", &[]),
];
const X86_64_FEATURES: &[(&str, &[&str])] = &[
    ("sse", &[]),
    ("sse2", &["sse"]),
    ("sse3", &["sse2"]),
    ("ssse3", &["sse3"]),
    ("sse4.1", &["ssse3"]),
    ("sse4.2", &["sse4.1"]),
    ("sse4a", &["sse3"]),
    ("avx", &["sse4.2"]),
    ("avx2", &["avx"]),
    ("avx512f", &["avx2", "fma", "f16c"]),
    ("avx512bf16", &["avx512bw"]),
    ("avx512bw", &["avx512f"]),
    ("avx512bitalg", &["avx512bw"]),
    ("avx512cd", &["avx512f"]),
    ("avx512dq", &["avx512f"]),
    ("avx512fp16", &["avx512bw"]),
    ("avx512ifma", &["avx512f"]),
    ("avx512vbmi", &["avx512bw"]),
    ("avx512vbmi2", &["avx512bw"]),
    ("avx512vl", &["avx512f"]),
    ("avx512vpopcntdq", &["avx512f"]),
    ("avx512vnni", &["avx512f"]),
    ("avxifma", &["avx2"]),
    ("avxneconvert", &["avx2"]),
    ("avxvnni", &["avx2"]),
    ("avxvnniint8", &["avx2"]),
    ("avxvnniint16", &["avx2"]),
    ("adx", &[]),
    ("aes", &["sse2"]),
    ("bmi1", &[]),
    ("bmi2", &[]),
    ("cmpxchg16b", &[]),
    ("f16c", &["avx"]),
    ("fma", &["avx"]),
    ("fxsr", &[]),
    ("gfni", &["sse2"]),
    ("kl", &["sse2"]),
    ("lzcnt", &[]),
    ("pclmulqdq", &["sse2"]),
    ("popcnt", &[]),
    ("rdrand", &[]),
    ("rdseed", &[]),
    ("sha512", &["avx2"]),
    ("sm3", &["avx"]),
    ("sm4", &["avx2"]),
    ("tbm", &[]),
    ("vaes", &["avx2", "aes"]),
    ("vpclmulqdq", &["avx", "pclmulqdq"]),
    ("widekl", &["kl"]),
    ("sha", &["sse2"]),
    ("xsave", &[]),
    ("xsavec", &["xsave"]),
    ("xsaveopt", &["xsave"]),
    ("xsaves", &["xsave"]),
];

fn target_features(arch: &str) -> &'static [(&'static str, &'static [&'static str])] {
    match arch {
        "aarch64" => AARCH64_FEATURES,
        "x86_64" => X86_64_FEATURES,
        _ => &[],
    }
}

/// The names `target_feature` accepts on `arch`.
pub fn target_feature_names(arch: &str) -> impl Iterator<Item = &'static str> {
    target_features(arch).iter().map(|(name, _)| *name)
}

/// Whether enabling target feature `enabled` enables `feature` too.
pub fn enables_target_feature(enabled: &str, feature: &str) -> bool {
    enabled == feature
        || target_features(std::env::consts::ARCH)
            .iter()
            .filter(|(name, _)| *name == enabled)
            .flat_map(|(_, implied)| *implied)
            .any(|implied| enables_target_feature(implied, feature))
}

/// Only baseline NEON and scalar CRC implementations on explicitly unsafe
/// functions are supported. Neither requires extra codegen ISA flags, and
/// ordinary unsafe function items retain all call/coercion rules.
pub(super) fn target_feature_attr(
    attr: ast::Attr<'_>,
    function: ast::Fn<'_>,
    in_extern_block: bool,
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<Symbol> {
    let mut enabled = Vec::new();
    let range = attr.syntax().text_range();
    let meta = attr.meta().expect("named attribute");
    if !matches!(std::env::consts::ARCH, "aarch64" | "x86_64") {
        unsupported(
            diagnostics,
            range,
            "`target_feature` attributes on this architecture",
        );
    }
    if meta.unsafe_token().is_some() {
        diagnostics.push(Diagnostic::new(
            range,
            "`target_feature` is not an unsafe attribute",
        ));
        return enabled;
    }
    if in_extern_block || function.body().is_none() {
        diagnostics.push(Diagnostic::new(
            range,
            "`target_feature` requires a function with a body",
        ));
    }
    let mut tokens = Vec::new();
    if let Some(tree) = meta.token_tree() {
        macros::tt::tokens_of(tree.syntax(), &mut tokens);
    }
    let malformed = |diagnostics: &mut Vec<Diagnostic>| {
        diagnostics.push(Diagnostic::new(
            range,
            "expected `target_feature(enable = \"neon\")`",
        ));
    };
    let [open, inner @ .., close] = tokens.as_slice() else {
        malformed(diagnostics);
        return enabled;
    };
    if meta.eq_token().is_some() || open.kind != T!['('] || close.kind != T![')'] {
        malformed(diagnostics);
        return enabled;
    }
    let mut rest = inner;
    // Empty lists are inert in rustc. Repeated keys, attributes and features
    // are accepted too; validate each rather than silently dropping duplicates.
    while !rest.is_empty() {
        let [key, eq, value, tail @ ..] = rest else {
            malformed(diagnostics);
            return enabled;
        };
        if key.text.as_str() != "enable" || eq.kind != T![=] || value.kind != SyntaxKind::STRING {
            malformed(diagnostics);
            return enabled;
        }
        match crate::literal::unescape_str(value.text.as_str()) {
            Ok(features) => {
                for feature in features.split(',') {
                    if !target_features(std::env::consts::ARCH)
                        .iter()
                        .any(|(name, _)| *name == feature)
                    {
                        diagnostics.push(Diagnostic::new(
                            value.range(),
                            format!("target feature `{feature}` is not supported yet"),
                        ));
                    } else {
                        let feature = Symbol::intern(feature);
                        if !enabled.contains(&feature) {
                            enabled.push(feature);
                        }
                    }
                }
            }
            Err(message) => diagnostics.push(Diagnostic::new(value.range(), message)),
        }
        match tail {
            [] => break,
            [comma, tail @ ..] if comma.kind == T![,] => rest = tail,
            _ => {
                malformed(diagnostics);
                return enabled;
            }
        }
    }
    enabled
}

pub(super) fn legacy_const_generic_positions(attr: ast::Attr<'_>) -> Option<Box<[u32]>> {
    let tree = attr.meta()?.token_tree()?;
    let tokens: Vec<_> = tree
        .syntax()
        .tokens()
        .filter(|token| !token.kind().is_trivia())
        .collect();
    let [open, inner @ .., close] = tokens.as_slice() else {
        return None;
    };
    if open.kind() != SyntaxKind::L_PAREN || inner.is_empty() || close.kind() != SyntaxKind::R_PAREN
    {
        return None;
    }
    inner
        .chunks(2)
        .map(|pair| {
            let number = &pair[0];
            if number.kind() != SyntaxKind::INT_NUMBER
                || pair.get(1).is_some_and(|comma| comma.kind() != T![,])
            {
                return None;
            }
            number.text().parse::<u32>().ok()
        })
        .collect()
}

pub(super) fn target_feature_inline(attr: ast::Attr<'_>, diagnostics: &mut Vec<Diagnostic>) {
    let meta = attr.meta().expect("named attribute");
    let mut tokens = Vec::new();
    if let Some(tree) = meta.token_tree() {
        macros::tt::tokens_of(tree.syntax(), &mut tokens);
    }
    let valid = if meta.unsafe_token().is_some() || meta.eq_token().is_some() {
        false
    } else if meta.token_tree().is_none() {
        true
    } else {
        let argument = match tokens.as_slice() {
            [open, arg, close] if open.kind == T!['('] && close.kind == T![')'] => Some(arg),
            [open, arg, comma, close]
                if open.kind == T!['('] && comma.kind == T![,] && close.kind == T![')'] =>
            {
                Some(arg)
            }
            _ => None,
        };
        match argument.map(|t| t.text.as_str()) {
            Some("always") => {
                diagnostics.push(Diagnostic::new(
                    attr.syntax().text_range(),
                    "cannot use `inline(always)` with `target_feature`",
                ));
                return;
            }
            Some("never") => true,
            _ => false,
        }
    };
    if !valid {
        diagnostics.push(Diagnostic::new(
            attr.syntax().text_range(),
            "malformed `inline` attribute input",
        ));
    }
}

/// The hint of a well-formed `#[inline]`, `#[inline(always)]` or
/// `#[inline(never)]`.
pub(super) fn inline_attr(attr: ast::Attr<'_>) -> Option<super::InlineHint> {
    let meta = attr.meta()?;
    if meta.unsafe_token().is_some() || meta.eq_token().is_some() {
        return None;
    }
    let Some(tree) = meta.token_tree() else {
        return Some(super::InlineHint::Hint);
    };
    let mut tokens = Vec::new();
    macros::tt::tokens_of(tree.syntax(), &mut tokens);
    match tokens.as_slice() {
        [open, arg, close] if open.kind == T!['('] && close.kind == T![')'] => {
            match arg.text.as_str() {
                "always" => Some(super::InlineHint::Always),
                "never" => Some(super::InlineHint::Never),
                _ => None,
            }
        }
        _ => None,
    }
}

pub(crate) fn attr_name(attr: ast::Attr<'_>) -> Option<&str> {
    attr.meta()
        .and_then(|m| m.path())
        .filter(|p| p.qualifier().is_none())
        .and_then(|p| p.segment())
        .and_then(|s| s.name_ref())
        .map(|n| n.text())
}

/// [`check_attrs`] for fields and parameters, where rustc rejects
/// `#[derive]` as an attribute macro rather than a misplaced derive.
pub(super) fn check_inert_attrs(
    attrs: AstChildren<'_, ast::Attr<'_>>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let attrs = crate::cfg::Attrs::new(attrs);
    diagnostics.extend(
        attrs
            .errors
            .iter()
            .map(|(r, m)| Diagnostic::new(*r, m.clone())),
    );
    for attr in attrs.iter() {
        let path = attr.meta().and_then(|m| m.path());
        match path {
            Some(path) if attr_name(attr) == Some("derive") => diagnostics.push(Diagnostic::new(
                path.syntax().text_range(),
                "expected non-macro attribute, found attribute macro `derive`",
            )),
            _ => check_attr(attr, diagnostics),
        }
    }
}

/// Whether `path` names an attribute of a tool rustc registers by default
/// (`#[clippy::has_significant_drop]`, `#[rustfmt::skip]`). rustc leaves
/// these to the tool and accepts any input after the path.
fn tool_attr_path(path: ast::Path<'_>) -> bool {
    let Some(mut root) = path.qualifier() else {
        return false;
    };
    while let Some(qualifier) = root.qualifier() {
        root = qualifier;
    }
    root.segment().is_some_and(|s| {
        s.leading_colons().is_none()
            && s.generic_arg_list().is_none()
            && s.name_ref().is_some_and(|n| {
                matches!(n.text(), "clippy" | "rustfmt" | "miri" | "rust_analyzer")
            })
    })
}

/// The string literal of `#[name = "value"]`.
pub(super) fn string_value(meta: ast::Meta<'_>) -> Option<flux_syntax::SyntaxToken<'_>> {
    match meta.expr() {
        Some(ast::Expr::Literal(literal)) => literal
            .value()
            .filter(|token| token.kind() == SyntaxKind::STRING),
        _ => None,
    }
}

pub(crate) fn check_attr(attr: ast::Attr<'_>, diagnostics: &mut Vec<Diagnostic>) {
    const IGNORED: &[&str] = &[
        "allow", "warn", "deny", "forbid", "expect", "inline", "cold", "must_use", "doc",
    ];
    let name = attr_name(attr);
    if matches!(name, Some("allow" | "warn" | "deny" | "forbid" | "expect")) {
        if !valid_lint_attribute(attr) {
            diagnostics.push(Diagnostic::new(
                attr.syntax().text_range(),
                "malformed lint attribute input",
            ));
        }
        return;
    }
    if matches!(name, Some("test" | "ignore" | "should_panic")) {
        let meta = attr.meta().expect("named attribute");
        let mut tokens = Vec::new();
        if let Some(tree) = meta.token_tree() {
            macros::tt::tokens_of(tree.syntax(), &mut tokens);
        }
        if tokens.len() == 6 && tokens[4].kind == T![,] {
            tokens.remove(4);
        }
        let valid = meta.unsafe_token().is_none()
            && match name {
                Some("test") => meta.eq_token().is_none() && meta.token_tree().is_none(),
                Some("ignore") => {
                    meta.token_tree().is_none()
                        && (meta.eq_token().is_none() || string_value(meta).is_some())
                }
                _ if meta.eq_token().is_some() => string_value(meta).is_some(),
                _ => {
                    meta.token_tree().is_none()
                        || matches!(tokens.as_slice(),
                [open, key, eq, value, close] if open.kind == T!['('] && key.text.as_str() == "expected" && eq.kind == T![=] && value.kind == SyntaxKind::STRING && close.kind == T![')'])
                }
            };
        if !valid {
            diagnostics.push(Diagnostic::new(
                attr.syntax().text_range(),
                format!("malformed `{}` attribute input", name.unwrap()),
            ));
        }
        return;
    }
    // Rust treats `macro_use` on an import as an unused attribute.
    if name == Some("macro_use")
        && bare_attr(attr)
        && attr
            .syntax()
            .parent()
            .is_some_and(|p| p.kind() == SyntaxKind::USE)
    {
        return;
    }
    // This compiler hint changes diagnostic suggestions, not trait selection.
    if let Some(meta) = attr.meta()
        && meta.unsafe_token().is_none()
        && let Some(path) = meta.path()
        && path
            .segment()
            .and_then(|s| s.name_ref())
            .is_some_and(|n| n.text() == "do_not_recommend")
        && let Some(namespace) = path.qualifier()
        && namespace.qualifier().is_none()
        && namespace
            .segment()
            .and_then(|s| s.name_ref())
            .is_some_and(|n| n.text() == "diagnostic")
    {
        return;
    }
    // This is lint metadata, including when rustc warns about its placement.
    // It never substitutes for checking the annotated item or impl.
    if name == Some("automatically_derived") {
        let meta = attr.meta().expect("named attribute");
        if meta.unsafe_token().is_some() {
            diagnostics.push(Diagnostic::new(
                attr.syntax().text_range(),
                "`automatically_derived` is not an unsafe attribute",
            ));
        } else if meta.token_tree().is_some() || meta.eq_token().is_some() {
            diagnostics.push(Diagnostic::new(
                attr.syntax().text_range(),
                "malformed `automatically_derived` attribute input",
            ));
        }
        return;
    }
    if name == Some("link_name") {
        link_name_attr(attr, None, diagnostics);
        return;
    }
    if name == Some("link") {
        link_attr(attr, diagnostics);
        return;
    }
    if name == Some("deprecated") {
        deprecated_attr(attr, None, diagnostics);
        return;
    }
    if let Some(meta) = attr.meta()
        && meta.unsafe_token().is_none()
        && meta.path().is_some_and(tool_attr_path)
    {
        if attr.bang_token().is_some() {
            diagnostics.push(Diagnostic::new(
                attr.syntax().text_range(),
                "custom inner attributes are unstable",
            ));
        }
        return;
    }
    if name == Some("cfg")
        && attr.meta().is_some_and(|m| m.unsafe_token().is_none())
        && attr.syntax().parent().is_some_and(cfg_position)
    {
        return;
    }
    if name.is_some_and(|n| IGNORED.contains(&n)) {
        return;
    }
    if name == Some("derive") {
        diagnostics.push(Diagnostic::new(
            attr.syntax().text_range(),
            "`derive` may only be applied to `struct`s, `enum`s and `union`s",
        ));
        return;
    }
    if name == Some("non_exhaustive") {
        if non_exhaustive_attr(attr, diagnostics) {
            let variant = attr
                .syntax()
                .parent()
                .is_some_and(|p| p.kind() == SyntaxKind::VARIANT);
            let message = if variant {
                "non-exhaustive enum variants are not supported yet"
            } else {
                "`non_exhaustive` may only be applied to structs, enums and enum variants"
            };
            diagnostics.push(Diagnostic::new(attr.syntax().text_range(), message));
        }
        return;
    }
    let message = match name {
        Some(name) => format!("the `{name}` attribute is not supported yet"),
        None => "attributes like this are not supported yet".to_owned(),
    };
    diagnostics.push(Diagnostic::new(attr.syntax().text_range(), message));
}

pub(super) fn link_section_attr(
    attr: ast::Attr<'_>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<Symbol> {
    let range = attr.syntax().text_range();
    let meta = attr.meta()?;
    let edition = meta.path()?.syntax().tokens().next()?.edition();
    if edition == flux_syntax::Edition::E2024 && meta.unsafe_token().is_none() {
        diagnostics.push(Diagnostic::new(
            range,
            "unsafe attribute used without unsafe",
        ));
    }
    let Some(ast::Expr::Literal(literal)) = meta.expr() else {
        diagnostics.push(Diagnostic::new(
            range,
            "expected a string in `link_section`",
        ));
        return None;
    };
    let Some(token) = literal.value().filter(|t| t.kind() == SyntaxKind::STRING) else {
        diagnostics.push(Diagnostic::new(
            range,
            "expected a string in `link_section`",
        ));
        return None;
    };
    match crate::literal::unescape_str(token.text()) {
        Ok(name) => Some(Symbol::intern(&name)),
        Err(message) => {
            diagnostics.push(Diagnostic::new(range, message));
            None
        }
    }
}

/// Native names are safe string-valued attributes; unused placements have
/// no effect, as rustc's unused-attribute diagnostic does not reject them.
pub(super) fn link_name_attr(
    attr: ast::Attr<'_>,
    site: Option<&macros::CallSite<'_>>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<Symbol> {
    let range = attr.syntax().text_range();
    let meta = attr.meta()?;
    if meta.unsafe_token().is_some() {
        diagnostics.push(Diagnostic::new(
            range,
            "`link_name` is not an unsafe attribute",
        ));
        return None;
    }
    let tokens = if meta.eq_token().is_some()
        && meta.token_tree().is_none()
        && let Some(expr) = meta.expr()
    {
        if let Some(site) = site {
            macros::expand_attribute_value(expr, site, diagnostics)?
        } else {
            let mut tokens = Vec::new();
            macros::tt::tokens_of(expr.syntax(), &mut tokens);
            tokens
        }
    } else {
        Vec::new()
    };
    let literal = match tokens.as_slice() {
        [literal] if literal.kind == SyntaxKind::STRING => literal,
        _ => {
            let message = if site.is_none() && matches!(meta.expr(), Some(ast::Expr::MacroExpr(_)))
            {
                "macro-valued link names are not supported yet"
            } else {
                "malformed `link_name` attribute input"
            };
            diagnostics.push(Diagnostic::new(range, message));
            return None;
        }
    };
    let name = match crate::literal::unescape_str(literal.text.as_str()) {
        Ok(name) => name,
        Err(message) => {
            diagnostics.push(Diagnostic::new(range, message));
            return None;
        }
    };
    let name = if let Some(raw) = name.strip_prefix('\u{1}') {
        if cfg!(target_os = "macos") {
            // Keel adds the Darwin C ABI prefix during object emission.
            let Some(raw) = raw.strip_prefix('_') else {
                diagnostics.push(Diagnostic::new(
                    range,
                    "assembler link names without a leading underscore are not supported on macos",
                ));
                return None;
            };
            raw
        } else {
            raw
        }
    } else {
        &name
    };
    if name.is_empty() || name.contains('\0') {
        diagnostics.push(Diagnostic::new(
            range,
            "link name must be nonempty and contain no NUL characters",
        ));
        return None;
    }
    Some(Symbol::intern(name))
}

/// A definition's native export name, after expanding its literal value.
pub(super) fn export_name_attr(
    attr: ast::Attr<'_>,
    site: &crate::macros::CallSite<'_>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<Symbol> {
    let range = attr.syntax().text_range();
    let meta = attr.meta()?;
    let edition = meta
        .path()
        .and_then(|path| {
            path.syntax()
                .tokens()
                .find(|token| !token.kind().is_trivia())
        })
        .map_or_else(|| site.items.edition(site.module), |token| token.edition());
    if edition == flux_syntax::Edition::E2024 && meta.unsafe_token().is_none() {
        diagnostics.push(Diagnostic::new(
            range,
            "unsafe attribute used without unsafe",
        ));
    }
    let tokens = if meta.eq_token().is_some()
        && meta.token_tree().is_none()
        && let Some(expr) = meta.expr()
    {
        crate::macros::expand_attribute_value(expr, site, diagnostics)?
    } else {
        Vec::new()
    };
    let [token] = tokens.as_slice() else {
        diagnostics.push(Diagnostic::new(
            range,
            "malformed `export_name` attribute input",
        ));
        return None;
    };
    if token.kind != SyntaxKind::STRING {
        diagnostics.push(Diagnostic::new(
            range,
            "malformed `export_name` attribute input",
        ));
        return None;
    }
    let name = match crate::literal::unescape_str(token.text.as_str()) {
        Ok(name) => name,
        Err(message) => {
            diagnostics.push(Diagnostic::new(range, message));
            return None;
        }
    };
    if name.is_empty() || name.contains('\0') || name.starts_with('\u{1}') {
        diagnostics.push(Diagnostic::new(range, "unsupported `export_name` symbol"));
        return None;
    }
    Some(Symbol::intern(&name))
}

/// Literal native-library requests of the kinds the linker distinguishes:
/// `dylib` (the default), `static` and `framework`.
pub(super) fn link_attr(
    attr: ast::Attr<'_>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<NativeLibrary> {
    let range = attr.syntax().text_range();
    let meta = attr.meta()?;
    let Some(tree) = meta
        .token_tree()
        .filter(|_| meta.unsafe_token().is_none() && meta.eq_token().is_none())
    else {
        diagnostics.push(Diagnostic::new(range, "malformed `link` attribute input"));
        return None;
    };
    let tokens: Vec<_> = tree
        .syntax()
        .children_with_tokens()
        .filter(|t| !t.kind().is_trivia())
        .collect();
    // The parser reported an unclosed list.
    let [_, inner @ .., SyntaxElement::Token(close)] = &tokens[..] else {
        return None;
    };
    if close.kind() != T![')'] {
        return None;
    }
    let mut tokens = inner;
    let mut name = None;
    let mut kind = None;
    let mut wasm_import_module = None;
    while !tokens.is_empty() {
        let [
            SyntaxElement::Token(key),
            SyntaxElement::Token(eq),
            SyntaxElement::Token(value),
            rest @ ..,
        ] = tokens
        else {
            diagnostics.push(Diagnostic::new(
                range,
                "expected literal native library options",
            ));
            return None;
        };
        if eq.text() != "=" || value.kind() != SyntaxKind::STRING {
            diagnostics.push(Diagnostic::new(
                range,
                "expected literal native library options",
            ));
            return None;
        }
        let value = match crate::literal::unescape_str(value.text()) {
            Ok(value) => value,
            Err(message) => {
                diagnostics.push(Diagnostic::new(range, message));
                return None;
            }
        };
        let slot = match key.text() {
            "name" => &mut name,
            "kind" => &mut kind,
            "wasm_import_module" => &mut wasm_import_module,
            _ => {
                unsupported(diagnostics, range, "this native library option");
                return None;
            }
        };
        if slot.replace(value).is_some() {
            diagnostics.push(Diagnostic::new(range, "duplicate native library option"));
            return None;
        }
        tokens = match rest {
            [] => rest,
            [SyntaxElement::Token(comma), rest @ ..] if comma.text() == "," => rest,
            _ => {
                diagnostics.push(Diagnostic::new(range, "expected `,`"));
                return None;
            }
        };
    }
    if wasm_import_module.is_some() {
        if name.is_some() || kind.is_some() {
            diagnostics.push(Diagnostic::new(
                range,
                "`wasm_import_module` cannot be combined with other `link` options",
            ));
        }
        // WebAssembly import module names have no native linker equivalent.
        return None;
    }
    let kind = match kind.as_deref() {
        None | Some("dylib") => NativeKind::Dylib,
        Some("static") => NativeKind::Static,
        Some("framework") => NativeKind::Framework,
        Some(_) => {
            unsupported(
                diagnostics,
                range,
                "native library kinds other than dylib, static and framework",
            );
            return None;
        }
    };
    let Some(name) = name.filter(|name| !name.is_empty() && !name.contains('\0')) else {
        diagnostics.push(Diagnostic::new(
            range,
            "native library name must be nonempty and contain no NUL characters",
        ));
        return None;
    };
    if name.contains('/') || name.contains('\\') {
        unsupported(diagnostics, range, "native library path names");
        return None;
    }
    Some(NativeLibrary {
        name: Symbol::intern(&name),
        kind,
    })
}

/// Deprecation is lint metadata; validate its payload as for other accepted
/// lint attributes. Flux does not currently emit deprecation warnings.
pub(super) fn deprecated_attr(
    attr: ast::Attr<'_>,
    site: Option<&macros::CallSite<'_>>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let meta = attr.meta().expect("named attribute");
    let range = attr.syntax().text_range();
    let malformed = |diagnostics: &mut Vec<Diagnostic>| {
        diagnostics.push(Diagnostic::new(
            range,
            "malformed `deprecated` attribute input",
        ));
    };
    if meta.unsafe_token().is_some() {
        malformed(diagnostics);
        return;
    }
    if meta.eq_token().is_some() {
        let Some(expr) = meta.expr() else {
            malformed(diagnostics);
            return;
        };
        let valid = if let Some(site) = site {
            let Some(tokens) = macros::expand_attribute_value(expr, site, diagnostics) else {
                return;
            };
            matches!(tokens.as_slice(), [token] if token.kind == SyntaxKind::STRING)
        } else {
            matches!(expr, ast::Expr::Literal(literal) if literal.value().is_some_and(|token| token.kind() == SyntaxKind::STRING))
        };
        if !valid {
            malformed(diagnostics);
        }
        return;
    }
    let Some(tree) = meta.token_tree() else {
        return;
    };
    let mut tokens = Vec::new();
    macros::tt::tokens_of(tree.syntax(), &mut tokens);
    let [open, inner @ .., close] = tokens.as_slice() else {
        malformed(diagnostics);
        return;
    };
    if open.kind != T!['('] || close.kind != T![')'] {
        malformed(diagnostics);
        return;
    }
    let mut seen = Vec::new();
    let mut rest = inner;
    while !rest.is_empty() {
        let [key, eq, value, tail @ ..] = rest else {
            malformed(diagnostics);
            return;
        };
        if !matches!(key.text.as_str(), "since" | "note")
            || eq.kind != T![=]
            || value.kind != SyntaxKind::STRING
            || seen.contains(&key.text)
        {
            malformed(diagnostics);
            return;
        }
        seen.push(key.text);
        match tail {
            [] => break,
            [comma, tail @ ..] if comma.kind == T![,] => rest = tail,
            _ => {
                malformed(diagnostics);
                return;
            }
        }
    }
}

/// The hints of a `#[repr(...)]`, with their ranges; malformed ones are
/// reported as rustc does.
pub(super) fn repr_attr(
    attr: ast::Attr<'_>,
    out: &mut Vec<(Symbol, TextRange)>,
    repr_align: &mut u32,
    repr_pack: &mut Option<u32>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let meta = attr.meta();
    let malformed = |diagnostics: &mut Vec<Diagnostic>| {
        let range = meta.map_or(attr.syntax().text_range(), |m| m.syntax().text_range());
        diagnostics.push(Diagnostic::new(range, "malformed `repr` attribute input"));
    };
    let Some(tree) = meta.and_then(|m| m.token_tree()) else {
        malformed(diagnostics);
        return;
    };
    let mut items: Vec<Vec<SyntaxElement<'_>>> = vec![Vec::new()];
    for element in tree.syntax().children_with_tokens() {
        match element.kind() {
            k if k.is_trivia() => {}
            SyntaxKind::L_PAREN | SyntaxKind::R_PAREN => {}
            SyntaxKind::COMMA => items.push(Vec::new()),
            _ => items.last_mut().expect("an item").push(element),
        }
    }
    let mut hints = Vec::new();
    for item in items.iter().filter(|i| !i.is_empty()) {
        let name = match item.as_slice() {
            [name] | [name, _] => name.into_token().filter(|t| t.kind() == SyntaxKind::IDENT),
            _ => None,
        };
        let known = name.is_some_and(|n| {
            let args = item.len() == 2;
            match n.text() {
                "align" => args && item[1].kind() == SyntaxKind::TOKEN_TREE,
                "C" | "Rust" | "transparent" | "packed" | "simd" => {
                    !args || (n.text() == "packed" && item[1].kind() == SyntaxKind::TOKEN_TREE)
                }
                other => !args && REPR_INTS.contains(&other),
            }
        });
        match name {
            Some(name) if known => {
                if name.text() == "packed" && item.len() == 1 {
                    if repr_pack.is_some_and(|pack| pack != 1) {
                        diagnostics.push(Diagnostic::new(
                            name.text_range(),
                            "conflicting packed representation hints",
                        ));
                    }
                    *repr_pack = Some(1);
                }
                if name.text() == "align" || (name.text() == "packed" && item.len() == 2) {
                    let tree = item[1].into_node().expect("checked token tree");
                    let mut args: Vec<_> = tree
                        .children_with_tokens()
                        .filter(|e| {
                            !e.kind().is_trivia()
                                && !matches!(e.kind(), SyntaxKind::L_PAREN | SyntaxKind::R_PAREN)
                        })
                        .collect();
                    if args.last().is_some_and(|e| e.kind() == SyntaxKind::COMMA) {
                        args.pop();
                    }
                    let value = match args.as_slice() {
                        [arg] => arg
                            .into_token()
                            .filter(|t| t.kind() == SyntaxKind::INT_NUMBER)
                            .and_then(|t| crate::literal::parse_int(t.text()).ok()),
                        _ => None,
                    };
                    let range = tree.text_range();
                    match value {
                        Some(crate::Literal::Int { value, suffix: None })
                            if value.is_power_of_two() && value <= (1 << 29) => {
                                if name.text()=="align" {*repr_align=(*repr_align).max(value as u32);} else {
                                    if repr_pack.is_some_and(|pack|pack!=value as u32){diagnostics.push(Diagnostic::new(range,"conflicting packed representation hints"));}
                                    *repr_pack=Some(value as u32);
                                }
                            }
                        Some(crate::Literal::Int { suffix: None, .. }) => diagnostics.push(
                            Diagnostic::new(range, "invalid `repr(align)` attribute: alignment must be a power of two no larger than 2^29")),
                        _ => diagnostics.push(Diagnostic::new(range, "expected an unsuffixed integer alignment")),
                    }
                }
                hints.push((Symbol::intern(name.text()), name.text_range()));
            }
            _ => {
                malformed(diagnostics);
                return;
            }
        }
    }
    out.extend(hints);
}

/// Whether `hints`, a struct's `repr`s, say `C`; the hints flux does
/// not support are reported.
pub(super) fn struct_repr(
    hints: &[(Symbol, TextRange)],
    diagnostics: &mut Vec<Diagnostic>,
) -> bool {
    let mut c = false;
    for &(hint, range) in hints {
        match hint.as_str() {
            "C" => c = true,
            "Rust" | "align" | "transparent" | "packed" => {}
            name if REPR_INTS.contains(&name) => diagnostics.push(Diagnostic::new(
                range,
                "attribute should be applied to an enum",
            )),
            name => diagnostics.push(Diagnostic::new(
                range,
                format!("the `repr({name})` attribute is not supported yet"),
            )),
        }
    }
    c
}

/// The integer type `hints`, an enum's `repr`s, give its discriminant;
/// hints flux does not support, and conflicting ones, are reported.
/// `has_fields`: a variant has fields, which `repr(C, u8)` describes;
/// `empty`: the enum has no variants, which no `repr` describes.
pub(super) fn enum_repr(
    hints: &[(Symbol, TextRange)],
    has_fields: bool,
    empty: bool,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<Symbol> {
    let mut int = None;
    let mut c = false;
    for &(hint, range) in hints {
        match hint.as_str() {
            "C" => c = true,
            "Rust" | "align" => {}
            name if REPR_INTS.contains(&name) => {
                if int.is_some() {
                    diagnostics.push(Diagnostic::new(
                        hints[0].1,
                        "conflicting representation hints",
                    ));
                    return int;
                }
                int = Some(hint);
            }
            name => diagnostics.push(Diagnostic::new(
                range,
                format!("the `repr({name})` attribute is not supported yet"),
            )),
        }
    }
    if c && int.is_some() && !has_fields {
        diagnostics.push(Diagnostic::new(
            hints[0].1,
            "conflicting representation hints",
        ));
    }
    if let Some(&(_, range)) = hints.iter().find(|h| h.0.as_str() != "Rust")
        && empty
        && (c || int.is_some() || hints.iter().any(|h| h.0.as_str() == "align"))
    {
        diagnostics.push(Diagnostic::new(
            range,
            "unsupported representation for zero-variant enum",
        ));
    }
    int
}

fn valid_lint_attribute(attr: ast::Attr<'_>) -> bool {
    let Some(meta) = attr.meta() else {
        return false;
    };
    if meta.unsafe_token().is_some() || meta.eq_token().is_some() {
        return false;
    }
    let Some(tree) = meta.token_tree() else {
        return false;
    };
    let mut tokens = Vec::new();
    macros::tt::tokens_of(tree.syntax(), &mut tokens);
    if tokens.first().is_none_or(|t| t.kind != T!['('])
        || tokens.last().is_none_or(|t| t.kind != T![')'])
    {
        return false;
    }
    let inner = &tokens[1..tokens.len() - 1];
    let mut i = 0;
    while i < inner.len() {
        if inner[i].kind != SyntaxKind::IDENT && !inner[i].kind.is_keyword() {
            return false;
        }
        let reason = inner[i].text.as_str() == "reason";
        i += 1;
        if reason && inner.get(i).is_some_and(|t| t.kind == T![=]) {
            i += 1;
            if inner.get(i).is_none_or(|t| t.kind != SyntaxKind::STRING) {
                return false;
            }
            i += 1;
            if inner.get(i).is_some_and(|t| t.kind == T![,]) {
                i += 1;
            }
            return i == inner.len();
        }
        while inner.get(i).is_some_and(|t| t.kind == T![::])
            || (inner.get(i).is_some_and(|t| t.kind == T![:])
                && inner.get(i + 1).is_some_and(|t| t.kind == T![:]))
        {
            i += if inner[i].kind == T![::] { 1 } else { 2 };
            if inner
                .get(i)
                .is_none_or(|t| t.kind != SyntaxKind::IDENT && !t.kind.is_keyword())
            {
                return false;
            }
            i += 1;
        }
        if i == inner.len() {
            break;
        }
        if inner[i].kind != T![,] {
            return false;
        }
        i += 1;
    }
    true
}
