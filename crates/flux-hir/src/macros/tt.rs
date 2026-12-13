//! Tokens as macros see them: raw tokens (punctuation one character
//! each, as the lexer makes them) with where each came from, and views
//! of them glued into Rust's tokens (`::`, `=>`) and delimited groups.

use flux_intern::Symbol;
use flux_syntax::parser::{Fragment, Input, TokenFlags};
use flux_syntax::{Edition, Parse, SyntaxKind, SyntaxNode, T, TextRange, TokenOrigin};

use super::CallSite;
use super::mbe::FragKind;

/// One raw token of a macro's input or output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tok {
    pub edition: flux_syntax::Edition,
    pub kind: SyntaxKind,
    pub text: Symbol,
    /// Whether the next token touches it: `=` then `>` joint is `=>`.
    pub joint: bool,
    pub origin: TokenOrigin,
}

/// The group of tokens written in the file being lowered, outside any
/// macro definition: in order there.
pub(crate) const SOURCE_GROUP: u32 = 1;

impl Tok {
    /// What the parser knows about the token besides its kind.
    fn flags(&self) -> TokenFlags {
        let flags = TokenFlags::of_text(self.kind, self.text.as_str())
            .with(self.origin.token_flags(self.kind));
        if self.joint {
            flags.with(TokenFlags::JOINT)
        } else {
            flags
        }
    }

    pub(crate) fn range(&self) -> TextRange {
        self.origin.range
    }
}

/// `toks` as the parser reads them, which does not see the markers around
/// forwarded fragments.
pub(crate) fn parser_input(toks: &[Tok]) -> Input {
    let mut input = Input::with_edition(toks.first().map_or(Edition::default(), |t| t.edition));
    for tok in toks.iter().filter(|t| t.kind != SyntaxKind::COMMENT) {
        input.push(tok.kind, tok.flags());
    }
    input
}

/// The significant tokens of `node`, inner nodes included, each with its
/// origin: in a file, its range there in [`SOURCE_GROUP`]; in a macro
/// expansion's tree, where the expander said it came from.
pub(crate) fn tokens_of(node: SyntaxNode<'_>, out: &mut Vec<Tok>) {
    tokens_ignoring(node, &[], out);
}

pub(crate) fn tokens_ignoring(node: SyntaxNode<'_>, skip: &[TextRange], out: &mut Vec<Tok>) {
    tokens_filtered(node, skip, &[], false, out);
}

/// Emits a configured derive item. Replacements use disjoint raw ranges in source order.
pub(crate) fn configured_proc_tokens(
    node: SyntaxNode<'_>,
    skip: &[TextRange],
    replacements: &[(TextRange, Vec<Tok>)],
    out: &mut Vec<Tok>,
) {
    tokens_filtered(node, skip, replacements, false, out);
}

/// [`tokens_of`] for the input of a `macro_rules!` call, keeping the
/// markers that an expansion left around forwarded fragments.
pub(crate) fn rules_call_tokens(node: SyntaxNode<'_>, out: &mut Vec<Tok>) {
    tokens_filtered(node, &[], &[], true, out);
}

/// What a `macro_rules!` expansion writes for a `vis` fragment that
/// matched nothing. rustc forwards the fragment as an invisible group,
/// which a later `$v:vis` matches and literal tokens do not. The marker
/// is a comment, so everything but a `macro_rules!` matcher skips it.
pub(crate) const EMPTY_VIS: &str = "/*vis*/";

/// What an expansion writes after a fragment that it forwards to another
/// macro; see [`FragKind::marker`] for what it writes before.
pub(crate) const FRAGMENT_END: &str = "/*>*/";

impl Tok {
    pub(crate) fn is_empty_vis(&self) -> bool {
        self.kind == SyntaxKind::COMMENT && self.text.as_str() == EMPTY_VIS
    }

