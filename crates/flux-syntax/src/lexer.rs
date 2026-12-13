//! Converts source text into a flat token stream.
//!
//! The lexer is context-free and never fails: unknown characters become
//! `ERROR` tokens and malformed literals are reported as errors on otherwise
//! normal tokens. Every byte of the input belongs to exactly one token,
//! including whitespace and comments, so the tree built from these tokens
//! reproduces the source exactly.
//!
//! The result, [`LexedStr`], is a struct of arrays (kinds and offsets) with
//! no references into a tree. It can be produced on one thread and parsed
//! on another, and the parser sees only the kinds.
//!
//! The lexer works on bytes. Rust source is overwhelmingly ASCII, so every
//! decision is made on a byte first and a `char` is decoded only when a
//! byte is outside ASCII. Comments and string bodies are skipped with
//! `memchr`, which compares many bytes per instruction.

use crate::SyntaxKind::{self, *};
use crate::TextRange;

/// The tokens of a source text, trivia included.
#[derive(Debug, Clone)]
pub struct LexedStr<'a> {
    text: &'a str,
    edition: crate::Edition,
    kinds: Vec<SyntaxKind>,
    /// Byte offset of each token, plus one final entry at `text.len()`.
    starts: Vec<u32>,
    errors: Vec<LexError>,
}

/// A malformed token: an unterminated literal, an unknown character, or
/// similar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LexError {
    pub token: usize,
    pub message: String,
}

/// What the parser knows about a token besides its kind. The grammar still
/// sees `IDENT` for a contextual keyword, except where it asks for one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenFlags(u16);

impl TokenFlags {
    /// The next token follows with no trivia in between, which is how the
    /// parser tells `>>` from `> >`.
    pub const JOINT: TokenFlags = TokenFlags(1 << 0);
    pub(crate) const UNION: TokenFlags = TokenFlags(1 << 1);
    pub(crate) const DYN: TokenFlags = TokenFlags(1 << 2);
    pub(crate) const SAFE: TokenFlags = TokenFlags(1 << 3);
    pub(crate) const DEFAULT: TokenFlags = TokenFlags(1 << 4);
    pub(crate) const RAW: TokenFlags = TokenFlags(1 << 5);
    pub(crate) const MACRO_RULES: TokenFlags = TokenFlags(1 << 6);
    /// A `(` the macro expander wrote around a fragment. It preserves the
    /// fragment's precedence without being written in the source.
    pub(crate) const INVISIBLE_PAREN: TokenFlags = TokenFlags(1 << 7);
    /// An invisible `(` around a type.
    pub(crate) const TYPE_PAREN: TokenFlags = TokenFlags(1 << 8);
    /// An invisible `(` around a statement.
    pub(crate) const STMT_PAREN: TokenFlags = TokenFlags(1 << 9);

    /// Classifies a token by its text: an identifier may be a contextual
    /// keyword. Raw identifiers (`r#union`) never are.
    #[inline]
    pub fn of_text(kind: SyntaxKind, text: &str) -> TokenFlags {
        if kind != SyntaxKind::IDENT {
            return TokenFlags::default();
        }
        match text {
            "union" => Self::UNION,
            "dyn" => Self::DYN,
            "safe" => Self::SAFE,
            "default" => Self::DEFAULT,
            "raw" => Self::RAW,
            "macro_rules" => Self::MACRO_RULES,
            _ => TokenFlags::default(),
        }
    }

    /// Whether these include all of `other`.
    pub const fn contains(self, other: TokenFlags) -> bool {
        self.0 & other.0 == other.0
    }

    /// Both sets of flags.
    pub const fn with(self, other: TokenFlags) -> TokenFlags {
        TokenFlags(self.0 | other.0)
    }
}

