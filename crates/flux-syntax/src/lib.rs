//! Lexer, parser and lossless syntax trees for flux.
//!
//! Parsing happens in three stages, each a plain function over owned data:
//!
//! 1. [`LexedStr::new`] splits text into tokens, trivia included.
//! 2. The parser reads the significant token kinds and emits events.
//! 3. [`build_tree`] combines events and tokens into a [`SyntaxTree`].
//!
//! A [`SyntaxTree`] is a few flat arrays that own the text, so it is
//! `Send + Sync` and files can be parsed on separate threads. A
//! [`SyntaxNode`] is a `Copy` handle into it: a reference and an index.
//!
//! ```
//! let parse = flux_syntax::parse_source_file("fn main() {}");
//! assert!(parse.errors().is_empty());
//! assert_eq!(parse.root().to_string(), "fn main() {}");
//! ```

pub mod ast;
mod build;
pub mod lexer;
pub mod parser;
mod syntax_kind;
mod tree;

pub use build::build_tree;
pub use lexer::LexedStr;
pub use syntax_kind::SyntaxKind;
pub use tree::{
    CfgOptions, Children, ChildrenWithTokens, NodeId, PanicStrategy, SyntaxElement, SyntaxNode,
    SyntaxToken, SyntaxTree, TextRange, TokenOrigin,
};

/// Rust edition of one source crate. The default standalone-file mode is 2024.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Edition {
    E2015,
    E2018,
    E2021,
    #[default]
    E2024,
}

/// A problem found while lexing or parsing. Parsing always produces a
/// tree; errors describe where it differs from valid flux.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SyntaxError {
    pub message: String,
    pub range: TextRange,
}

/// The result of parsing: a tree and its errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parse {
    tree: SyntaxTree,
    errors: Vec<SyntaxError>,
}

impl Parse {
    pub fn tree(&self) -> &SyntaxTree {
        &self.tree
    }

    pub fn root(&self) -> SyntaxNode<'_> {
        self.tree.root()
    }

    /// Assigns a physical fragment a distinct coordinate interval. Raw ranges
    /// still index its text; mapped ranges can cross body/file boundaries.
    pub fn with_source_offset(mut self, base: u32) -> Self {
        let origins: Vec<_> = self
            .root()
            .tokens()
            .filter(|token| !token.kind().is_trivia())
            .map(|token| {
                let range = token.raw_range();
                (
                    range.start(),
                    TokenOrigin {
                        range: TextRange::new(base + range.start(), base + range.end()),
                        group: 1,
                        ctxt: 0,
                    },
                )
            })
            .collect();
        self.tree.set_source_origins(
            &origins,
            TextRange::new(base, base + self.tree.text().len() as u32),
        );
        for error in &mut self.errors {
            error.range = TextRange::new(base + error.range.start(), base + error.range.end());
        }
        self
    }

    /// Attaches compilation inputs without changing the source or its ranges.
    pub fn with_cfg_options(mut self, cfg: Option<std::sync::Arc<CfgOptions>>) -> Self {
        self.tree.set_cfg_options(cfg);
        self
    }

    /// Records the call in the source that led to this macro expansion.
    pub fn with_outermost_call(mut self, call: Option<TextRange>) -> Self {
        self.tree.set_outermost_call(call);
        self
    }

    /// The root as a typed node.
    pub fn source_file(&self) -> ast::SourceFile<'_> {
        ast::AstNode::cast(self.root()).expect("the root is a SOURCE_FILE")
    }

    pub fn errors(&self) -> &[SyntaxError] {
        &self.errors
    }

    /// The tree, one element per line, followed by the errors. Used by
    /// snapshot tests and `flux parse`.
    pub fn debug_dump(&self) -> String {
        let mut out = format!("{:#?}", self.root());
        for error in &self.errors {
            out.push_str(&format!("error {:?}: {}\n", error.range, error.message));
        }
        out
    }
}

/// Parses a whole source file, copying `text` into the tree.
pub fn parse_source_file(text: &str) -> Parse {
    parse_source_text(text.into())
}

/// Parses a whole source file, which the tree takes ownership of.
pub fn parse_source_text(text: Box<str>) -> Parse {
    parse_source_text_with_edition(text, Edition::E2024)
}

