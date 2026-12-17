//! Token trees and the process protocol used by Flux's procedural macro host.
//!
//! This bootstrap API supports token construction and traversal, byte-range spans,
//! and a bounded binary process protocol. Spans retain their resolution
//! contexts. Identifiers use Unicode XID classes and NFC normalization.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

mod unicode;
mod unicode_data;

std::thread_local! {
    static SPAN_SOURCE: std::cell::RefCell<Option<SpanSource>> =
        const { std::cell::RefCell::new(None) };
    /// The macro asked where its invocation is: which file, line or column.
    static OBSERVED_LOCATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Positions at or above this are source positions counted from the
/// request's origin. A span says where its tokens are relative to the
/// invocation, so a request is the same wherever its file puts it.
#[doc(hidden)]
pub const __FLUX_SOURCE_POSITIONS: u32 = 1 << 31;

struct SpanSource {
    path: PathBuf,
    snapshot: PathBuf,
    text: std::cell::OnceCell<Option<String>>,
    newlines: std::cell::OnceCell<Vec<usize>>,
    range_base: u32,
    /// The source position that [`__FLUX_SOURCE_POSITIONS`] stands for.
    origin: Option<u32>,
    call: Span,
    mixed_context: u32,
}

impl SpanSource {
    fn text(&self) -> Option<&str> {
        self.text
            .get_or_init(|| std::fs::read_to_string(&self.snapshot).ok())
            .as_deref()
    }

    fn newlines(&self, text: &str) -> &[usize] {
        self.newlines.get_or_init(|| {
            text.bytes()
                .enumerate()
                .filter_map(|(index, byte)| (byte == b'\n').then_some(index))
                .collect()
        })
    }
}

struct SpanSourceGuard(Option<SpanSource>);

impl SpanSourceGuard {
    fn enter(source: SpanSource) -> Self {
        Self(SPAN_SOURCE.with(|slot| slot.replace(Some(source))))
    }
}

impl Drop for SpanSourceGuard {
    fn drop(&mut self) {
        let previous = self.0.take();
        SPAN_SOURCE.with(|slot| slot.replace(previous));
    }
}

fn span_source<T>(read: impl FnOnce(&SpanSource) -> T) -> Option<T> {
    SPAN_SOURCE.with(|source| source.borrow().as_ref().map(read))
}

/// Reads where the invocation is. The reply then depends on more than the
/// request's tokens, which the host reports with it.
fn span_location<T>(read: impl FnOnce(&SpanSource) -> T) -> Option<T> {
    OBSERVED_LOCATION.with(|observed| observed.set(true));
    span_source(read)
}

/// Whether the current thread is executing a Flux procedural macro host.
pub fn is_available() -> bool {
    SPAN_SOURCE.with(|source| source.borrow().is_some())
}

/// Runs requests in order so exports from a crate can share process state.
#[doc(hidden)]
pub fn __flux_serve(
    expand: impl Fn(&str, TokenStream, TokenStream) -> Result<TokenStream, String>,
) -> Result<(), String> {
    use std::io::Read;

    let directory = std::env::args_os()
        .nth(1)
        .ok_or("expected a macro exchange directory")?;
    let directory = PathBuf::from(directory);
    let mut input = std::io::stdin();
    let mut signal = [0];
    loop {
        match input.read(&mut signal) {
            Ok(0) => break,
            Ok(_) => {
                OBSERVED_LOCATION.with(|observed| observed.set(false));
                serve_request(&directory, &expand)?;
                let reply: &[u8] = if OBSERVED_LOCATION.with(|observed| observed.get()) {
                    b"l"
                } else {
                    b"r"
                };
                std::fs::write(directory.join("ready"), reply)
                    .map_err(|error| error.to_string())?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

fn serve_request(
    directory: &Path,
    expand: &impl Fn(&str, TokenStream, TokenStream) -> Result<TokenStream, String>,
) -> Result<(), String> {
    let request =
        std::fs::read_to_string(directory.join("request")).map_err(|error| error.to_string())?;
    let mut fields = request.lines();
    let name = fields.next().ok_or("missing macro name")?;
    let mut number = || {
        fields
            .next()
            .and_then(|value| value.parse::<u32>().ok())
            .ok_or("invalid span coordinates")
    };
    let range_base = number()?;
    let origin = number()?;
    let origin = (number()? != 0).then_some(origin);
    let start = number()?;
    let end = number()?;
    let mixed_context = number()?;
    let path = read_source_path(&directory.join("source-path"))?;
    let read_tokens = |file| {
        let bytes = std::fs::read(directory.join(file)).map_err(|error| error.to_string())?;
        TokenStream::from_wire(&bytes).map_err(|error| error.to_string())
    };
    let attributes = read_tokens("attribute")?;
    let input = read_tokens("input")?;
    let source = SpanSource {
        path,
        snapshot: directory.join("source"),
        text: std::cell::OnceCell::new(),
        newlines: std::cell::OnceCell::new(),
        range_base,
        origin,
        call: Span::new(start, end),
        mixed_context,
    };
    let output = {
        let _guard = SpanSourceGuard::enter(source);
        expand(name, attributes, input)
    };
    std::fs::write(directory.join("output"), output?.to_wire()).map_err(|error| error.to_string())
}

fn read_source_path(path: &Path) -> Result<PathBuf, String> {
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        String::from_utf8(bytes)
            .map(PathBuf::from)
            .map_err(|error| error.to_string())
    }
}

/// A source byte range carried through macro expansion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    start: u32,
    end: u32,
    context: u32,
    call_site: bool,
}
impl Default for Span {
    fn default() -> Self {
        Self::call_site()
    }
}
impl Span {
    pub fn new(start: u32, end: u32) -> Self {
        Self::with_context(start, end, 0)
    }
    #[doc(hidden)]
    pub fn with_context(start: u32, end: u32, context: u32) -> Self {
        Self {
            start,
            end,
            context,
            call_site: false,
        }
    }
    #[doc(hidden)]
    pub fn context(self) -> u32 {
        self.context
    }
    pub fn call_site() -> Self {
        Self {
            start: 0,
            end: 0,
            context: 0,
            call_site: true,
        }
    }
    pub fn mixed_site() -> Self {
        let context = span_source(|source| source.mixed_context)
            .expect("a procedural macro host is required");
        Self {
            start: 0,
            end: 0,
            context,
            call_site: true,
        }
    }
    /// The byte offset used by Flux's token protocol.
    pub fn byte_start(self) -> u32 {
        self.start
    }
    /// The byte offset used by Flux's token protocol.
    pub fn byte_end(self) -> u32 {
        self.end
    }
    /// An empty span immediately before this span.
    pub fn start(&self) -> Self {
        let span = self.source_span();
        Self {
            start: span.start,
            end: span.start,
            context: self.context,
            call_site: span.call_site,
        }
    }
    /// An empty span immediately after this span.
    pub fn end(&self) -> Self {
        let span = self.source_span();
        Self {
            start: span.end,
            end: span.end,
            context: self.context,
            call_site: span.call_site,
        }
    }
    /// The one-based line where this span starts.
    pub fn line(&self) -> usize {
        self.with_line_index(|_, line_idx, _| line_idx + 1)
            .unwrap_or(1)
    }
    /// The one-based column where this span starts, in Unicode scalar values.
    pub fn column(&self) -> usize {
        self.with_line_index(|text, line_idx, (line_start, offset)| {
            let _ = line_idx;
            text[line_start..offset].chars().count() + 1
        })
        .unwrap_or(1)
    }
    /// The display path of the source file.
    pub fn file(&self) -> String {
        span_location(|source| source.path.display().to_string())
            .unwrap_or_else(|| "<unknown>".into())
    }
    /// The actual path of the source file, when the span has a local source.
    pub fn local_file(&self) -> Option<PathBuf> {
        span_location(|source| source.path.clone())
    }
    fn source_span(&self) -> Self {
        if self.call_site {
            return span_source(|source| source.call).unwrap_or(*self);
        }
        *self
    }
    fn with_line_index<T>(&self, read: impl FnOnce(&str, usize, (usize, usize)) -> T) -> Option<T> {
        let start = self.source_span().start;
        span_location(|source| {
            let start = match source.origin {
                Some(origin) if start >= __FLUX_SOURCE_POSITIONS => {
                    start - __FLUX_SOURCE_POSITIONS + origin
                }
                _ => start,
            };
            let offset = start.checked_sub(source.range_base)? as usize;
            let text = source.text()?;
            if offset > text.len() || !text.is_char_boundary(offset) {
                return None;
            }
            let newlines = source.newlines(text);
            let line_idx = newlines.partition_point(|&nl| nl < offset);
            let line_start = line_idx.checked_sub(1).map_or(0, |prev| newlines[prev] + 1);
            Some(read(text, line_idx, (line_start, offset)))
        })
        .flatten()
    }
    pub fn join(self, other: Self) -> Option<Self> {
        if self.context != other.context {
            return None;
        }
        let a = self.source_span();
        let b = other.source_span();
        if a.call_site != b.call_site {
            return None;
        }
        if a.call_site {
            return Some(Self {
                context: self.context,
                ..a
            });
        }
        Some(Self::with_context(
            a.start.min(b.start),
            a.end.max(b.end),
            self.context,
        ))
    }
    /// Source text is unavailable in the byte-range-only wire protocol.
    pub fn source_text(&self) -> Option<String> {
        None
    }
    /// Retains this location with the other's resolution context.
    pub fn resolved_at(self, other: Self) -> Self {
        Self {
            context: other.context,
            ..self
        }
    }
    pub fn located_at(self, other: Self) -> Self {
        Self {
            start: other.start,
            end: other.end,
            call_site: other.call_site,
            context: self.context,
        }
    }
}
/// Delimiters surrounding a token group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delimiter {
    Parenthesis,
    Brace,
    Bracket,
    None,
}
/// Whether a punctuation token joins the next punctuation token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spacing {
    Alone,
    Joint,
}
/// A delimited sequence of tokens.
#[derive(Clone, Debug)]
pub struct Group {
    delimiter: Delimiter,
    stream: TokenStream,
    span: Span,
}
impl Group {
    pub fn new(delimiter: Delimiter, stream: TokenStream) -> Self {
        Self {
            delimiter,
            stream,
            span: Span::call_site(),
        }
    }
    pub fn delimiter(&self) -> Delimiter {
        self.delimiter
    }
    pub fn stream(&self) -> TokenStream {
        self.stream.clone()
    }
    /// The group's tokens, without the copy that `stream` makes.
    #[doc(hidden)]
    pub fn __flux_into_stream(self) -> TokenStream {
        self.stream
    }
    pub fn span(&self) -> Span {
        self.span
    }
    pub fn span_open(&self) -> Span {
        if self.delimiter == Delimiter::None
            || self.span.call_site
            || self.span.start >= self.span.end
        {
            self.span
        } else {
            Span::with_context(
                self.span.start,
                self.span.start.saturating_add(1).min(self.span.end),
                self.span.context,
            )
        }
    }
    pub fn span_close(&self) -> Span {
        if self.delimiter == Delimiter::None
            || self.span.call_site
            || self.span.start >= self.span.end
        {
            self.span
        } else {
            Span::with_context(
                self.span.end.saturating_sub(1).max(self.span.start),
                self.span.end,
                self.span.context,
            )
        }
    }
    pub fn set_span(&mut self, span: Span) {
        self.span = span;
    }
}
/// An identifier or keyword.
#[derive(Clone, Debug)]
pub struct Ident {
    text: String,
    span: Span,
}
impl Ident {
    pub fn new(text: &str, span: Span) -> Self {
        assert!(is_identifier(text), "invalid identifier");
        Self {
            text: unicode::normalize(text),
            span,
        }
    }
    pub fn new_raw(text: &str, span: Span) -> Self {
        assert!(
            !matches!(text, "self" | "super" | "crate" | "Self" | "_"),
            "invalid raw identifier"
        );
        let mut ident = Self::new(text, span);
        ident.text.insert_str(0, "r#");
        ident
    }
    /// The spelling, without a copy.
    #[doc(hidden)]
    pub fn __flux_into_text(self) -> String {
        self.text
    }
    pub fn span(&self) -> Span {
        self.span
    }
    pub fn set_span(&mut self, span: Span) {
        self.span = span;
    }
}
impl PartialEq<str> for Ident {
    fn eq(&self, other: &str) -> bool {
        self.text == other
    }
}
impl PartialEq<&str> for Ident {
    fn eq(&self, other: &&str) -> bool {
        self.text == *other
    }
}
/// One punctuation character.
#[derive(Clone, Debug)]
pub struct Punct {
    ch: char,
    spacing: Spacing,
    span: Span,
}
impl Punct {
    pub fn new(ch: char, spacing: Spacing) -> Self {
        assert!(is_punct(ch), "invalid punctuation");
        Self {
            ch,
            spacing,
            span: Span::call_site(),
        }
    }
    pub fn as_char(&self) -> char {
        self.ch
    }
    pub fn spacing(&self) -> Spacing {
        self.spacing
    }
    pub fn span(&self) -> Span {
        self.span
    }
    pub fn set_span(&mut self, span: Span) {
        self.span = span;
    }
}
impl PartialEq<char> for Punct {
    fn eq(&self, other: &char) -> bool {
        self.ch == *other
    }
}
impl PartialEq<Punct> for char {
    fn eq(&self, other: &Punct) -> bool {
        *self == other.ch
    }
}
/// A literal's spelling and source range.
#[derive(Clone, Debug)]
pub struct Literal {
    text: String,
    span: Span,
}
impl Literal {
    fn new(text: String) -> Self {
        Self {
            text,
            span: Span::call_site(),
        }
    }
    /// The spelling, without a copy.
    #[doc(hidden)]
    pub fn __flux_into_text(self) -> String {
        self.text
    }
    pub fn string(value: &str) -> Self {
        Self::new(format!("{value:?}"))
    }
    pub fn character(value: char) -> Self {
        Self::new(format!("{value:?}"))
    }
    /// Constructs a byte character literal, including non-ASCII byte values.
    pub fn byte_character(value: u8) -> Self {
        let mut text = String::from("b'");
        escape_byte(&mut text, value, b'\'');
        text.push('\'');
        Self::new(text)
    }
    pub fn byte_string(value: &[u8]) -> Self {
        let mut text = String::from("b\"");
        for &byte in value {
            escape_byte(&mut text, byte, b'"');
        }
        text.push('"');
        Self::new(text)
    }
    /// Constructs a C string literal without its terminating nul byte.
    pub fn c_string(value: &std::ffi::CStr) -> Self {
        let mut text = String::from("c\"");
        let mut bytes = value.to_bytes();
        while !bytes.is_empty() {
            let (valid, invalid) = match std::str::from_utf8(bytes) {
                Ok(text) => (text.len(), 0),
                Err(error) => (
                    error.valid_up_to(),
                    error
                        .error_len()
                        .unwrap_or(bytes.len() - error.valid_up_to()),
                ),
            };
            for ch in std::str::from_utf8(&bytes[..valid])
                .expect("validated UTF-8 prefix")
                .chars()
            {
                if ch == '\'' {
                    text.push(ch);
                } else {
                    text.extend(ch.escape_debug());
                }
            }
            for &byte in &bytes[valid..valid + invalid] {
                escape_byte(&mut text, byte, b'"');
            }
            bytes = &bytes[valid + invalid..];
        }
        text.push('"');
        Self::new(text)
    }
    pub fn f32_suffixed(value: f32) -> Self {
        assert!(value.is_finite(), "non-finite float literal");
        Self::new(format!("{value:?}f32"))
    }
    pub fn f32_unsuffixed(value: f32) -> Self {
        assert!(value.is_finite(), "non-finite float literal");
        Self::new(format!("{value:?}"))
    }
    pub fn f64_suffixed(value: f64) -> Self {
        assert!(value.is_finite(), "non-finite float literal");
        Self::new(format!("{value:?}f64"))
    }
    pub fn f64_unsuffixed(value: f64) -> Self {
        assert!(value.is_finite(), "non-finite float literal");
        Self::new(format!("{value:?}"))
    }
    pub fn span(&self) -> Span {
        self.span
    }
    pub fn set_span(&mut self, span: Span) {
        self.span = span;
    }
}
fn escape_byte(text: &mut String, byte: u8, quote: u8) {
    if byte == 0 {
        text.push_str("\\0");
    } else if (byte == b'\'' || byte == b'"') && byte != quote {
        text.push(byte as char);
    } else {
        text.extend(std::ascii::escape_default(byte).map(char::from));
    }
}

macro_rules! integers {
    ($($suffixed:ident $unsuffixed:ident $ty:ty),* $(,)?) => { impl Literal { $(
        pub fn $suffixed(value: $ty) -> Self { Self::new(format!("{}{}",value,stringify!($ty))) }
        pub fn $unsuffixed(value: $ty) -> Self { Self::new(value.to_string()) }
    )* } };
}
integers!(u8_suffixed u8_unsuffixed u8, u16_suffixed u16_unsuffixed u16, u32_suffixed u32_unsuffixed u32, u64_suffixed u64_unsuffixed u64, u128_suffixed u128_unsuffixed u128, usize_suffixed usize_unsuffixed usize, i8_suffixed i8_unsuffixed i8, i16_suffixed i16_unsuffixed i16, i32_suffixed i32_unsuffixed i32, i64_suffixed i64_unsuffixed i64, i128_suffixed i128_unsuffixed i128, isize_suffixed isize_unsuffixed isize);
/// One group, identifier, punctuation character, or literal.
#[derive(Clone, Debug)]
pub enum TokenTree {
    Group(Group),
    Ident(Ident),
    Punct(Punct),
    Literal(Literal),
}
impl TokenTree {
    pub fn span(&self) -> Span {
        match self {
            Self::Group(t) => t.span(),
            Self::Ident(t) => t.span(),
            Self::Punct(t) => t.span(),
            Self::Literal(t) => t.span(),
        }
    }
    pub fn set_span(&mut self, span: Span) {
        match self {
            Self::Group(t) => t.set_span(span),
            Self::Ident(t) => t.set_span(span),
            Self::Punct(t) => t.set_span(span),
            Self::Literal(t) => t.set_span(span),
        }
    }
}
macro_rules! tree_from { ($($variant:ident),*) => { $(impl From<$variant> for TokenTree { fn from(value: $variant) -> Self { Self::$variant(value) } })* }; }
tree_from!(Group, Ident, Punct, Literal);
/// An owned sequence of token trees.
#[derive(Clone, Debug, Default)]
pub struct TokenStream(Vec<TokenTree>);
impl TokenStream {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
impl From<TokenTree> for TokenStream {
    fn from(tree: TokenTree) -> Self {
        Self(vec![tree])
    }
}
impl IntoIterator for TokenStream {
    type Item = TokenTree;
    type IntoIter = std::vec::IntoIter<TokenTree>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}
pub mod token_stream {
    pub type IntoIter = std::vec::IntoIter<super::TokenTree>;
}
impl Extend<TokenTree> for TokenStream {
    fn extend<T: IntoIterator<Item = TokenTree>>(&mut self, iter: T) {
        self.0.extend(iter);
    }
}
impl Extend<TokenStream> for TokenStream {
    fn extend<T: IntoIterator<Item = TokenStream>>(&mut self, iter: T) {
        for stream in iter {
            self.extend(stream);
        }
    }
}
impl FromIterator<TokenTree> for TokenStream {
    fn from_iter<T: IntoIterator<Item = TokenTree>>(iter: T) -> Self {
        Self(iter.into_iter().collect())
    }
}
impl FromIterator<TokenStream> for TokenStream {
    fn from_iter<T: IntoIterator<Item = TokenStream>>(iter: T) -> Self {
        let mut out = Self::new();
        out.extend(iter);
        out
    }
}
impl fmt::Display for Ident {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}
impl fmt::Display for Literal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}
impl fmt::Display for Punct {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.ch)
    }
}
impl fmt::Display for Group {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (a, b) = match self.delimiter {
            Delimiter::Parenthesis => ("(", ")"),
            Delimiter::Brace => ("{", "}"),
            Delimiter::Bracket => ("[", "]"),
            Delimiter::None => ("", ""),
        };
        write!(f, "{a}{}{b}", self.stream)
    }
}
impl fmt::Display for TokenTree {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Group(v) => v.fmt(f),
            Self::Ident(v) => v.fmt(f),
            Self::Punct(v) => v.fmt(f),
            Self::Literal(v) => v.fmt(f),
        }
    }
}
impl fmt::Display for TokenStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut joint = true;
        for token in &self.0 {
            if !joint {
                f.write_str(" ")?;
            }
            token.fmt(f)?;
            joint = matches!(token,TokenTree::Punct(p) if p.spacing == Spacing::Joint);
        }
        Ok(())
    }
}
/// An invalid token stream or protocol message.
#[derive(Clone, Debug)]
pub struct LexError;
impl fmt::Display for LexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid procedural macro token stream")
    }
}
impl std::error::Error for LexError {}
/// Whether text is an identifier accepted by the token API, including keywords.
pub fn is_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(unicode::is_start) && chars.all(unicode::is_continue)
}
/// Whether a source identifier already uses Rust's NFC spelling.
/// Raw-identifier and lifetime prefixes do not affect normalization.
pub fn is_identifier_normalized(text: &str) -> bool {
    text.is_ascii() || unicode::normalize(text) == text
}