impl<'a> LexedStr<'a> {
    pub fn new(text: &'a str) -> LexedStr<'a> {
        Self::with_edition(text, crate::Edition::E2024)
    }

    /// Retains token kinds selected in the edition of their original source.
    pub(crate) fn set_token_kinds(&mut self, kinds: &[(u32, SyntaxKind)]) {
        let token_starts = &self.starts[..self.kinds.len()];
        for &(start, kind) in kinds {
            if let Ok(index) = token_starts.binary_search(&start) {
                self.kinds[index] = kind;
            }
        }
    }

    /// Lexes keywords using the source crate edition.
    pub fn with_edition(text: &'a str, edition: crate::Edition) -> LexedStr<'a> {
        Self::lex(text, edition, Origin::Tokens)
    }

    /// Lexes a source file, including any shebang or frontmatter at its start.
    pub fn for_source(text: &'a str, edition: crate::Edition) -> LexedStr<'a> {
        Self::lex(text, edition, Origin::SourceFile)
    }

    /// Lexes a file named by `include!`, which may start with a shebang but
    /// has no frontmatter: `---` there is three operators.
    pub fn for_included(text: &'a str, edition: crate::Edition) -> LexedStr<'a> {
        Self::lex(text, edition, Origin::IncludedFile)
    }

    fn lex(text: &'a str, edition: crate::Edition, origin: Origin) -> LexedStr<'a> {
        assert!(
            u32::try_from(text.len()).is_ok(),
            "source files are limited to 4 GiB"
        );
        // Rust averages a little over one token per four bytes, trivia
        // included; denser files would grow the arrays, copying them.
        // The tree built from them frees what is left over.
        let capacity = text.len() / 3 + 1;
        let mut lexer = Lexer {
            text,
            bytes: text.as_bytes(),
            pos: 0,
            origin,
            res: LexedStr {
                text,
                edition,
                kinds: Vec::with_capacity(capacity),
                starts: Vec::with_capacity(capacity + 1),
                errors: Vec::new(),
            },
        };
        if origin != Origin::Tokens {
            lexer.source_header();
        }
        while lexer.pos < text.len() {
            lexer.token();
        }
        if edition != crate::Edition::E2024 {
            for kind in &mut lexer.res.kinds {
                if *kind == GEN_KW {
                    *kind = IDENT;
                }
                if edition == crate::Edition::E2015
                    && matches!(*kind, ASYNC_KW | AWAIT_KW | DYN_KW | TRY_KW)
                {
                    *kind = IDENT;
                }
            }
        }
        lexer.res.starts.push(text.len() as u32);
        lexer.res
    }

    /// The source edition used to classify keywords.
    pub fn edition(&self) -> crate::Edition {
        self.edition
    }

    pub fn text(&self) -> &'a str {
        self.text
    }

    /// Number of tokens, excluding the end of input.
    pub fn len(&self) -> usize {
        self.kinds.len()
    }

    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty()
    }

    pub fn kind(&self, i: usize) -> SyntaxKind {
        self.kinds[i]
    }

    pub fn kinds(&self) -> &[SyntaxKind] {
        &self.kinds
    }

    pub fn token_text(&self, i: usize) -> &'a str {
        &self.text[self.starts[i] as usize..self.starts[i + 1] as usize]
    }

    /// What the parser knows about token `i` besides its kind: it reads
    /// these flags, never the source text.
    #[inline]
    pub fn flags(&self, i: usize) -> TokenFlags {
        let flags = match self.kinds[i] {
            IDENT => TokenFlags::of_text(IDENT, self.token_text(i)),
            _ => TokenFlags::default(),
        };
        match self.kinds.get(i + 1) {
            Some(next) if !next.is_trivia() => flags.with(TokenFlags::JOINT),
            _ => flags,
        }
    }

    pub fn token_range(&self, i: usize) -> TextRange {
        TextRange::new(self.starts[i], self.starts[i + 1])
    }

    /// Byte offset where token `i` starts; `i == len()` gives the end.
    pub fn token_start(&self, i: usize) -> u32 {
        self.starts[i]
    }

    pub fn errors(&self) -> &[LexError] {
        &self.errors
    }

    /// The token kinds, the start offsets (with a final entry at the end of
    /// the text) and the errors, for reuse by the tree builder.
    pub(crate) fn into_parts(self) -> (Vec<SyntaxKind>, Vec<u32>, Vec<LexError>) {
        (self.kinds, self.starts, self.errors)
    }
}

/// Where a text comes from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    SourceFile,
    IncludedFile,
    /// Text written from tokens, as a macro expansion's is. Its tokens were
    /// read from source files of any edition, so it can hold what a file
    /// may not.
    Tokens,
}

struct Lexer<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
    origin: Origin,
    res: LexedStr<'a>,
}