    pub(crate) fn is_fragment_end(&self) -> bool {
        self.kind == SyntaxKind::COMMENT && self.text.as_str() == FRAGMENT_END
    }

    /// The fragment whose invisible group starts here.
    pub(crate) fn fragment_start(&self) -> Option<FragKind> {
        match self.kind {
            SyntaxKind::COMMENT => FragKind::from_marker(self.text.as_str()),
            T!['('] if self.origin.is_type_fragment() => Some(FragKind::Ty),
            T!['('] if self.origin.is_expr_fragment() => Some(FragKind::Expr),
            T!['('] if self.origin.is_stmt_fragment() => Some(FragKind::Stmt),
            _ => None,
        }
    }
}

/// Parses `toks`, which a macro made at `call`, as `fragment`.
pub(crate) fn parse(
    toks: &[Tok],
    site: &CallSite<'_>,
    call: TextRange,
    fragment: Fragment,
) -> Parse {
    let mut starts = Vec::with_capacity(toks.len());
    let text = write_text(toks, &mut starts);
    let at = || starts.iter().copied().zip(toks);
    let origins: Vec<_> = at().map(|(start, t)| (start, t.origin)).collect();
    let kinds: Vec<_> = at().map(|(start, t)| (start, t.kind)).collect();
    let editions: Vec<_> = at().map(|(start, t)| (start, t.edition)).collect();
    flux_syntax::parse_expansion_with_token_kinds(
        text.into(),
        &origins,
        &kinds,
        call,
        fragment,
        site.items.edition(site.module),
    )
    .with_token_editions(&editions)
    .with_cfg_options(site.items.crates[site.krate.0 as usize].cfg.clone())
    .with_outermost_call(site.outermost_call)
}