fn is_doc_comment(text: &str) -> bool {
    text.starts_with("//!")
        || text.starts_with("/*!")
        || text.starts_with("///") && !text.starts_with("////")
        || text.starts_with("/**") && !text.starts_with("/***") && !text.starts_with("/**/")
}
fn is_punct(c: char) -> bool {
    ";,:.=<>!~+-*/%^&|@#?$'".contains(c)
}
impl FromStr for Literal {
    type Err = LexError;
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        // Comparing the spelling with the text rejects whitespace and comments.
        let unsigned = text.strip_prefix('-').unwrap_or(text);
        let stream: TokenStream = unsigned.parse()?;
        match stream.0.as_slice() {
            [TokenTree::Literal(literal)]
                if literal.text == unsigned
                    && (unsigned.len() == text.len()
                        || unsigned.starts_with(|c: char| c.is_ascii_digit())) =>
            {
                Ok(Self::new(text.into()))
            }
            _ => Err(LexError),
        }
    }
}
impl FromStr for TokenStream {
    type Err = LexError;
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        fn call_site(stream: &mut TokenStream) {
            for token in &mut stream.0 {
                token.set_span(Span::call_site());
                if let TokenTree::Group(group) = token {
                    call_site(&mut group.stream);
                }
            }
        }
        // rustc reads the text as a source file.
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        let text = text.replace("\r\n", "\n");
        let mut lexer = Lexer {
            text: &text,
            pos: 0,
        };
        lexer.shebang();
        let mut stream = lexer.stream(None, 0)?;
        call_site(&mut stream);
        Ok(stream)
    }
}
struct Lexer<'a> {
    text: &'a str,
    pos: usize,
}
impl Lexer<'_> {
    fn ch(&self) -> Option<char> {
        self.text[self.pos..].chars().next()
    }
    fn bump(&mut self) -> Option<char> {
        let c = self.ch()?;
        self.pos += c.len_utf8();
        Some(c)
    }
    /// Skips a first line starting with `#!`, unless it starts an attribute.
    fn shebang(&mut self) {
        if !self.text.starts_with("#!") {
            return;
        }
        self.pos = 2;
        let attribute = self.trivia().is_ok() && self.ch() == Some('[');
        self.pos = 0;
        if !attribute {
            self.line();
        }
    }
    fn line(&mut self) {
        while self.ch().is_some_and(|c| c != '\n') {
            self.bump();
        }
    }
    /// Skips whitespace and comments, stopping before a doc comment.
    fn trivia(&mut self) -> Result<(), LexError> {
        while let Some(c) = self.ch() {
            let rest = &self.text[self.pos..];
            if matches!(
                c,
                '\t'..='\r' | ' ' | '\u{85}' | '\u{200E}' | '\u{200F}' | '\u{2028}' | '\u{2029}'
            ) {
                self.bump();
            } else if is_doc_comment(rest) {
                break;
            } else if rest.starts_with("//") {
                self.line();
            } else if rest.starts_with("/*") {
                self.block_comment()?;
            } else {
                break;
            }
        }
        Ok(())
    }
    fn block_comment(&mut self) -> Result<(), LexError> {
        self.pos += 2;
        let mut nesting = 1;
        while nesting > 0 {
            if self.text[self.pos..].starts_with("/*") {
                nesting += 1;
                self.pos += 2;
            } else if self.text[self.pos..].starts_with("*/") {
                nesting -= 1;
                self.pos += 2;
            } else {
                self.bump().ok_or(LexError)?;
            }
        }
        Ok(())
    }
    /// Reads a doc comment as the attribute it stands for.
    fn doc_comment(&mut self, out: &mut TokenStream) -> Result<(), LexError> {
        let start = self.pos;
        let rest = &self.text[start..];
        let inner = rest[2..].starts_with('!');
        let end = if rest.starts_with("/*") {
            self.block_comment()?;
            self.pos - 2
        } else {
            self.line();
            self.pos
        };
        let text = &self.text[start + 3..end];
        if text.contains('\r') {
            return Err(LexError);
        }
        let mut literal = String::from("\"");
        for ch in text.chars() {
            literal.extend(ch.escape_debug());
        }
        literal.push('"');
        let span = Span::new(start as u32, self.pos as u32);
        let punct = |ch| {
            TokenTree::Punct(Punct {
                ch,
                spacing: Spacing::Alone,
                span,
            })
        };
        let mut attribute = TokenStream::new();
        attribute.0.push(TokenTree::Ident(Ident {
            text: "doc".into(),
            span,
        }));
        attribute.0.push(punct('='));
        attribute.0.push(TokenTree::Literal(Literal {
            text: literal,
            span,
        }));
        out.0.push(punct('#'));
        if inner {
            out.0.push(punct('!'));
        }
        out.0.push(TokenTree::Group(Group {
            delimiter: Delimiter::Bracket,
            stream: attribute,
            span,
        }));
        Ok(())
    }
    fn suffix(&mut self) {
        if self.ch().is_some_and(unicode::is_start) {
            self.bump();
            while self.ch().is_some_and(unicode::is_continue) {
                self.bump();
            }
        }
    }

    fn number(&mut self) -> Result<(), LexError> {
        let rest = &self.text[self.pos..];
        let base = if rest.starts_with("0x") {
            16
        } else if rest.starts_with("0o") {
            8
        } else if rest.starts_with("0b") {
            2
        } else {
            10
        };
        if base != 10 {
            self.pos += 2;
            let mut digits = 0;
            while let Some(ch) = self.ch() {
                if ch == '_' {
                    self.bump();
                } else if ch.is_digit(base) {
                    digits += 1;
                    self.bump();
                } else if ch.is_ascii_digit() {
                    return Err(LexError);
                } else {
                    break;
                }
            }
            if digits == 0 {
                return Err(LexError);
            }
        } else {
            while self.ch().is_some_and(|ch| ch.is_ascii_digit() || ch == '_') {
                self.bump();
            }
            if self.ch() == Some('.')
                && !self.text[self.pos..].starts_with("..")
                && !self.text[self.pos + 1..]
                    .chars()
                    .next()
                    .is_some_and(unicode::is_start)
            {
                self.bump();
                while self.ch().is_some_and(|ch| ch.is_ascii_digit() || ch == '_') {
                    self.bump();
                }
            }
            if matches!(self.ch(), Some('e' | 'E')) {
                self.bump();
                if matches!(self.ch(), Some('+' | '-')) {
                    self.bump();
                }
                let mut digits = 0;
                while let Some(ch) = self.ch() {
                    if ch.is_ascii_digit() {
                        digits += 1;
                        self.bump();
                    } else if ch == '_' {
                        self.bump();
                    } else {
                        break;
                    }
                }
                if digits == 0 {
                    return Err(LexError);
                }
            }
        }
        self.suffix();
        Ok(())
    }

    fn quoted(&mut self, prefix: usize, quote: char) -> Result<(), LexError> {
        let byte = prefix == 1 && self.ch() == Some('b');
        let c_string = prefix == 1 && self.ch() == Some('c');
        self.pos += prefix;
        self.bump();
        let mut characters = 0;
        loop {
            let ch = self.bump().ok_or(LexError)?;
            if ch == quote {
                break;
            }
            if ch == '\\' {
                let escape = self.bump().ok_or(LexError)?;
                match escape {
                    'n' | 'r' | 't' | '\\' | '\'' | '"' => {}
                    '0' if !c_string => {}
                    'x' => {
                        let high = self.bump().and_then(|ch| ch.to_digit(16)).ok_or(LexError)?;
                        let low = self.bump().and_then(|ch| ch.to_digit(16)).ok_or(LexError)?;
                        let value = high * 16 + low;
                        if (!byte && !c_string && value > 127) || (c_string && value == 0) {
                            return Err(LexError);
                        }
                    }
                    'u' if !byte => {
                        if self.bump() != Some('{') {
                            return Err(LexError);
                        }
                        let mut value = 0u32;
                        let mut digits = 0;
                        while let Some(ch) = self.ch() {
                            if ch == '}' {
                                break;
                            }
                            self.bump();
                            if ch == '_' && digits > 0 {
                                continue;
                            }
                            value = value
                                .checked_mul(16)
                                .and_then(|value| ch.to_digit(16).map(|digit| value + digit))
                                .ok_or(LexError)?;
                            digits += 1;
                            if digits > 6 {
                                return Err(LexError);
                            }
                        }
                        if digits == 0
                            || self.bump() != Some('}')
                            || char::from_u32(value).is_none()
                            || (c_string && value == 0)
                        {
                            return Err(LexError);
                        }
                    }
                    '\n' if quote == '"' => {
                        while self
                            .ch()
                            .is_some_and(|ch| matches!(ch, ' ' | '\t' | '\r' | '\n'))
                        {
                            self.bump();
                        }
                        continue;
                    }
                    _ => return Err(LexError),
                }
            } else if (byte && !ch.is_ascii())
                || (c_string && ch == '\0')
                || ch == '\r'
                || (quote == '\'' && matches!(ch, '\n' | '\t'))
            {
                return Err(LexError);
            }
            characters += 1;
        }
        if quote == '\'' && characters != 1 {
            return Err(LexError);
        }
        Ok(())
    }

    fn try_raw_string(&mut self) -> Result<bool, LexError> {
        let rest = &self.text[self.pos..];
        let (prefix, is_byte, is_c) = if rest.starts_with("br") {
            (2, true, false)
        } else if rest.starts_with("cr") {
            (2, false, true)
        } else if rest.starts_with('r') {
            (1, false, false)
        } else {
            return Ok(false);
        };
        let bytes = self.text.as_bytes();
        let mut at = self.pos + prefix;
        while bytes.get(at) == Some(&b'#') {
            at += 1;
        }
        if bytes.get(at) != Some(&b'"') {
            return Ok(false);
        }
        let hashes = at - self.pos - prefix;
        if hashes > 255 {
            return Err(LexError);
        }
        let mut cursor = at + 1;
        while cursor < bytes.len() {
            match bytes[cursor] {
                b'"' => {
                    let close_start = cursor + 1;
                    if close_start + hashes <= bytes.len()
                        && bytes[close_start..close_start + hashes]
                            .iter()
                            .all(|&b| b == b'#')
                    {
                        self.pos = close_start + hashes;
                        return Ok(true);
                    }
                    cursor += 1;
                }
                b'\r' => return Err(LexError),
                b'\0' if is_c => return Err(LexError),
                b if is_byte && !b.is_ascii() => return Err(LexError),
                _ => cursor += 1,
            }
        }
        Err(LexError)
    }

    fn stream(&mut self, close: Option<char>, depth: usize) -> Result<TokenStream, LexError> {
        if depth > 128 {
            return Err(LexError);
        }
        let mut out = TokenStream::new();
        loop {
            self.trivia()?;
            let Some(c) = self.ch() else { break };
            if is_doc_comment(&self.text[self.pos..]) {
                self.doc_comment(&mut out)?;
                continue;
            }
            if Some(c) == close {
                self.bump();
                return Ok(out);
            }
            if ")]}".contains(c) {
                return Err(LexError);
            }
            let start = self.pos;
            if let Some((delimiter, end)) = match c {
                '(' => Some((Delimiter::Parenthesis, ')')),
                '[' => Some((Delimiter::Bracket, ']')),
                '{' => Some((Delimiter::Brace, '}')),
                _ => None,
            } {
                self.bump();
                let stream = self.stream(Some(end), depth + 1)?;
                let mut group = Group::new(delimiter, stream);
                group.set_span(Span::new(start as u32, self.pos as u32));
                out.0.push(TokenTree::Group(group));
                continue;
            }
            // Quoted literals, including byte and C strings, and raw strings.
            let literal = if self.try_raw_string()? {
                true
            } else {
                let rest = &self.text[self.pos..];
                let quoted_prefix =
                    if rest.starts_with("b\"") || rest.starts_with("c\"") || rest.starts_with("b'")
                    {
                        1
                    } else {
                        0
                    };
                let quote = self.text[self.pos + quoted_prefix..].chars().next();
                let is_char = quote == Some('\'')
                    && (quoted_prefix == 1 || {
                        let tail = &self.text[self.pos + 1..];
                        let n = tail.chars().next().map_or(0, char::len_utf8);
                        let mut end = 0;
                        for ch in tail.chars() {
                            if unicode::is_continue(ch) {
                                end += ch.len_utf8();
                            } else {
                                break;
                            }
                        }
                        tail.starts_with('\\')
                            || tail.as_bytes().get(n) == Some(&b'\'')
                            || tail.as_bytes().get(end) == Some(&b'\'')
                    });
                if quote == Some('"') || is_char {
                    self.quoted(quoted_prefix, quote.ok_or(LexError)?)?;
                    true
                } else if c.is_ascii_digit() {
                    self.number()?;
                    true
                } else {
                    false
                }
            };
            if literal {
                self.suffix();
                let span = Span::new(start as u32, self.pos as u32);
                out.0.push(TokenTree::Literal(Literal {
                    text: self.text[start..self.pos].into(),
                    span,
                }));
                continue;
            }
            if unicode::is_start(c) {
                self.bump();
                if c == 'r' && self.text[self.pos..].starts_with('#') {
                    self.bump();
                }
                while self.ch().is_some_and(unicode::is_continue) {
                    self.bump();
                }
                let text = &self.text[start..self.pos];
                if let Some(raw) = text.strip_prefix("r#")
                    && (!is_identifier(raw)
                        || matches!(raw, "self" | "super" | "crate" | "Self" | "_"))
                {
                    return Err(LexError);
                }
                out.0.push(TokenTree::Ident(Ident {
                    text: unicode::normalize(text),
                    span: Span::new(start as u32, self.pos as u32),
                }));
                continue;
            }
            if is_punct(c) {
                self.bump();
                if c == '\'' {
                    if !self.ch().is_some_and(unicode::is_start) {
                        return Err(LexError);
                    }
                    out.0.push(TokenTree::Punct(Punct {
                        ch: c,
                        spacing: Spacing::Joint,
                        span: Span::new(start as u32, self.pos as u32),
                    }));
                    continue;
                }
                let rest = &self.text[self.pos..];
                let joint = match self.ch() {
                    Some('/') => !rest.starts_with("//") && !rest.starts_with("/*"),
                    Some('\'') => false,
                    next => next.is_some_and(is_punct),
                };
                let spacing = if joint {
                    Spacing::Joint
                } else {
                    Spacing::Alone
                };
                out.0.push(TokenTree::Punct(Punct {
                    ch: c,
                    spacing,
                    span: Span::new(start as u32, self.pos as u32),
                }));
                continue;
            }
            return Err(LexError);
        }
        if close.is_some() {
            Err(LexError)
        } else {
            Ok(out)
        }
    }
}