/// Parses owned source under the selected crate edition.
pub fn parse_source_text_with_edition(text: Box<str>, edition: Edition) -> Parse {
    let lexed = LexedStr::for_source(&text, edition);
    let input = parser::Input::from_lexed(&lexed);
    let output = parser::parse_source_file(&input);
    let (parts, errors) = build::build(lexed, output);
    Parse {
        tree: parts.into_tree(text),
        errors,
    }
}

/// Parses an included physical file in the syntactic position of `include!`.
/// Ranges and hygiene belong to this file, rather than the macro invocation.
pub fn parse_included_source(
    text: Box<str>,
    fragment: parser::Fragment,
    edition: Edition,
) -> Parse {
    let lexed = LexedStr::for_included(&text, edition);
    let input = parser::Input::from_lexed(&lexed);
    let output = parser::parse_expansion(&input, fragment);
    let (parts, errors) = build::build(lexed, output);
    let tree = parts.into_tree(text);
    Parse { tree, errors }
}

/// Parses the text of a macro expansion as `fragment` (see
/// [`parser::parse_expansion`]). `origins` gives, for each of the
/// expander's tokens, the offset in `text` it starts at and where it
/// came from, which become the tree's ranges, as do its errors'; nodes
/// without one place of their own are at `call_site`.
pub fn parse_expansion(
    text: Box<str>,
    origins: &[(u32, TokenOrigin)],
    call_site: TextRange,
    fragment: parser::Fragment,
) -> Parse {
    parse_expansion_with_edition(text, origins, call_site, fragment, Edition::E2024)
}

/// Parses an expansion under its source crate edition.
pub fn parse_expansion_with_edition(
    text: Box<str>,
    origins: &[(u32, TokenOrigin)],
    call_site: TextRange,
    fragment: parser::Fragment,
    edition: Edition,
) -> Parse {
    parse_expansion_with_token_kinds(text, origins, &[], call_site, fragment, edition)
}

impl TokenOrigin {
    /// What the parser knows of a macro expander's token of kind `kind`: a
    /// `(` may stand for the invisible delimiter of a fragment.
    pub fn token_flags(self, kind: SyntaxKind) -> lexer::TokenFlags {
        if kind != SyntaxKind::L_PAREN {
            lexer::TokenFlags::default()
        } else if self.is_type_fragment() {
            lexer::TokenFlags::INVISIBLE_PAREN.with(lexer::TokenFlags::TYPE_PAREN)
        } else if self.is_stmt_fragment() {
            lexer::TokenFlags::INVISIBLE_PAREN.with(lexer::TokenFlags::STMT_PAREN)
        } else if self.is_expr_fragment() {
            lexer::TokenFlags::INVISIBLE_PAREN
        } else {
            lexer::TokenFlags::default()
        }
    }
}

/// Parses expanded tokens without changing identifiers from their source
/// edition when a macro crosses a crate edition boundary.
pub fn parse_expansion_with_token_kinds(
    text: Box<str>,
    origins: &[(u32, TokenOrigin)],
    kinds: &[(u32, SyntaxKind)],
    call_site: TextRange,
    fragment: parser::Fragment,
    edition: Edition,
) -> Parse {
    let mut lexed = LexedStr::with_edition(&text, edition);
    lexed.set_token_kinds(kinds);
    let mut input = parser::Input::with_edition(edition);
    for (index, &kind) in lexed.kinds().iter().enumerate() {
        if kind.is_trivia() {
            continue;
        }
        let mut flags = lexed.flags(index);
        if kind == T!['(']
            && let Ok(at) =
                origins.binary_search_by_key(&lexed.token_start(index), |(start, _)| *start)
        {
            flags = flags.with(origins[at].1.token_flags(kind));
        }
        input.push(kind, flags);
    }
    let output = parser::parse_expansion(&input, fragment);
    let (parts, mut errors) = build::build(lexed, output);
    let mut tree = parts.into_tree(text);
    tree.set_origins(origins, call_site);
    for error in &mut errors {
        error.range = tree.map_text_range(error.range);
    }
    Parse { tree, errors }
}

impl Parse {
    /// Retains each macro token's source edition after parser compaction.
    pub fn with_token_editions(mut self, editions: &[(u32, Edition)]) -> Self {
        self.tree.set_token_editions(editions);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Parse>();
    }