impl Lexer<'_> {
    fn source_header(&mut self) {
        if self.text.starts_with('\u{feff}') {
            self.push(WHITESPACE, 0, None);
            self.pos = '\u{feff}'.len_utf8();
        }
        let start = self.pos;
        if self.text[start..].starts_with("#!") {
            self.pos += 2;
            if self.shebang_is_inner_attribute() {
                self.pos = start;
            } else {
                self.pos = start + self.text[start..].lines().next().unwrap_or_default().len();
                self.push(SHEBANG, start, None);
            }
        }

        if self.origin == Origin::IncludedFile {
            return;
        }

        let start = self.pos;
        self.whitespace();
        if self.pos > start {
            self.push(WHITESPACE, start, None);
        }
        if self.text[self.pos..].starts_with("---") {
            self.frontmatter(self.pos > start && self.bytes[self.pos - 1] != b'\n');
        }
    }

    fn shebang_is_inner_attribute(&mut self) -> bool {
        loop {
            self.whitespace();
            let rest = &self.text[self.pos..];
            if rest.starts_with("//")
                && !rest.starts_with("//!")
                && (!rest.starts_with("///") || rest.starts_with("////"))
            {
                self.pos += rest.find('\n').unwrap_or(rest.len());
            } else if rest.starts_with("/*")
                && !rest.starts_with("/*!")
                && (!rest.starts_with("/**")
                    || rest.starts_with("/***")
                    || rest.starts_with("/**/"))
            {
                self.pos += 2;
                if self.block_comment().is_some() {
                    return false;
                }
            } else {
                return rest.starts_with('[');
            }
        }
    }

    fn frontmatter(&mut self, indented: bool) {
        let start = self.pos;
        let rest = &self.text[start..];
        let opening = rest.lines().next().unwrap_or_default();
        let width = opening.bytes().take_while(|&b| b == b'-').count();
        let fence = &opening[..width];
        let info = opening[width..].trim_matches(is_whitespace);
        let mut chars = info.chars();
        let invalid_info = chars.next().is_some_and(|c| {
            !is_ident_start(c) || !chars.all(|c| is_ident_continue(c) || matches!(c, '-' | '.'))
        });
        self.pos += rest.find('\n').unwrap_or(rest.len());
        let mut closing = None;
        while self.pos < self.text.len() {
            let line_start = self.pos + 1;
            let line = &self.text[line_start..];
            self.pos = line_start + line.find('\n').unwrap_or(line.len());
            if let Some(suffix) = self.text[line_start..self.pos].strip_prefix(fence) {
                closing = Some(suffix.chars().all(is_whitespace));
                break;
            }
        }
        let error = if indented {
            Some("invalid preceding whitespace for frontmatter opening")
        } else if invalid_info {
            Some("invalid infostring for frontmatter")
        } else {
            match closing {
                Some(true) => None,
                Some(false) => Some("frontmatter close does not match the opening"),
                None => Some("unclosed frontmatter"),
            }
        };
        self.push(FRONTMATTER, start, error.map(str::to_owned));
    }

    /// The byte `n` ahead, or 0 past the end. Callers compare against
    /// non-zero bytes only, so the sentinel never matches by accident.
    #[inline]
    fn byte(&self, n: usize) -> u8 {
        self.bytes.get(self.pos + n).copied().unwrap_or(0)
    }

    /// The character starting at byte offset `i`, which must be a
    /// character boundary.
    #[inline]
    fn char_at(&self, i: usize) -> Option<char> {
        match *self.bytes.get(i)? {
            b if b < 0x80 => Some(b as char),
            _ => self.text[i..].chars().next(),
        }
    }

    fn push(&mut self, kind: SyntaxKind, start: usize, error: Option<String>) {
        if let Some(message) = error {
            self.res.errors.push(LexError {
                token: self.res.kinds.len(),
                message,
            });
        }
        self.res.kinds.push(kind);
        self.res.starts.push(start as u32);
    }

    fn token(&mut self) {
        let start = self.pos;
        let b = self.bytes[start];
        let mut error = None;
        let kind = match b {
            b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C => {
                self.pos += 1;
                self.whitespace();
                WHITESPACE
            }
            b'/' if self.byte(1) == b'/' => {
                self.pos = match memchr::memchr(b'\n', &self.bytes[start..]) {
                    Some(i) => start + i,
                    None => self.bytes.len(),
                };
                COMMENT
            }
            b'/' if self.byte(1) == b'*' => {
                self.pos += 2;
                error = self.block_comment();
                COMMENT
            }
            b'\'' => {
                self.pos += 1;
                self.quote(&mut error)
            }
            b'"' => {
                self.pos += 1;
                error = self.quoted_string();
                STRING
            }
            b'r' if self.byte(1) == b'#' && self.char_at(start + 2).is_some_and(is_ident_start) => {
                // Raw identifier: `r#match`.
                self.pos += 2;
                self.ident_continue();
                let name = &self.text[start + 2..self.pos];
                if matches!(name, "_" | "crate" | "self" | "super" | "Self") {
                    error = Some(format!("`{name}` cannot be a raw identifier"));
                }
                IDENT
            }
            b'#' if matches!(self.byte(1), b'#' | b'"') => {
                self.pos += 1;
                error = self.reserved_hash(start);
                POUND
            }
            b'0'..=b'9' => {
                self.pos += 1;
                self.number(b, &mut error)
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                self.pos += 1;
                self.ident_or_prefixed_literal(start, &mut error)
            }
            0..0x80 => {
                self.pos += 1;
                match SyntaxKind::from_char(b as char) {
                    Some(kind) => kind,
                    None => {
                        error = Some(format!("unknown character {:?}", b as char));
                        ERROR
                    }
                }
            }
            _ => {
                let c = self.char_at(start).expect("token() called at end of input");
                self.pos += c.len_utf8();
                if is_whitespace(c) {
                    self.whitespace();
                    WHITESPACE
                } else if is_ident_start(c) {
                    self.ident_or_prefixed_literal(start, &mut error)
                } else {
                    error = Some(format!("unknown character {c:?}"));
                    ERROR
                }
            }
        };
        self.push(kind, start, error);
    }

    fn whitespace(&mut self) {
        loop {
            match self.byte(0) {
                b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C => self.pos += 1,
                0x80.. => match self.char_at(self.pos) {
                    Some(c) if is_whitespace(c) => self.pos += c.len_utf8(),
                    _ => return,
                },
                _ => return,
            }
        }
    }

    fn ident_continue(&mut self) {
        loop {
            let rest = &self.bytes[self.pos..];
            self.pos += rest
                .iter()
                .position(|&b| !is_ascii_ident_continue(b))
                .unwrap_or(rest.len());
            match self.char_at(self.pos) {
                Some(c) if !c.is_ascii() && is_ident_continue(c) => self.pos += c.len_utf8(),
                _ => return,
            }
        }
    }

    /// Lexes after `/*`; block comments nest.
    fn block_comment(&mut self) -> Option<String> {
        let mut depth = 1usize;
        while let Some(i) = memchr::memchr2(b'/', b'*', &self.bytes[self.pos..]) {
            self.pos += i;
            match (self.byte(0), self.byte(1)) {
                (b'/', b'*') => {
                    depth += 1;
                    self.pos += 2;
                }
                (b'*', b'/') => {
                    depth -= 1;
                    self.pos += 2;
                    if depth == 0 {
                        return None;
                    }
                }
                _ => self.pos += 1,
            }
        }
        self.pos = self.bytes.len();
        Some("unterminated block comment".to_string())
    }

    /// Lexes after `'`: a lifetime (`'a`), a char literal (`'a'`), or an
    /// unterminated char.
    fn quote(&mut self, error: &mut Option<String>) -> SyntaxKind {
        if self.reserves_prefixes()
            && self.byte(0) == b'r'
            && self.byte(1) == b'#'
            && self.char_at(self.pos + 2).is_some_and(is_ident_start)
        {
            self.pos += 2;
            let name = self.pos;
            self.ident_continue();
            let name = &self.text[name..self.pos];
            if matches!(name, "_" | "crate" | "self" | "super" | "Self") {
                *error = Some(format!("`{name}` cannot be a raw lifetime"));
            }
            return LIFETIME_IDENT;
        }
        let first = self.char_at(self.pos);
        let second = first.and_then(|c| self.char_at(self.pos + c.len_utf8()));
        match (first, second) {
            // `'a'` and `'\n'` are chars; an escape is never a lifetime.
            (Some('\\'), _) | (Some(_), Some('\'')) => {
                *error = self.quoted_char();
                CHAR
            }
            (Some(c), _) if is_ident_start(c) => {
                let name = self.pos - 1;
                self.pos += c.len_utf8();
                self.ident_continue();
                // `'ab'` is a char literal of more than one character, as
                // in rustc.
                if self.byte(0) == b'\'' {
                    self.pos += 1;
                    *error = Some("character literal may only contain one codepoint".to_string());
                    return CHAR;
                }
                if self.byte(0) == b'#' {
                    *error = self.reserved_prefix(name);
                }
                LIFETIME_IDENT
            }
            _ => {
                *error = self.quoted_char();
                CHAR
            }
        }
    }

    /// Lexes the body of a char or byte literal after its opening `'`.
    /// Steps over bytes: the delimiters are ASCII and never occur inside a
    /// multi-byte character.
    fn quoted_char(&mut self) -> Option<String> {
        loop {
            match self.bytes.get(self.pos) {
                None | Some(b'\n') => return Some("unterminated character literal".to_string()),
                Some(b'\'') => {
                    self.pos += 1;
                    return None;
                }
                Some(b'\\') => {
                    self.pos += 1;
                    if !matches!(self.bytes.get(self.pos), None | Some(b'\n')) {
                        self.pos += 1;
                    }
                }
                Some(_) => self.pos += 1,
            }
        }
    }

    /// Lexes the body of a string literal after its opening quote.
    fn quoted_string(&mut self) -> Option<String> {
        while let Some(i) = memchr::memchr2(b'"', b'\\', &self.bytes[self.pos..]) {
            self.pos += i;
            if self.bytes[self.pos] == b'"' {
                self.pos += 1;
                return None;
            }
            // Skip the backslash and the byte it escapes.
            self.pos = (self.pos + 2).min(self.bytes.len());
        }
        self.pos = self.bytes.len();
        Some("unterminated string literal".to_string())
    }

    /// Lexes a raw string after its `r`: `r"..."`, `r#"..."#`.
    fn raw_string(&mut self) -> Option<String> {
        let mut hashes = 0usize;
        while self.byte(0) == b'#' {
            self.pos += 1;
            hashes += 1;
        }
        if self.byte(0) != b'"' {
            return Some("expected `\"` to start a raw string".to_string());
        }
        self.pos += 1;
        while let Some(i) = memchr::memchr(b'"', &self.bytes[self.pos..]) {
            self.pos += i + 1;
            let closing = &self.bytes[self.pos..];
            if closing.len() >= hashes && closing[..hashes].iter().all(|&b| b == b'#') {
                self.pos += hashes;
                return None;
            }
        }
        self.pos = self.bytes.len();
        Some("unterminated raw string literal".to_string())
    }

    fn ident_or_prefixed_literal(
        &mut self,
        start: usize,
        error: &mut Option<String>,
    ) -> SyntaxKind {
        self.ident_continue();
        let ident = &self.text[start..self.pos];
        let next = self.byte(0);
        let raw_next = next == b'"' || next == b'#';
        match ident {
            "b" if next == b'\'' => {
                self.pos += 1;
                *error = self.quoted_char();
                return BYTE;
            }
            "b" if next == b'"' => {
                self.pos += 1;
                *error = self.quoted_string();
                return BYTE_STRING;
            }
            "c" if next == b'"' => {
                self.pos += 1;
                *error = self.quoted_string();
                return C_STRING;
            }
            "r" if raw_next => {
                *error = self.raw_string();
                return STRING;
            }
            "br" if raw_next => {
                *error = self.raw_string();
                return BYTE_STRING;
            }
            "cr" if raw_next => {
                *error = self.raw_string();
                return C_STRING;
            }
            _ => {}
        }
        if matches!(next, b'"' | b'#' | b'\'') {
            *error = self.reserved_prefix(start);
        }
        if ident == "_" {
            return UNDERSCORE;
        }
        SyntaxKind::from_keyword_source(&self.bytes[start..], ident.len()).unwrap_or(IDENT)
    }

    /// Edition 2021 reserved names and lifetimes that touch a literal or `#`.
    fn reserves_prefixes(&self) -> bool {
        matches!(
            self.res.edition,
            crate::Edition::E2021 | crate::Edition::E2024
        )
    }

    /// The error for the name or lifetime from `start` on, which touches a
    /// literal or `#`.
    #[cold]
    fn reserved_prefix(&self, start: usize) -> Option<String> {
        let prefix = &self.text[start..self.pos];
        // A name that touches the literal before it is that one's suffix.
        let is_suffix = self.res.kinds.last().is_some_and(|kind| kind.is_literal());
        (self.origin != Origin::Tokens && self.reserves_prefixes() && !is_suffix)
            .then(|| format!("prefix `{prefix}` is unknown"))
    }

    /// The error for the `#` at `start`, which touches a `#` or `"`: edition
    /// 2024 reserved `#"..."#` and `##`.
    #[cold]
    fn reserved_hash(&self, start: usize) -> Option<String> {
        let continues = self.text[..start].ends_with('#');
        if self.origin == Origin::Tokens || self.res.edition != crate::Edition::E2024 || continues {
            return None;
        }
        let message = match self.text[start..].trim_start_matches('#').starts_with('"') {
            true => "guarded string literals are reserved",
            false => "`##` is reserved",
        };
        Some(message.to_owned())
    }

    /// Lexes a number after its first digit.
    fn number(&mut self, first: u8, error: &mut Option<String>) -> SyntaxKind {
        let radix = match (first, self.byte(0)) {
            (b'0', b'x') => 16,
            (b'0', b'o') => 8,
            (b'0', b'b') => 2,
            _ => 10,
        };
        if radix != 10 {
            self.pos += 1;
            let digits_start = self.pos;
            while self.byte(0) == b'_' || (self.byte(0) as char).is_digit(radix) {
                self.pos += 1;
            }
            if !self.bytes[digits_start..self.pos]
                .iter()
                .any(|&b| b != b'_')
            {
                *error = Some("missing digits after the integer base prefix".to_string());
            }
            self.ident_continue();
            return INT_NUMBER;
        }

        let mut kind = INT_NUMBER;
        let after_field_dot = after_field_dot(&self.res.kinds);
        self.decimal_digits();
        // A tuple index (`t.0.1`) never has a fraction. Otherwise `1.` is a
        // float unless the dot starts a range (`1..2`) or a field or method
        // (`1.max(2)`).
        if !after_field_dot
            && self.byte(0) == b'.'
            && !self
                .char_at(self.pos + 1)
                .is_some_and(|c| c == '.' || is_ident_start(c))
        {
            self.pos += 1;
            kind = FLOAT_NUMBER;
            self.decimal_digits();
        }
        if !after_field_dot && matches!(self.byte(0), b'e' | b'E') {
            self.pos += 1;
            kind = FLOAT_NUMBER;
            if matches!(self.byte(0), b'+' | b'-') {
                self.pos += 1;
            }
            let exp_start = self.pos;
            self.decimal_digits();
            if !self.bytes[exp_start..self.pos].iter().any(|&b| b != b'_') {
                *error = Some("expected at least one digit in exponent".to_string());
            }
        }
        // Suffix: `1u8`, `2.0f32`.
        self.ident_continue();
        kind
    }

    fn decimal_digits(&mut self) {
        while matches!(self.byte(0), b'0'..=b'9' | b'_') {
            self.pos += 1;
        }
    }
}

