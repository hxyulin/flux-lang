//! The parser's view of a token stream: significant tokens only, each with
//! a flag saying whether it touches the next one.

use crate::SyntaxKind;
use crate::lexer::LexedStr;

/// Non-trivia token kinds, plus a "joint" bit per token. Token `i` is joint
/// when token `i + 1` follows it with no trivia in between, which is how
/// the parser tells `>>` from `> >`.
#[derive(Debug, Default)]
pub struct Input {
    kinds: Vec<SyntaxKind>,
    edition: crate::Edition,
    joint: Vec<u64>,
    /// Identifiers spelled `union`, excluding raw identifiers.
    union_keywords: Vec<u64>,
    dyn_keywords: Vec<u64>,
    safe_keywords: Vec<u64>,
    default_keywords: Vec<u64>,
    invisible_parens: Vec<u64>,
    type_parens: Vec<usize>,
    stmt_parens: Vec<usize>,
}

impl Input {
    /// Creates a manually assembled stream under its original source edition.
    pub fn with_edition(edition: crate::Edition) -> Self {
        Self {
            edition,
            ..Self::default()
        }
    }

    pub fn from_lexed(lexed: &LexedStr<'_>) -> Input {
        let mut input = Input {
            kinds: Vec::with_capacity(lexed.len()),
            edition: lexed.edition(),
            joint: Vec::with_capacity(lexed.len() / 64 + 1),
            union_keywords: Vec::with_capacity(lexed.len() / 64 + 1),
            dyn_keywords: Vec::with_capacity(lexed.len() / 64 + 1),
            safe_keywords: Vec::with_capacity(lexed.len() / 64 + 1),
            default_keywords: Vec::with_capacity(lexed.len() / 64 + 1),
            invisible_parens: Vec::with_capacity(lexed.len() / 64 + 1),
            type_parens: Vec::new(),
            stmt_parens: Vec::new(),
        };
        let mut was_joint = false;
        for (i, &kind) in lexed.kinds().iter().enumerate() {
            if kind.is_trivia() {
                was_joint = false;
                continue;
            }
            if was_joint {
                input.set_last_joint();
            }
            input.push_contextual(kind, lexed.is_union_keyword(i), lexed.is_dyn_keyword(i));
            if lexed.is_safe_keyword(i) {
                input.set_last_safe_keyword();
            }
            if lexed.is_default_keyword(i) {
                input.set_last_default_keyword();
            }
            was_joint = i + 1 < lexed.len() && !lexed.kind(i + 1).is_trivia();
        }
        input
    }

    /// Adds a token and its lexer-supplied contextual classification. The
    /// grammar still sees `IDENT` except where it requests a keyword.
    pub fn push(&mut self, kind: SyntaxKind, is_union: bool) {
        self.push_contextual(kind, is_union, false);
    }

    pub fn push_contextual(&mut self, kind: SyntaxKind, is_union: bool, is_dyn: bool) {
        let idx = self.kinds.len();
        if idx.is_multiple_of(64) {
            self.joint.push(0);
            self.union_keywords.push(0);
            self.dyn_keywords.push(0);
            self.safe_keywords.push(0);
            self.default_keywords.push(0);
            self.invisible_parens.push(0);
        }
        if kind == SyntaxKind::IDENT && is_union {
            self.union_keywords[idx / 64] |= 1 << (idx % 64);
        }
        self.kinds.push(kind);
        if kind == SyntaxKind::IDENT && is_dyn {
            self.dyn_keywords[idx / 64] |= 1 << (idx % 64);
        }
    }

    /// Classifies the last identifier as a contextual `safe` qualifier.
    pub fn set_last_safe_keyword(&mut self) {
        let index = self.kinds.len() - 1;
        debug_assert_eq!(self.kinds[index], SyntaxKind::IDENT);
        self.safe_keywords[index / 64] |= 1 << (index % 64);
    }

    /// Classifies the last identifier as a contextual `default` qualifier.
    pub fn set_last_default_keyword(&mut self) {
        let index = self.kinds.len() - 1;
        debug_assert_eq!(self.kinds[index], SyntaxKind::IDENT);
        self.default_keywords[index / 64] |= 1 << (index % 64);
    }

    /// Marks expander-inserted grouping, which preserves expression precedence
    /// without changing whether the captured expression can omit a semicolon.
    pub fn set_last_invisible_paren(&mut self) {
        let index = self.kinds.len() - 1;
        debug_assert_eq!(self.kinds[index], SyntaxKind::L_PAREN);
        self.invisible_parens[index / 64] |= 1 << (index % 64);
    }

    pub(crate) fn is_invisible_paren(&self, index: usize) -> bool {
        self.invisible_parens
            .get(index / 64)
            .is_some_and(|word| word & (1 << (index % 64)) != 0)
    }

    /// Marks the last opening delimiter as an invisible type fragment.
    pub fn set_last_type_paren(&mut self) {
        self.set_last_invisible_paren();
        self.type_parens.push(self.kinds.len() - 1);
    }

    pub(crate) fn is_type_paren(&self, index: usize) -> bool {
        self.type_parens.binary_search(&index).is_ok()
    }

    /// Marks the last opening delimiter as an invisible statement fragment.
    pub fn set_last_stmt_paren(&mut self) {
        self.set_last_invisible_paren();
        self.stmt_parens.push(self.kinds.len() - 1);
    }

    pub(crate) fn is_stmt_paren(&self, index: usize) -> bool {
        self.stmt_parens.binary_search(&index).is_ok()
    }

    /// Marks the last token pushed as joint with the next.
    pub fn set_last_joint(&mut self) {
        let idx = self.kinds.len() - 1;
        self.joint[idx / 64] |= 1 << (idx % 64);
    }

    pub(crate) fn edition(&self) -> crate::Edition {
        self.edition
    }

    pub fn len(&self) -> usize {
        self.kinds.len()
    }

    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty()
    }

    /// The kind of token `i`, or `EOF` past the end.
    pub fn kind(&self, i: usize) -> SyntaxKind {
        self.kinds.get(i).copied().unwrap_or(SyntaxKind::EOF)
    }

    pub(crate) fn is_union_keyword(&self, i: usize) -> bool {
        self.union_keywords
            .get(i / 64)
            .is_some_and(|word| word & (1 << (i % 64)) != 0)
    }

    pub(crate) fn is_dyn_keyword(&self, i: usize) -> bool {
        self.dyn_keywords
            .get(i / 64)
            .is_some_and(|word| word & (1 << (i % 64)) != 0)
    }

    pub(crate) fn is_safe_keyword(&self, i: usize) -> bool {
        self.safe_keywords
            .get(i / 64)
            .is_some_and(|word| word & (1 << (i % 64)) != 0)
    }

    pub(crate) fn is_default_keyword(&self, i: usize) -> bool {
        self.default_keywords
            .get(i / 64)
            .is_some_and(|word| word & (1 << (i % 64)) != 0)
    }

    /// Whether token `i` is immediately followed by token `i + 1`.
    pub fn is_joint(&self, i: usize) -> bool {
        i < self.kinds.len() && self.joint[i / 64] & (1 << (i % 64)) != 0
    }
}