    #[test]
    fn configured_parses_share_syntax_and_keep_independent_spans() {
        let parse = parse_source_file("fn f() {}");
        let root = parse.root();
        assert_eq!(root.first_child().unwrap().parent(), Some(root));

        let cfg = std::sync::Arc::new(CfgOptions {
            debug_assertions: false,
            ..CfgOptions::default()
        });
        let configured = parse.clone().with_cfg_options(Some(cfg.clone()));
        assert!(std::ptr::eq(parse.tree().text(), configured.tree().text()));
        assert_eq!(configured.tree().cfg_options(), Some(&cfg));
        assert_eq!(parse.tree().cfg_options(), None);
        assert_eq!(
            configured.root().first_child().unwrap().parent(),
            Some(configured.root())
        );

        let relocated = configured.clone().with_source_offset(100);
        assert_eq!(relocated.root().text_range(), TextRange::new(100, 109));
        assert_eq!(configured.root().text_range(), TextRange::new(0, 9));
        assert_eq!(relocated.root().raw_range(), configured.root().raw_range());
        assert_eq!(relocated.root().text(), configured.root().text());
    }

    #[test]
    fn navigation() {
        let parse = parse_source_file("// c\nfn f(a: u8) {}\n");
        let root = parse.root();
        assert_eq!(root.kind(), SyntaxKind::SOURCE_FILE);
        let f = root.first_child().unwrap();
        assert_eq!(f.kind(), SyntaxKind::FN);
        assert_eq!(f.text(), "// c\nfn f(a: u8) {}");
        assert_eq!(f.parent(), Some(root));
        assert_eq!(root.parent(), None);
        let params = f
            .children()
            .find(|n| n.kind() == SyntaxKind::PARAM_LIST)
            .unwrap();
        assert_eq!(params.text(), "(a: u8)");
        for node in root.descendants().skip(1) {
            let parent = node.parent().unwrap();
            assert!(parent.children().any(|c| c == node));
        }
        let kinds: Vec<_> = f.children_with_tokens().map(|e| e.kind()).collect();
        use SyntaxKind::*;
        assert_eq!(
            kinds,
            [
                COMMENT, WHITESPACE, FN_KW, WHITESPACE, NAME, PARAM_LIST, WHITESPACE, BLOCK_EXPR
            ]
        );
        parse.tree().validate().unwrap();
    }

    #[test]
    fn with_source_offset_is_not_an_expansion() {
        let parse =
            parse_included_source("fn f() {}".into(), parser::Fragment::Items, Edition::E2024)
                .with_source_offset(100);
        assert!(!parse.tree().is_expansion());
        assert_eq!(parse.root().text_range(), TextRange::new(100, 109));

        let expansion = parse_expansion(
            "fn f() {}".into(),
            &[],
            TextRange::new(10, 20),
            parser::Fragment::Items,
        );
        assert!(expansion.tree().is_expansion());
    }

    #[test]
    fn node_ctxt_skips_leading_attached_trivia() {
        let text = "// attached\nfn f() {}";
        let fn_offset = text.find("fn").unwrap() as u32;
        let origins = [(
            fn_offset,
            TokenOrigin {
                range: TextRange::new(0, 2),
                group: 1,
                ctxt: 42,
            },
        )];
        let parse = parse_expansion(
            text.into(),
            &origins,
            TextRange::new(0, 2),
            parser::Fragment::Items,
        );
        let fn_node = parse.root().first_child().unwrap();
        assert_eq!(fn_node.kind(), SyntaxKind::FN);
        assert_eq!(fn_node.tokens().next().unwrap().kind(), SyntaxKind::COMMENT);
        assert_eq!(fn_node.ctxt(), 42);
    }

    #[test]
    fn token_editions_ignore_sentinel_and_sort_unsorted_entries() {
        let text = "fn f() { let a = 1; }";
        let a_off = text.find('a').unwrap() as u32;
        let let_off = text.find("let").unwrap() as u32;
        let end_off = text.len() as u32;
        let parse = parse_source_file(text).with_token_editions(&[
            (end_off, Edition::E2015),
            (a_off, Edition::E2018),
            (let_off, Edition::E2015),
        ]);
        let let_tok = parse.root().tokens().find(|t| t.text() == "let").unwrap();
        let a_tok = parse.root().tokens().find(|t| t.text() == "a").unwrap();
        assert_eq!(let_tok.edition(), Edition::E2015);
        assert_eq!(a_tok.edition(), Edition::E2018);
    }