/// Whether a comment is a doc comment, and if so whether it is an inner one
/// (`//!`, `/*!`). `////`, `/***` and `/**/` start ordinary comments.
pub fn doc_comment(text: &str) -> Option<bool> {
    match text.as_bytes() {
        [b'/', b'/' | b'*', b'!', ..] => Some(true),
        [b'/', b'/', b'/', rest @ ..] => (rest.first() != Some(&b'/')).then_some(false),
        [b'/', b'*', b'*', rest @ ..] => {
            (!matches!(rest.first(), Some(b'*' | b'/'))).then_some(false)
        }
        _ => None,
    }
}

/// Rust's `Pattern_White_Space`. Narrower than `char::is_whitespace`: a
/// no-break space, for example, is not whitespace in Rust source.
fn is_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{0085}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

/// Whether a number after the tokens `before` follows a field's `.`
/// (`x.0`) rather than a range's (`..0`), so that `x.0.1` is two tuple
/// indices rather than a float. Looks back past trivia: numbers are rare
/// enough that this is cheaper than tracking it for every token.
fn after_field_dot(before: &[SyntaxKind]) -> bool {
    let mut significant = before.iter().rev().filter(|k| !k.is_trivia());
    significant.next() == Some(&DOT) && significant.next() != Some(&DOT)
}