impl TokenStream {
    /// Encodes token trees without losing spans, invisible groups, or joint punctuation.
    pub fn to_wire(&self) -> Vec<u8> {
        fn has_context(stream: &TokenStream, depth: usize) -> bool {
            assert!(depth <= 128, "token stream exceeds protocol nesting limit");
            stream.0.iter().any(|token| {
                token.span().context != 0
                    || matches!(token, TokenTree::Group(group) if has_context(&group.stream, depth + 1))
            })
        }
        fn number(out: &mut Vec<u8>, n: u32) {
            out.extend(n.to_le_bytes());
        }
        fn count(n: usize) -> u32 {
            u32::try_from(n).expect("token stream exceeds u32 protocol limit")
        }
        fn stream(value: &TokenStream, out: &mut Vec<u8>, contexts: bool, depth: usize) {
            assert!(depth <= 128, "token stream exceeds protocol nesting limit");
            number(out, count(value.0.len()));
            for token in &value.0 {
                let span = token.span();
                number(out, span.start);
                number(out, span.end);
                if contexts {
                    number(out, span.context);
                }
                match token {
                    TokenTree::Group(g) => {
                        out.push(match g.delimiter {
                            Delimiter::Parenthesis => 0,
                            Delimiter::Brace => 1,
                            Delimiter::Bracket => 2,
                            Delimiter::None => 3,
                        });
                        stream(&g.stream, out, contexts, depth + 1);
                    }
                    TokenTree::Ident(i) => {
                        out.push(4);
                        number(out, count(i.text.len()));
                        out.extend(i.text.as_bytes());
                    }
                    TokenTree::Literal(l) => {
                        out.push(5);
                        number(out, count(l.text.len()));
                        out.extend(l.text.as_bytes());
                    }
                    TokenTree::Punct(p) => {
                        out.push(6);
                        number(out, p.ch as u32);
                        out.push(u8::from(p.spacing == Spacing::Joint));
                    }
                }
            }
        }
        let contexts = has_context(self, 0);
        let mut out = if contexts { b"FPM2" } else { b"FPM1" }.to_vec();
        stream(self, &mut out, contexts, 0);
        out
    }
    /// Decodes a bounded, versioned token message.
    pub fn from_wire(bytes: &[u8]) -> Result<Self, LexError> {
        struct Reader<'a> {
            remaining: &'a [u8],
            contexts: bool,
        }
        impl Reader<'_> {
            fn take(&mut self, n: usize) -> Result<&[u8], LexError> {
                if n > self.remaining.len() {
                    return Err(LexError);
                }
                let (a, b) = self.remaining.split_at(n);
                self.remaining = b;
                Ok(a)
            }
            fn byte(&mut self) -> Result<u8, LexError> {
                Ok(self.take(1)?[0])
            }
            fn number(&mut self) -> Result<u32, LexError> {
                Ok(u32::from_le_bytes(
                    self.take(4)?.try_into().map_err(|_| LexError)?,
                ))
            }
            fn text(&mut self) -> Result<String, LexError> {
                let n = self.number()? as usize;
                String::from_utf8(self.take(n)?.to_vec()).map_err(|_| LexError)
            }
            fn stream(&mut self, depth: usize) -> Result<TokenStream, LexError> {
                if depth > 128 {
                    return Err(LexError);
                }
                let n = self.number()? as usize;
                if n > self.remaining.len() / (9 + usize::from(self.contexts) * 4) {
                    return Err(LexError);
                }
                let mut out = TokenStream(Vec::with_capacity(n));
                for _ in 0..n {
                    let start = self.number()?;
                    let end = self.number()?;
                    if start > end {
                        return Err(LexError);
                    }
                    let context = if self.contexts { self.number()? } else { 0 };
                    let span = if start == 0 && end == 0 {
                        Span {
                            start: 0,
                            end: 0,
                            context,
                            call_site: true,
                        }
                    } else {
                        Span::with_context(start, end, context)
                    };
                    let tag = self.byte()?;
                    let token = match tag {
                        0..=3 => TokenTree::Group(Group {
                            delimiter: match tag {
                                0 => Delimiter::Parenthesis,
                                1 => Delimiter::Brace,
                                2 => Delimiter::Bracket,
                                _ => Delimiter::None,
                            },
                            stream: self.stream(depth + 1)?,
                            span,
                        }),
                        4 => {
                            let text = self.text()?;
                            let text = if let Some(raw) = text.strip_prefix("r#") {
                                if !is_identifier(raw)
                                    || matches!(raw, "self" | "super" | "crate" | "Self" | "_")
                                {
                                    return Err(LexError);
                                }
                                if raw.is_ascii() {
                                    text
                                } else {
                                    format!("r#{}", unicode::normalize(raw))
                                }
                            } else {
                                if !is_identifier(&text) {
                                    return Err(LexError);
                                }
                                if text.is_ascii() {
                                    text
                                } else {
                                    unicode::normalize(&text)
                                }
                            };
                            TokenTree::Ident(Ident { text, span })
                        }
                        5 => {
                            let text = self.text()?;
                            let mut literal: Literal = text.parse()?;
                            literal.set_span(span);
                            TokenTree::Literal(literal)
                        }
                        6 => {
                            let ch = char::from_u32(self.number()?).ok_or(LexError)?;
                            if !is_punct(ch) {
                                return Err(LexError);
                            }
                            let spacing = match self.byte()? {
                                0 => Spacing::Alone,
                                1 => Spacing::Joint,
                                _ => return Err(LexError),
                            };
                            TokenTree::Punct(Punct { ch, spacing, span })
                        }
                        _ => return Err(LexError),
                    };
                    out.0.push(token);
                }
                Ok(out)
            }
        }
        if bytes.len() > 64 * 1024 * 1024 {
            return Err(LexError);
        }
        let contexts = match bytes.get(..4) {
            Some(b"FPM1") => false,
            Some(b"FPM2") => true,
            _ => return Err(LexError),
        };
        let mut reader = Reader {
            remaining: &bytes[4..],
            contexts,
        };
        let stream = reader.stream(0)?;
        if !reader.remaining.is_empty() {
            return Err(LexError);
        }
        Ok(stream)
    }
}