fn doc_comment(text: &str) -> Option<(bool, String)> {
    let inner = flux_syntax::lexer::doc_comment(text)?;
    let text = if text.starts_with("//") {
        &text[3..]
    } else {
        text.get(3..text.len() - 2)?
    };
    Some((
        inner,
        text.replace("\r\n", "\n").trim_end_matches('\r').to_owned(),
    ))
}
fn tokens_filtered(
    node: SyntaxNode<'_>,
    skip: &[TextRange],
    replacements: &[(TextRange, Vec<Tok>)],
    markers: bool,
    out: &mut Vec<Tok>,
) {
    let tree = node.tree();
    // Only an expansion's tree has origins, and only an expansion writes
    // markers.
    let markers = markers && tree.is_expansion();
    let is_marker = |text: &str| {
        markers
            && (text == EMPTY_VIS || text == FRAGMENT_END || FragKind::from_marker(text).is_some())
    };
    let mut tokens = node
        .tokens()
        .filter(|t| {
            (!t.kind().is_trivia()
                || (t.kind() == SyntaxKind::COMMENT
                    && (doc_comment(t.text()).is_some() || is_marker(t.text()))))
                && !skip.iter().any(|range| {
                    range.start() <= t.raw_range().start() && t.raw_range().end() <= range.end()
                })
        })
        .peekable();
    let mut replacements = replacements.iter().peekable();
    while let Some(token) = tokens.next() {
        let raw = token.raw_range();
        while replacements
            .peek()
            .is_some_and(|(range, _)| range.end() <= raw.start())
        {
            replacements.next();
        }
        if replacements
            .peek()
            .is_some_and(|(range, _)| range.start() == raw.start())
        {
            let (range, replacement) = replacements.next().unwrap();
            while tokens
                .peek()
                .is_some_and(|next| next.raw_range().start() < range.end())
            {
                tokens.next();
            }
            out.extend_from_slice(replacement);
            continue;
        }
        let origin = tree.token_origin(token.index()).unwrap_or(TokenOrigin {
            range: token.text_range(),
            group: SOURCE_GROUP,
            ctxt: 0,
        });
        if token.kind() == SyntaxKind::COMMENT {
            if is_marker(token.text()) {
                out.push(Tok {
                    edition: token.edition(),
                    kind: SyntaxKind::COMMENT,
                    text: Symbol::intern(token.text()),
                    joint: false,
                    origin,
                });
            } else if let Some((inner, text)) = doc_comment(token.text()) {
                // rustc passes doc comments to macros as raw strings. Pick
                // the smallest delimiter that cannot close inside the text.
                let hashes = text
                    .split('"')
                    .skip(1)
                    .map(|suffix| suffix.bytes().take_while(|&byte| byte == b'#').count() + 1)
                    .max()
                    .unwrap_or(0);
                let hashes = "#".repeat(hashes);
                let marker = if inner { "!" } else { "" };
                let text = format!(r##"#{marker}[doc = r{hashes}"{text}"{hashes}]"##);
                let lexed = flux_syntax::LexedStr::with_edition(&text, token.edition());
                for i in 0..lexed.len() {
                    if !lexed.kind(i).is_trivia() {
                        out.push(Tok {
                            edition: token.edition(),
                            kind: lexed.kind(i),
                            text: Symbol::intern(lexed.token_text(i)),
                            joint: false,
                            origin,
                        });
                    }
                }
            }
            continue;
        }
        let joint_next = tokens
            .peek()
            .is_some_and(|next| next.raw_range().start() == raw.end());
        // Contextual keywords become identifiers again in token trees.
        let kind = match token.lexical_kind() {
            T![union] => SyntaxKind::IDENT,
            kind => kind,
        };
        match kind.composite_parts() {
            // The parser glued it: split it again, joint.
            Some(parts) => {
                for (i, &part) in parts.iter().enumerate() {
                    let last = i + 1 == parts.len();
                    out.push(Tok {
                        edition: token.edition(),
                        kind: part,
                        text: Symbol::intern(punct_text(part)),
                        joint: !last || joint_next,
                        origin,
                    });
                }
            }
            None => out.push(Tok {
                edition: token.edition(),
                kind,
                text: Symbol::intern(token.text()),
                joint: joint_next,
                origin,
            }),
        }
    }
}

/// The text of single-character punctuation.
pub(crate) fn punct_text(kind: SyntaxKind) -> &'static str {
    match kind {
        T![;] => ";",
        T![,] => ",",
        T!['('] => "(",
        T![')'] => ")",
        T!['{'] => "{",
        T!['}'] => "}",
        T!['['] => "[",
        T![']'] => "]",
        T![<] => "<",
        T![>] => ">",
        T![@] => "@",
        T![#] => "#",
        T![~] => "~",
        T![?] => "?",
        T![$] => "$",
        T![&] => "&",
        T![|] => "|",
        T![+] => "+",
        T![*] => "*",
        T![/] => "/",
        T![^] => "^",
        T![%] => "%",
        T![_] => "_",
        T![.] => ".",
        T![:] => ":",
        T![=] => "=",
        T![!] => "!",
        T![-] => "-",
        _ => "",
    }
}

/// A token as Rust's macros see it: raw tokens glued as rustc's lexer
/// glues them (`=` `>` joint is one `=>`), raw tokens `raw..raw + len`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Glued {
    pub kind: SyntaxKind,
    pub raw: u32,
    pub len: u32,
}

/// Composite punctuation, longest first.
const COMPOSITES: &[SyntaxKind] = &[
    T![...],
    T![..=],
    T![<<=],
    T![>>=],
    T![..],
    T![::],
    T![==],
    T![=>],
    T![!=],
    T![->],
    T![<=],
    T![>=],
    T![&&],
    T![||],
    T![<<],
    T![>>],
    T![+=],
    T![-=],
    T![*=],
    T![/=],
    T![%=],
    T![^=],
    T![&=],
    T![|=],
];