/// Whether `b` continues an identifier, for ASCII bytes: a table lookup
/// rather than a chain of range checks.
#[inline]
fn is_ascii_ident_continue(b: u8) -> bool {
    const TABLE: [bool; 256] = {
        let mut table = [false; 256];
        let mut b = 0;
        while b < 128 {
            table[b] = (b as u8).is_ascii_alphanumeric() || b == b'_' as usize;
            b += 1;
        }
        table
    };
    TABLE[b as usize]
}

fn is_ident_start(c: char) -> bool {
    c == '_' || unicode_ident::is_xid_start(c)
}

fn is_ident_continue(c: char) -> bool {
    unicode_ident::is_xid_continue(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lex(text: &str) -> String {
        let lexed = LexedStr::new(text);
        let mut out = String::new();
        for i in 0..lexed.len() {
            out.push_str(&format!("{:?} {:?}\n", lexed.kind(i), lexed.token_text(i)));
        }
        for e in lexed.errors() {
            out.push_str(&format!("error at token {}: {}\n", e.token, e.message));
        }
        out
    }

    #[track_caller]
    fn check(text: &str, expected: &str) {
        let actual = lex(text);
        assert_eq!(actual.trim(), expected.trim(), "lexing {text:?}");
    }

    #[test]
    fn punctuation_is_single_characters() {
        check(
            ">>=::",
            r#"
R_ANGLE ">"
R_ANGLE ">"
EQ "="
COLON ":"
COLON ":"
"#,
        );
    }

    #[test]
    fn numbers() {
        check(
            "1 1.5 1e3 1.5e-3f64 0xff_u8 1..2 1.max",
            r#"
INT_NUMBER "1"
WHITESPACE " "
FLOAT_NUMBER "1.5"
WHITESPACE " "
FLOAT_NUMBER "1e3"
WHITESPACE " "
FLOAT_NUMBER "1.5e-3f64"
WHITESPACE " "
INT_NUMBER "0xff_u8"
WHITESPACE " "
INT_NUMBER "1"
DOT "."
DOT "."
INT_NUMBER "2"
WHITESPACE " "
INT_NUMBER "1"
DOT "."
IDENT "max"
"#,
        );
    }

    #[test]
    fn tuple_index_is_not_a_float() {
        check(
            "t.0.1",
            r#"
IDENT "t"
DOT "."
INT_NUMBER "0"
DOT "."
INT_NUMBER "1"
"#,
        );
    }

    #[test]
    fn float_after_range_operator() {
        check(
            "..0.5",
            r#"
DOT "."
DOT "."
FLOAT_NUMBER "0.5"
"#,
        );
    }

    #[test]
    fn lifetimes_and_chars() {
        check(
            r"'a 'a' '\n' b'x' 'static 'ab'",
            r#"
LIFETIME_IDENT "'a"
WHITESPACE " "
CHAR "'a'"
WHITESPACE " "
CHAR "'\\n'"
WHITESPACE " "
BYTE "b'x'"
WHITESPACE " "
LIFETIME_IDENT "'static"
WHITESPACE " "
CHAR "'ab'"
error at token 10: character literal may only contain one codepoint
"#,
        );
    }

    #[test]
    fn strings() {
        check(
            r###""a\"b" r#"x"y"# b"z" c"w" br"q""###,
            r###"
STRING "\"a\\\"b\""
WHITESPACE " "
STRING "r#\"x\"y\"#"
WHITESPACE " "
BYTE_STRING "b\"z\""
WHITESPACE " "
C_STRING "c\"w\""
WHITESPACE " "
BYTE_STRING "br\"q\""
"###,
        );
    }

    #[test]
    fn idents_and_keywords() {
        check(
            "fn r#fn _ _x Self",
            r#"
FN_KW "fn"
WHITESPACE " "
IDENT "r#fn"
WHITESPACE " "
UNDERSCORE "_"
WHITESPACE " "
IDENT "_x"
WHITESPACE " "
SELF_TYPE_KW "Self"
"#,
        );
    }

    #[test]
    fn nested_block_comment() {
        check(
            "/* a /* b */ c */x",
            r#"
COMMENT "/* a /* b */ c */"
IDENT "x"
"#,
        );
    }

    #[test]
    fn errors_do_not_stop_lexing() {
        check(
            "\"abc\n€ /* x",
            r#"
STRING "\"abc\n€ /* x"
error at token 0: unterminated string literal
"#,
        );
        check(
            "a € b",
            r#"
IDENT "a"
WHITESPACE " "
ERROR "€"
WHITESPACE " "
IDENT "b"
error at token 2: unknown character '€'
"#,
        );
    }

    #[test]
    fn set_token_kinds_ignores_end_sentinel() {
        let mut lexed = LexedStr::new("fn a");
        let end = lexed.text().len() as u32;
        lexed.set_token_kinds(&[(end, IDENT), (0, IDENT)]);
        assert_eq!(lexed.kind(0), IDENT);
    }

    #[test]
    fn unterminated_escaped_char_stops_before_newline() {
        check(
            "'\\\nfn f() {}",
            r#"
CHAR "'\\"
WHITESPACE "\n"
FN_KW "fn"
WHITESPACE " "
IDENT "f"
L_PAREN "("
R_PAREN ")"
WHITESPACE " "
L_CURLY "{"
R_CURLY "}"
error at token 0: unterminated character literal
"#,
        );
    }

    #[test]
    fn missing_exponent_digits_report_lex_error() {
        for input in ["1e+a", "1.0e-", "1e", "1E_"] {
            let lexed = LexedStr::new(input);
            assert_eq!(lexed.len(), 1, "expected one token for {input:?}");
            assert_eq!(lexed.kind(0), FLOAT_NUMBER, "{input:?}");
            assert_eq!(
                lexed.errors().len(),
                1,
                "expected one error for {input:?}: {:?}",
                lexed.errors()
            );
            assert_eq!(
                lexed.errors()[0].message,
                "expected at least one digit in exponent"
            );
        }
    }

    #[test]
    fn forbidden_raw_lifetimes_report_lex_error() {
        for name in ["_", "crate", "self", "super", "Self"] {
            let input = format!("'r#{name}");
            let lexed = LexedStr::new(&input);
            assert_eq!(lexed.len(), 1, "{input}");
            assert_eq!(lexed.kind(0), LIFETIME_IDENT, "{input}");
            assert_eq!(lexed.errors().len(), 1, "{input}");
            assert_eq!(
                lexed.errors()[0].message,
                format!("`{name}` cannot be a raw lifetime")
            );
        }
        let ok = LexedStr::new("'r#mod");
        assert!(ok.errors().is_empty());
        assert_eq!(ok.kind(0), LIFETIME_IDENT);
    }
}