    #[test]
    fn trivia_attachment_handles_whitespace_blank_lines_and_doc_comments() {
        let detached = parse_source_file("// section\n   \nfn f() {}");
        let fn_node = detached.root().first_child().unwrap();
        assert_eq!(fn_node.text(), "fn f() {}");

        let outer_doc = parse_source_file("/// doc\n   \nfn f() {}");
        let fn_node = outer_doc.root().first_child().unwrap();
        assert_eq!(fn_node.text(), "/// doc\n   \nfn f() {}");

        let block_doc = parse_source_file("/** block doc */\n\nfn f() {}");
        let fn_node = block_doc.root().first_child().unwrap();
        assert_eq!(fn_node.text(), "/** block doc */\n\nfn f() {}");

        let mixed = parse_source_file("//! inner\n\n// header\n   \n/// outer\n   \nfn f() {}");
        let fn_node = mixed.root().first_child().unwrap();
        assert_eq!(fn_node.text(), "/// outer\n   \nfn f() {}");
    }

    #[test]
    fn range_patterns_allow_global_path_ends() {
        for src in [
            "fn f(x: u8) { match x { ..::core::u8::MAX => {} _ => {} } }",
            "fn f(x: u8) { match x { 0..::core::u8::MAX => {} _ => {} } }",
            "fn f(x: u8) { match x { (..::core::u8::MAX) => {} _ => {} } }",
        ] {
            let parse = parse_source_file(src);
            assert!(parse.errors().is_empty(), "{src}: {}", parse.debug_dump());
            assert!(
                parse
                    .root()
                    .descendants()
                    .any(|n| n.kind() == SyntaxKind::RANGE_PAT),
                "{src}: {}",
                parse.debug_dump()
            );
        }
    }

    #[test]
    fn unsafe_static_allowed_in_extern_and_rejected_outside() {
        let ok = parse_source_file(
            "unsafe extern \"C\" { unsafe static X: u32; pub unsafe static mut Y: u32; }",
        );
        assert!(ok.errors().is_empty(), "{}", ok.debug_dump());

        let err = parse_source_file("unsafe static X: u32 = 0;");
        assert!(!err.errors().is_empty());
    }

    #[test]
    fn move_blocks_only_allowed_after_async() {
        let ok = parse_source_file("fn f() { let _ = async move { 1 }; }");
        assert!(ok.errors().is_empty(), "{}", ok.debug_dump());

        for bad in [
            "fn f() { let _ = unsafe move { 1 }; }",
            "fn f() { let _ = const move { 1 }; }",
        ] {
            let parse = parse_source_file(bad);
            assert!(!parse.errors().is_empty(), "{bad} should fail");
        }
    }

    #[test]
    fn literal_fragment_rejects_negated_non_numbers() {
        for ok in ["1", "-1", "-1.5", "true", "\"abc\"", "'a'"] {
            let parse = parse_expansion(
                ok.into(),
                &[],
                TextRange::empty(0),
                parser::Fragment::Literal,
            );
            assert!(parse.errors().is_empty(), "{ok}: {}", parse.debug_dump());
        }
        for bad in ["-true", "-false", "-\"abc\"", "-'a'", "-b'a'"] {
            let parse = parse_expansion(
                bad.into(),
                &[],
                TextRange::empty(0),
                parser::Fragment::Literal,
            );
            assert!(!parse.errors().is_empty(), "{bad} should fail");
        }
    }

    #[test]
    fn captured_stmt_error_paths_consume_closing_paren() {
        for text in ["() let x = 1;", "(,) let x = 1;", "(#[a]) let x = 1;"] {
            let origins = [(
                0u32,
                TokenOrigin {
                    range: TextRange::new(0, 1),
                    group: TokenOrigin::STMT_FRAGMENT | 1,
                    ctxt: 0,
                },
            )];
            let parse = parse_expansion(
                text.into(),
                &origins,
                TextRange::empty(0),
                parser::Fragment::Stmts,
            );
            assert!(!parse.errors().is_empty(), "{text}");
            assert!(
                parse
                    .root()
                    .descendants()
                    .any(|n| n.kind() == SyntaxKind::LET_STMT),
                "subsequent statement should still parse for {text}: {}",
                parse.debug_dump()
            );
        }
    }
}