/// `toks` glued into Rust's tokens.
pub(crate) fn glue(toks: &[Tok]) -> Vec<Glued> {
    let mut out = Vec::with_capacity(toks.len());
    let mut i = 0;
    while i < toks.len() {
        let glued = glue_at(toks, i);
        i += glued.len as usize;
        out.push(glued);
    }
    out
}

/// The token at a raw cursor, including a suffix exposed when the parser
/// splits punctuation such as the closing `>` of `>=` or `>>=`.
pub(crate) fn glue_at(toks: &[Tok], i: usize) -> Glued {
    let mut glued = Glued {
        kind: toks[i].kind,
        raw: i as u32,
        len: 1,
    };
    if toks[i].joint && toks[i].kind.is_punct() {
        for &composite in COMPOSITES {
            let parts = composite.composite_parts().expect("composite");
            let fits = parts.iter().enumerate().all(|(j, &part)| {
                toks.get(i + j).is_some_and(|t| t.kind == part)
                    && (j + 1 == parts.len() || toks[i + j].joint)
            });
            if fits {
                glued = Glued {
                    kind: composite,
                    raw: i as u32,
                    len: parts.len() as u32,
                };
                break;
            }
        }
    }
    glued
}

/// For each glued token that opens a group, the index of the one that
/// closes it; `u32::MAX` elsewhere and for unclosed groups.
pub(crate) fn match_delimiters(glued: &[Glued]) -> Vec<u32> {
    let mut closes = vec![u32::MAX; glued.len()];
    let mut open: Vec<usize> = Vec::new();
    for (i, g) in glued.iter().enumerate() {
        match g.kind {
            T!['('] | T!['['] | T!['{'] => open.push(i),
            T![')'] | T![']'] | T!['}'] => {
                if let Some(o) = open.pop() {
                    closes[o] = i as u32;
                }
            }
            _ => {}
        }
    }
    closes
}

pub(crate) fn is_open(kind: SyntaxKind) -> bool {
    matches!(kind, T!['('] | T!['['] | T!['{'])
}

pub(crate) fn is_close(kind: SyntaxKind) -> bool {
    matches!(kind, T![')'] | T![']'] | T!['}'])
}

/// Whether two glued tokens are the same token, as a matcher compares
/// them: of one kind and, for names and literals, one text.
pub(crate) fn same_token(a: &[Tok], ga: Glued, b: &[Tok], gb: Glued) -> bool {
    if ga.kind != gb.kind {
        return false;
    }
    // Fragment wrappers are not literal parentheses in the forwarded input.
    if matches!(gb.kind, T!['('] | T![')']) && b[gb.raw as usize].origin.range.is_empty() {
        return false;
    }
    match ga.kind {
        T![crate] => {
            super::definition_crate(a[ga.raw as usize].origin.ctxt).is_some()
                == super::definition_crate(b[gb.raw as usize].origin.ctxt).is_some()
        }
        SyntaxKind::IDENT | SyntaxKind::LIFETIME_IDENT => {
            a[ga.raw as usize].text == b[gb.raw as usize].text
        }
        k if k.is_literal() => a[ga.raw as usize].text == b[gb.raw as usize].text,
        _ => true,
    }
}

/// How a token is named in messages: `` `x` ``, or the text of each part.
pub(crate) fn describe(toks: &[Tok], g: Glued) -> String {
    let mut s = String::new();
    for t in &toks[g.raw as usize..(g.raw + g.len) as usize] {
        s.push_str(t.text.as_str());
    }
    format!("`{s}`")
}

