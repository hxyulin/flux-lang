//! The parser's view of a token stream: significant tokens only, each with
//! what it needs to know beyond the token's kind.

use crate::SyntaxKind;
use crate::lexer::{LexedStr, TokenFlags, doc_comment};

/// A doc comment between two significant tokens. The grammar does not see
/// it, but it may only stand where an attribute may.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DocComment {
    /// The significant token after it.
    pub(crate) before: u32,
    /// Its index among the lexer's tokens.
    pub(crate) token: u32,
    /// `//!` or `/*!`, which documents what it is in.
    pub(crate) inner: bool,
}

/// The kinds and flags of the significant tokens.
#[derive(Debug, Default)]
pub struct Input {
    kinds: Vec<SyntaxKind>,
    flags: Vec<TokenFlags>,
    docs: Vec<DocComment>,
    edition: crate::Edition,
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
            flags: Vec::with_capacity(lexed.len()),
            docs: Vec::new(),
            edition: lexed.edition(),
        };
        for (i, &kind) in lexed.kinds().iter().enumerate() {
            if !kind.is_trivia() {
                input.push(kind, lexed.flags(i));
            } else if kind == SyntaxKind::COMMENT
                && let Some(inner) = doc_comment(lexed.token_text(i))
            {
                input.docs.push(DocComment {
                    before: input.kinds.len() as u32,
                    token: i as u32,
                    inner,
                });
            }
        }
        input
    }

    /// Adds a token.
    #[inline]
    pub fn push(&mut self, kind: SyntaxKind, flags: TokenFlags) {
        self.kinds.push(kind);
        self.flags.push(flags);
    }

    pub(crate) fn edition(&self) -> crate::Edition {
        self.edition
    }

    pub(crate) fn docs(&self) -> &[DocComment] {
        &self.docs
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

    /// Whether token `i` has all of `flags`.
    pub(crate) fn has(&self, i: usize, flags: TokenFlags) -> bool {
        self.flags.get(i).is_some_and(|own| own.contains(flags))
    }

    /// Whether token `i` is immediately followed by token `i + 1`.
    pub fn is_joint(&self, i: usize) -> bool {
        self.has(i, TokenFlags::JOINT)
    }
}