/// Writes the dependency-free token API sources used by macro host compilers.
#[cfg(feature = "host")]
pub fn write_sources(directory: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(directory)?;
    for (name, text) in [
        ("lib.rs", include_str!("lib.rs")),
        ("unicode.rs", include_str!("unicode.rs")),
        ("unicode_data.rs", include_str!("unicode_data.rs")),
    ] {
        std::fs::write(directory.join(name), text)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parsed_tokens_have_call_site_spans() {
        fn check(stream: TokenStream) {
            for token in stream {
                assert_eq!(token.span(), Span::call_site());
                if let TokenTree::Group(group) = token {
                    check(group.stream());
                }
            }
        }
        check("before { nested(42) }".parse().unwrap());
    }
    #[test]
    fn identifiers_normalize_and_preserve_combining_marks() {
        let ident = Ident::new("e\u{301}", Span::call_site());
        assert_eq!(ident.to_string(), "é");
        let ident = Ident::new("a\u{327}", Span::call_site());
        assert_eq!(ident.to_string(), "a\u{327}");
        assert_eq!(
            Ident::new_raw("e\u{301}", Span::call_site()).to_string(),
            "r#é"
        );
        assert!(is_identifier("a\u{301}"));
        assert!(!is_identifier("\u{301}a"));
        assert!(!is_identifier("a²"));
    }

    #[test]
    fn span_endpoints_are_empty_spans() {
        let span = Span::new(4, 12);
        assert_eq!(span.start(), Span::new(4, 4));
        assert_eq!(span.end(), Span::new(12, 12));
        assert_eq!(span.resolved_at(Span::call_site()), span);
        assert_eq!(Span::call_site().resolved_at(span), Span::call_site());
        let group = Group::new(Delimiter::Brace, TokenStream::new());
        assert_eq!(group.span_open(), Span::call_site());
        assert_eq!(group.span_close(), Span::call_site());
    }

    #[test]
    fn wire_preserves_tokens() {
        let original: TokenStream = "fn r#type<'a>(x: &'a str) -> i32 { -12 + 3 }"
            .parse()
            .unwrap();
        let decoded = TokenStream::from_wire(&original.to_wire()).unwrap();
        assert_eq!(format!("{original:?}"), format!("{decoded:?}"));
        assert_eq!(original.to_string(), decoded.to_string());
    }
    #[test]
    fn raw_strings_and_character_literals() {
        let stream: TokenStream = "r###\"hello\"### b'x' '\\u{61}' br#\"raw\"#"
            .parse()
            .unwrap();
        assert_eq!(stream.into_iter().count(), 4);
    }
    #[test]
    fn malformed_streams_are_rejected() {
        for source in [
            "(",
            "}",
            "\"unterminated",
            "/* never closed",
            "2e",
            "0x",
            "0b2",
            "r#",
            "r#_",
            "r#self",
            "r##bad",
            "\"bad\\q\"",
            "'ab'",
            "b'ф'",
            "\"\\u{D800}\"",
            "a\u{A0}b",
        ] {
            assert!(source.parse::<TokenStream>().is_err(), "{source}");
        }
        let wire = "a + b".parse::<TokenStream>().unwrap().to_wire();
        for end in 0..wire.len() {
            assert!(TokenStream::from_wire(&wire[..end]).is_err());
        }
        let mut trailing = wire;
        trailing.push(0);
        assert!(TokenStream::from_wire(&trailing).is_err());
    }
}

#[cfg(test)]
mod token_tests {
    use super::*;
    #[test]
    fn docs_become_attributes() {
        let tokens: TokenStream = "/// text\n/** block */ struct S;".parse().unwrap();
        assert_eq!(
            tokens.to_string(),
            "# [doc = \" text\"] # [doc = \" block \"] struct S ;"
        );
    }
    #[test]
    fn lifetime_and_negative_literal_are_distinct_tokens() {
        let trees: Vec<_> = "'life -12"
            .parse::<TokenStream>()
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(trees.len(), 4);
        assert!(
            matches!(&trees[0],TokenTree::Punct(p) if p.as_char()=='\'' && p.spacing()==Spacing::Joint)
        );
        assert_eq!(Literal::i32_unsuffixed(-12).to_string(), "-12");
        assert_eq!("-12".parse::<Literal>().unwrap().to_string(), "-12");
    }
    #[test]
    fn invisible_groups_survive_wire() {
        let group = Group::new(Delimiter::None, "a + b".parse().unwrap());
        let stream = TokenStream::from(TokenTree::from(group));
        let decoded = TokenStream::from_wire(&stream.to_wire()).unwrap();
        assert!(
            matches!(decoded.into_iter().next(),Some(TokenTree::Group(g)) if g.delimiter()==Delimiter::None)
        );
    }
    #[test]
    fn integer_field_access_is_not_a_literal() {
        let tokens: TokenStream = "1.foo 1..2 1.25".parse().unwrap();
        assert_eq!(tokens.to_string(), "1 . foo 1 .. 2 1.25");
    }

    #[test]
    fn group_delimiter_spans_handle_empty_and_none() {
        let mut empty = Group::new(Delimiter::Brace, TokenStream::new());
        empty.set_span(Span::new(10, 10));
        assert_eq!(empty.span_open(), Span::new(10, 10));
        assert_eq!(empty.span_close(), Span::new(10, 10));

        let mut none = Group::new(Delimiter::None, TokenStream::new());
        none.set_span(Span::new(4, 12));
        assert_eq!(none.span_open(), Span::new(4, 12));
        assert_eq!(none.span_close(), Span::new(4, 12));

        let mut braced = Group::new(Delimiter::Brace, TokenStream::new());
        braced.set_span(Span::new(4, 12));
        assert_eq!(braced.span_open(), Span::new(4, 5));
        assert_eq!(braced.span_close(), Span::new(11, 12));
    }

    #[test]
    fn relative_positions_resolve_from_the_origin_and_location_reads_are_reported() {
        let base = __FLUX_SOURCE_POSITIONS;
        let source = SpanSource {
            path: PathBuf::from("test.rs"),
            snapshot: PathBuf::new(),
            text: std::cell::OnceCell::from(Some("ab\ncd\néf".to_owned())),
            newlines: std::cell::OnceCell::new(),
            range_base: 100,
            // Source position 103, the start of line 2.
            origin: Some(103),
            call: Span::new(base + 3, base + 6),
            mixed_context: 7,
        };
        let _guard = SpanSourceGuard::enter(source);
        let observed = || OBSERVED_LOCATION.with(|observed| observed.replace(false));
        // Spans, their order and their context are the request's own.
        let call = Span::call_site();
        assert_eq!(call.start(), Span::new(base + 3, base + 3));
        assert_eq!(
            call.join(Span::new(base, base + 2)),
            Some(Span::new(base, base + 6))
        );
        assert_eq!(Span::mixed_site().context(), 7);
        assert!(!observed());
        // Lines, columns and paths are where the request is in its file.
        assert_eq!((call.line(), call.column()), (3, 1));
        assert!(observed());
        assert_eq!(Span::new(base, base + 2).line(), 2);
        assert!(observed());
        // A position below the marker is still one the macro made up.
        assert_eq!(Span::new(100, 102).column(), 1);
        assert!(observed());
        assert_eq!(call.file(), "test.rs");
        assert!(observed());
        assert_eq!(call.local_file(), Some(PathBuf::from("test.rs")));
        assert!(observed());
    }

    #[test]
    fn span_guard_restores_on_panic_and_distinguishes_byte_zero() {
        let text = "ab\ncd\néf".to_owned();
        let source = SpanSource {
            path: PathBuf::from("test.rs"),
            snapshot: PathBuf::new(),
            text: std::cell::OnceCell::from(Some(text)),
            newlines: std::cell::OnceCell::new(),
            range_base: 100,
            origin: None,
            call: Span::new(106, 109),
            mixed_context: 7,
        };
        assert!(!is_available());
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = SpanSourceGuard::enter(source);
            assert!(is_available());
            // call_site resolves to source.call (106..109 -> line 3, col 1).
            assert_eq!(Span::call_site().line(), 3);
            assert_eq!(Span::call_site().column(), 1);
            assert_eq!(
                Span::call_site().join(Span::new(109, 111)),
                Some(Span::new(106, 111))
            );
            // Byte-0 empty span does NOT alias call_site.
            assert_ne!(Span::new(0, 0), Span::call_site());
            assert_eq!(Span::new(0, 5).start(), Span::new(0, 0));
            assert_eq!(Span::new(0, 0).join(Span::new(5, 8)), Some(Span::new(0, 8)));
            // Line/column lookup using newline offset index.
            assert_eq!(Span::new(100, 102).line(), 1);
            assert_eq!(Span::new(100, 102).column(), 1);
            assert_eq!(Span::new(102, 102).line(), 1);
            assert_eq!(Span::new(102, 102).column(), 3);
            assert_eq!(Span::new(103, 105).line(), 2);
            assert_eq!(Span::new(103, 105).column(), 1);
            assert_eq!(Span::new(108, 109).line(), 3);
            assert_eq!(Span::new(108, 109).column(), 2);
            panic!("unwind test");
        }));
        assert!(panicked.is_err());
        assert!(!is_available());
        // Outside host: unresolved call_site does not join with concrete spans.
        assert_eq!(Span::call_site().join(Span::new(4, 8)), None);
        assert_eq!(
            Span::call_site().join(Span::call_site()),
            Some(Span::call_site())
        );
    }

    #[test]
    fn raw_string_edge_cases_and_char_quote_lexing() {
        let hashes_255 = "#".repeat(255);
        let ok_255 = format!("r{hashes_255}\"ok\"{hashes_255}");
        assert!(ok_255.parse::<TokenStream>().is_ok());

        let hashes_256 = "#".repeat(256);
        let err_256 = format!("r{hashes_256}\"too many\"{hashes_256}");
        assert!(err_256.parse::<TokenStream>().is_err());

        assert!("br\"ascii\"".parse::<TokenStream>().is_ok());
        assert!("br\"é\"".parse::<TokenStream>().is_err());
        assert!("cr\"ok\"".parse::<TokenStream>().is_ok());
        assert!("cr\"nul\0byte\"".parse::<TokenStream>().is_err());

        for bad in ["b'a", "b'", "'", "' ", "'1", "'+"] {
            assert!(bad.parse::<TokenStream>().is_err(), "{bad:?}");
        }
        assert!("'+'".parse::<TokenStream>().is_ok());

        // Literal span covers its suffix.
        let mut lexer = Lexer {
            text: "\"hi\"suf",
            pos: 0,
        };
        let stream = lexer.stream(None, 0).unwrap();
        let lit = stream.into_iter().next().unwrap();
        assert_eq!(lit.span(), Span::new(0, 7));
    }

    #[test]
    fn wire_validates_decoded_idents_literals_and_enforces_depth() {
        fn encode_single(tag: u8, payload: &str) -> Vec<u8> {
            let mut out = b"FPM1".to_vec();
            out.extend(1u32.to_le_bytes()); // count
            out.extend(0u32.to_le_bytes()); // start
            out.extend(0u32.to_le_bytes()); // end
            out.push(tag);
            out.extend((payload.len() as u32).to_le_bytes());
            out.extend(payload.as_bytes());
            out
        }

        // Forbidden raw idents rejected on wire.
        for bad_raw in ["r#self", "r#super", "r#crate", "r#Self", "r#_"] {
            assert!(
                TokenStream::from_wire(&encode_single(4, bad_raw)).is_err(),
                "{bad_raw}"
            );
        }
        // Non-NFC ident normalized on wire.
        let decoded = TokenStream::from_wire(&encode_single(4, "r#e\u{301}")).unwrap();
        assert_eq!(decoded.to_string(), "r#é");

        // Arbitrary/invalid literal text rejected on wire.
        for bad_lit in ["", "not a literal", "-true", "1 + 2", " 1"] {
            assert!(
                TokenStream::from_wire(&encode_single(5, bad_lit)).is_err(),
                "{bad_lit:?}"
            );
        }
        let ok_lit = TokenStream::from_wire(&encode_single(5, "-42i32")).unwrap();
        assert_eq!(ok_lit.to_string(), "-42i32");

        // Nesting depth 128 round-trips; 129 panics in to_wire.
        let mut nested = TokenStream::new();
        for _ in 0..128 {
            nested = TokenStream::from(TokenTree::from(Group::new(Delimiter::Parenthesis, nested)));
        }
        let wire = nested.to_wire();
        assert!(TokenStream::from_wire(&wire).is_ok());

        let too_deep =
            TokenStream::from(TokenTree::from(Group::new(Delimiter::Parenthesis, nested)));
        assert!(std::panic::catch_unwind(|| too_deep.to_wire()).is_err());
    }
}