/// The text of `toks` with Rust's spacing for a macro expansion's tree:
/// a space between tokens, except punctuation that touched the next.
/// Each token's start offset in it goes to `starts`.
pub(crate) fn write_text(toks: &[Tok], starts: &mut Vec<u32>) -> String {
    let mut text = String::with_capacity(toks.len() * 4);
    let mut prev: Option<&Tok> = None;
    for t in toks {
        if let Some(p) = prev
            && !(p.joint
                && ((p.kind.is_punct() && t.kind.is_punct())
                    || (p.kind.is_literal()
                        && !matches!(p.kind, SyntaxKind::INT_NUMBER | SyntaxKind::FLOAT_NUMBER)
                        && (t.kind == SyntaxKind::IDENT || t.kind.is_keyword())
                        && p.origin.source_group() == t.origin.source_group()
                        && p.origin.ctxt == t.origin.ctxt
                        && (p.origin.range.end() == t.origin.range.start()
                            || p.origin.range == t.origin.range))))
        {
            text.push(' ');
        }
        starts.push(text.len() as u32);
        text.push_str(t.text.as_str());
        prev = Some(t);
    }
    text
}

/// `toks` as rustc's `stringify!` prints them, except that rustc breaks
/// lines longer than 78 columns.
///
/// Tokens that came from the source are spaced as they were written
/// there, even after passing through other macros (`dbg!(a+b)`'s
/// `stringify!($val)`), except where [`space_between`] drops the space.
/// Those a macro's definition wrote are as if spaces surrounded them. The
/// parentheses that keep an expression fragment one expression are left
/// out, as rustc prints the fragment's expression.
pub(crate) fn pretty(toks: &[Tok]) -> String {
    let invisible = |t: &Tok| {
        matches!(t.kind, T!['('] | T![')'])
            && t.origin.range.is_empty()
            && t.origin.source_group() != TokenOrigin::SYNTHETIC
    };
    let toks: Vec<Tok> = toks.iter().filter(|t| !invisible(t)).copied().collect();
    // Whether the source or the macro's definition has a space after `p`.
    let gap = |p: &Tok, t: &Tok| {
        let group = p.origin.source_group();
        let delimiter = is_open(p.kind) || is_close(p.kind);
        if !matches!(group, SOURCE_GROUP | TokenOrigin::SYNTHETIC) && !delimiter {
            true
        } else if group == t.origin.source_group()
            && group != TokenOrigin::SYNTHETIC
            && p.origin.range.end() <= t.origin.range.start()
        {
            p.origin.range.end() < t.origin.range.start()
        } else {
            !p.joint
        }
    };
    let mut text = String::new();
    let mut prev: Option<Glued> = None;
    // For each open delimiter, whether a space follows it.
    let mut open = Vec::new();
    for g in glue(&toks) {
        if let Some(p) = prev {
            let last = &toks[(p.raw + p.len - 1) as usize];
            let first = &toks[g.raw as usize];
            let space = if is_close(g.kind) {
                open.pop().unwrap_or(false) && !is_open(p.kind)
            } else if is_open(p.kind) {
                let space = p.kind == T!['{'] && gap(last, first);
                if let Some(open) = open.last_mut() {
                    *open = space;
                }
                space
            } else {
                gap(last, first) && space_between(p.kind, g.kind)
            };
            if space {
                text.push(' ');
            }
        }
        if is_open(g.kind) {
            open.push(false);
        }
        for t in &toks[g.raw as usize..(g.raw + g.len) as usize] {
            text.push_str(t.text.as_str());
        }
        prev = Some(g);
    }
    text
}

/// Whether rustc prints the space between tokens `a` and `b`: its
/// function of the same name.
fn space_between(a: SyntaxKind, b: SyntaxKind) -> bool {
    let reserved = a == T![_] || a.is_keyword();
    let name = a == SyntaxKind::IDENT || reserved;
    let punct = a.is_punct() && !is_close(a) && a != T![_];
    match b {
        T![,] | T![;] | T![.] if !punct => false,
        T![!] if name => reserved,
        T!['('] if name => reserved && !matches!(a, T![fn] | T![Self] | T![pub]),
        T!['['] if a == T![#] => false,
        _ if a == T![.] => b.is_punct() && !is_open(b) && b != T![_],
        _ if a == T![$] => b != SyntaxKind::IDENT && !b.is_keyword(),
        _ => true,
    }
}
