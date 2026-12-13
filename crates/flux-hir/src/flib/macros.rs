//! Declarative macro tokens and hygiene. Matchers are rebuilt from saved tokens.
use super::{Decode, Decoder, Encode, Encoder, Error};
use crate::macros::tt::Tok;
use crate::macros::{MacroDef, MacroKind, MacroScope};
use flux_syntax::{SyntaxKind, TokenOrigin};
use std::sync::Arc;

use crate::Derive;
use crate::macros::builtin::Builtin;

const BUILTINS: &[Builtin] = &[
    Builtin::Derive,
    Builtin::Asm,
    Builtin::Assert,
    Builtin::Panic,
    Builtin::Unreachable,
    Builtin::FormatArgs,
    Builtin::ConstFormatArgs,
    Builtin::FormatArgsNl,
    Builtin::Concat,
    Builtin::Stringify,
    Builtin::Include,
    Builtin::IncludeStr,
    Builtin::IncludeBytes,
    Builtin::Env,
    Builtin::OptionEnv,
    Builtin::Line,
    Builtin::Column,
    Builtin::File,
    Builtin::ModulePath,
    Builtin::Cfg,
    Builtin::CompileError,
    Builtin::Unsupported,
    Builtin::OffsetOf,
    Builtin::Pin,
    Builtin::CfgSelect,
    Builtin::GlobalAsm,
    Builtin::DeriveTrait(Derive::Clone),
    Builtin::DeriveTrait(Derive::Copy),
    Builtin::DeriveTrait(Derive::PartialEq),
    Builtin::DeriveTrait(Derive::Eq),
    Builtin::DeriveTrait(Derive::PartialOrd),
    Builtin::DeriveTrait(Derive::Ord),
    Builtin::DeriveTrait(Derive::Default),
    Builtin::DeriveTrait(Derive::Debug),
    Builtin::DeriveTrait(Derive::Hash),
    Builtin::Test,
    Builtin::GlobalAllocator,
    Builtin::NakedAsm,
];

impl Encode for TokenOrigin {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        self.range.encode(e)?;
        let source = self.source_group();
        let group = if source == 0 {
            0
        } else {
            let next = e.groups.len() as u32 + 1;
            *e.groups.entry(source).or_insert(next)
        };
        (group | self.fragment_flags()).encode(e)?;
        if let Some(krate) = crate::macros::definition_crate(self.ctxt) {
            2u8.encode(e)?;
            krate.encode(e)
        } else if self.ctxt == 0 {
            0u8.encode(e)
        } else {
            1u8.encode(e)?;
            let next = e.contexts.len() as u32 + 1;
            let ctxt = *e.contexts.entry(self.ctxt).or_insert(next);
            ctxt.encode(e)
        }
    }
}
impl Decode for TokenOrigin {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        let range = Decode::decode(d)?;
        let wire = u32::decode(d)?;
        let source = wire & (TokenOrigin::MAX_SOURCE_GROUP + 1);
        let group = if source == 0 {
            0
        } else {
            *d.groups
                .entry(source)
                .or_insert_with(crate::macros::fresh_group)
        };
        let ctxt = match u8::decode(d)? {
            0 => 0,
            1 => {
                let wire = u32::decode(d)?;
                *d.contexts
                    .entry(wire)
                    .or_insert_with(crate::macros::fresh_ctxt)
            }
            2 => {
                let krate = crate::CrateId::decode(d)?;
                if krate.0 >= 1 << 31 {
                    return Err(Error("invalid macro defining crate"));
                }
                krate.0 | (1 << 31)
            }
            _ => return Err(Error("invalid macro context tag")),
        };
        Ok(Self {
            range,
            group: group | (wire ^ source),
            ctxt,
        })
    }
}
impl Encode for Tok {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        self.edition.encode(e)?;
        self.kind.encode(e)?;
        self.text.encode(e)?;
        self.joint.encode(e)?;
        self.origin.encode(e)
    }
}
impl Decode for Tok {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        Ok(Self {
            edition: Decode::decode(d)?,
            kind: Decode::decode(d)?,
            text: Decode::decode(d)?,
            joint: Decode::decode(d)?,
            origin: Decode::decode(d)?,
        })
    }
}
/// Whether a macro definition's tokens can include `token`: what the lexer
/// makes of source without errors, less trivia.
fn is_rule_token(token: &Tok) -> bool {
    let kind = token.kind;
    if kind.is_punct() {
        return kind.composite_parts().is_none()
            && token.text.as_str() == crate::macros::tt::punct_text(kind);
    }
    let token_kind = kind.is_keyword()
        || kind.is_literal()
        || matches!(kind, SyntaxKind::IDENT | SyntaxKind::LIFETIME_IDENT);
    token_kind && !token.text.as_str().is_empty()
}

/// Checks tokens from an artifact that this compiler did not stage.
fn check_lexemes(tokens: &[Tok]) -> Result<(), Error> {
    for token in tokens {
        let text = token.text.as_str();
        let lexed = flux_syntax::LexedStr::with_edition(text, token.edition);
        if !is_rule_token(token)
            || lexed.len() != 1
            || !lexed.errors().is_empty()
            || lexed.kind(0) != token.kind
        {
            return Err(Error("invalid exported macro tokens"));
        }
    }
    Ok(())
}

fn validate_rule_tokens(tokens: &[Tok]) -> Result<(), Error> {
    let mut delimiters = Vec::new();
    for token in tokens {
        let close = match token.kind {
            SyntaxKind::L_PAREN => Some(SyntaxKind::R_PAREN),
            SyntaxKind::L_BRACK => Some(SyntaxKind::R_BRACK),
            SyntaxKind::L_CURLY => Some(SyntaxKind::R_CURLY),
            _ => None,
        };
        if let Some(close) = close {
            if delimiters.len() >= super::MAX_NESTING_DEPTH as usize {
                return Err(Error("macro token nesting limit exceeded"));
            }
            delimiters.push(close);
        } else if crate::macros::tt::is_close(token.kind) && delimiters.pop() != Some(token.kind) {
            return Err(Error("invalid macro token delimiters"));
        }
    }
    if !delimiters.is_empty() {
        return Err(Error("unclosed macro token delimiters"));
    }
    Ok(())
}

impl Encode for MacroDef {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        self.name.encode(e)?;
        self.krate.encode(e)?;
        self.file.encode(e)?;
        self.name_range.encode(e)?;
        match &self.kind {
            MacroKind::Rules(rules) => {
                validate_rule_tokens(&rules.toks)?;
                0u8.encode(e)?;
                rules.edition.encode(e)?;
                rules.local_inner_macros.encode(e)?;
                rules.toks.encode(e)
            }
            MacroKind::ProcMacro(export) => {
                if export.name != self.name {
                    return Err(Error("inconsistent procedural macro export name"));
                }
                let descriptor = export
                    .expander
                    .flib_descriptor()
                    .ok_or(Error("procedural macro host has no persistent descriptor"))?;
                1u8.encode(e)?;
                export.name.encode(e)?;
                export.kind.encode(e)?;
                export.helpers.encode(e)?;
                descriptor.encode(e)
            }
            MacroKind::Builtin(builtin) if e.trusted_builtin_suite => {
                2u8.encode(e)?;
                let tag = BUILTINS
                    .iter()
                    .position(|value| value == builtin)
                    .ok_or(Error("unknown builtin macro"))?;
                (tag as u8).encode(e)
            }
            MacroKind::Builtin(_) => Err(Error(
                "builtin macro exports cannot be written as user metadata",
            )),
        }
    }
}
impl Decode for MacroDef {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        let name = Decode::decode(d)?;
        let krate = Decode::decode(d)?;
        let file = Decode::decode(d)?;
        let name_range = Decode::decode(d)?;
        let kind = match u8::decode(d)? {
            0 => {
                let edition = flux_syntax::Edition::decode(d)?;
                let local_inner_macros = bool::decode(d)?;
                let toks = Vec::<Tok>::decode(d)?;
                validate_rule_tokens(&toks)?;
                if !d.trusted_builtin_suite {
                    check_lexemes(&toks)?;
                }
                let (mut rules, errors) =
                    crate::macros::mbe::parse_rules(toks, name_range, edition);
                if !errors.is_empty() || rules.invalid {
                    return Err(Error("invalid exported macro tokens"));
                }
                rules.local_inner_macros = local_inner_macros;
                MacroKind::Rules(Arc::new(rules))
            }
            1 => {
                let export_name = Decode::decode(d)?;
                if export_name != name {
                    return Err(Error("inconsistent procedural macro export name"));
                }
                let kind = Decode::decode(d)?;
                let helpers = Decode::decode(d)?;
                let descriptor = Vec::<u8>::decode(d)?;
                let expander = d.resolve_proc_macro(&descriptor)?;
                MacroKind::ProcMacro(Arc::new(crate::ProcMacro {
                    name: export_name,
                    kind,
                    helpers,
                    expander,
                }))
            }
            2 if d.trusted_builtin_suite => {
                let tag = u8::decode(d)? as usize;
                MacroKind::Builtin(
                    *BUILTINS
                        .get(tag)
                        .ok_or(Error("invalid builtin macro tag"))?,
                )
            }
            _ => return Err(Error("unsupported macro export kind")),
        };
        Ok(Self {
            name,
            krate,
            file,
            name_range,
            group: crate::macros::fresh_group(),
            kind,
        })
    }
}
impl Encode for MacroScope {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        self.parent.encode(e)?;
        self.name.encode(e)?;
        self.def.ok_or(Error("unfinished macro scope"))?.encode(e)?;
        self.depth.encode(e)?;
        self.jump.encode(e)
    }
}
impl Decode for MacroScope {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        Ok(Self {
            parent: Decode::decode(d)?,
            name: Decode::decode(d)?,
            def: Some(Decode::decode(d)?),
            pending: false,
            depth: Decode::decode(d)?,
            jump: Decode::decode(d)?,
        })
    }
}

// Explicit wire tags, independent of the Rust enum representation.
macro_rules! syntax_kinds {
    ($($kind:ident = $tag:literal),* $(,)?) => {
        impl Encode for SyntaxKind {
            fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
                let tag: u16 = match self { $(Self::$kind => $tag,)* };
                tag.encode(e)
            }
        }
        impl Decode for SyntaxKind {
            fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
                match u16::decode(d)? {
                    $($tag => Ok(Self::$kind),)*
                    _ => Err(Error("invalid syntax kind tag")),
                }
            }
        }
        #[cfg(test)]
        const SYNTAX_KINDS: &[SyntaxKind] = &[$(SyntaxKind::$kind),*];
    };
}
syntax_kinds! {
    TOMBSTONE = 0,
    EOF = 1,
    SEMICOLON = 2,
    COMMA = 3,
    L_PAREN = 4,
    R_PAREN = 5,
    L_CURLY = 6,
    R_CURLY = 7,
    L_BRACK = 8,
    R_BRACK = 9,
    L_ANGLE = 10,
    R_ANGLE = 11,
    AT = 12,
    POUND = 13,
    TILDE = 14,
    QUESTION = 15,
    DOLLAR = 16,
    AMP = 17,
    PIPE = 18,
    PLUS = 19,
    STAR = 20,
    SLASH = 21,
    CARET = 22,
    PERCENT = 23,
    UNDERSCORE = 24,
    DOT = 25,
    COLON = 26,
    EQ = 27,
    BANG = 28,
    MINUS = 29,
    DOT2 = 30,
    DOT3 = 31,
    DOT2EQ = 32,
    COLON2 = 33,
    EQ2 = 34,
    FAT_ARROW = 35,
    NEQ = 36,
    THIN_ARROW = 37,
    LTEQ = 38,
    GTEQ = 39,
    AMP2 = 40,
    PIPE2 = 41,
    SHL = 42,
    SHR = 43,
    PLUSEQ = 44,
    MINUSEQ = 45,
    STAREQ = 46,
    SLASHEQ = 47,
    PERCENTEQ = 48,
    CARETEQ = 49,
    AMPEQ = 50,
    PIPEEQ = 51,
    SHLEQ = 52,
    SHREQ = 53,
    AS_KW = 54,
    ASYNC_KW = 55,
    AWAIT_KW = 56,
    BREAK_KW = 57,
    CONST_KW = 58,
    CONTINUE_KW = 59,
    CRATE_KW = 60,
    DYN_KW = 61,
    ELSE_KW = 62,
    ENUM_KW = 63,
    EXTERN_KW = 64,
    FALSE_KW = 65,
    FN_KW = 66,
    FOR_KW = 67,
    IF_KW = 68,
    IMPL_KW = 69,
    IN_KW = 70,
    LET_KW = 71,
    LOOP_KW = 72,
    MATCH_KW = 73,
    MOD_KW = 74,
    MOVE_KW = 75,
    MUT_KW = 76,
    PUB_KW = 77,
    REF_KW = 78,
    RETURN_KW = 79,
    SELF_KW = 80,
    SELF_TYPE_KW = 81,
    STATIC_KW = 82,
    STRUCT_KW = 83,
    SUPER_KW = 84,
    TRAIT_KW = 85,
    TRUE_KW = 86,
    TYPE_KW = 87,
    UNSAFE_KW = 88,
    USE_KW = 89,
    WHERE_KW = 90,
    WHILE_KW = 91,
    ABSTRACT_KW = 92,
    BECOME_KW = 93,
    BOX_KW = 94,
    DO_KW = 95,
    FINAL_KW = 96,
    GEN_KW = 97,
    MACRO_KW = 98,
    OVERRIDE_KW = 99,
    PRIV_KW = 100,
    TRY_KW = 101,
    TYPEOF_KW = 102,
    UNSIZED_KW = 103,
    VIRTUAL_KW = 104,
    YIELD_KW = 105,
    UNION_KW = 106,
    INT_NUMBER = 107,
    FLOAT_NUMBER = 108,
    CHAR = 109,
    BYTE = 110,
    STRING = 111,
    BYTE_STRING = 112,
    C_STRING = 113,
    IDENT = 114,
    LIFETIME_IDENT = 115,
    WHITESPACE = 116,
    COMMENT = 117,
    ERROR = 118,
    SOURCE_FILE = 119,
    ATTR = 120,
    META = 121,
    TOKEN_TREE = 122,
    MACRO_CALL = 123,
    VISIBILITY = 124,
    NAME = 125,
    NAME_REF = 126,
    LIFETIME = 127,
    FN = 128,
    STRUCT = 129,
    UNION = 130,
    ENUM = 131,
    IMPL = 132,
    TRAIT = 133,
    TYPE_ALIAS = 134,
    CONST = 135,
    STATIC = 136,
    MODULE = 137,
    USE = 138,
    EXTERN_CRATE = 139,
    EXTERN_BLOCK = 140,
    EXTERN_ITEM_LIST = 141,
    ABI = 142,
    ITEM_LIST = 143,
    ASSOC_ITEM_LIST = 144,
    USE_TREE = 145,
    USE_TREE_LIST = 146,
    RENAME = 147,
    PARAM_LIST = 148,
    PARAM = 149,
    SELF_PARAM = 150,
    RET_TYPE = 151,
    RECORD_FIELD_LIST = 152,
    RECORD_FIELD = 153,
    TUPLE_FIELD_LIST = 154,
    TUPLE_FIELD = 155,
    VARIANT_LIST = 156,
    VARIANT = 157,
    GENERIC_PARAM_LIST = 158,
    TYPE_PARAM = 159,
    LIFETIME_PARAM = 160,
    CONST_PARAM = 161,
    WHERE_CLAUSE = 162,
    WHERE_PRED = 163,
    TYPE_BOUND_LIST = 164,
    TYPE_BOUND = 165,
    USE_BOUND_GENERIC_ARGS = 166,
    PATH = 167,
    PATH_SEGMENT = 168,
    GENERIC_ARG_LIST = 169,
    TYPE_ARG = 170,
    LIFETIME_ARG = 171,
    CONST_ARG = 172,
    ASSOC_TYPE_ARG = 173,
    PARENTHESIZED_ARG_LIST = 174,
    PATH_TYPE = 175,
    REF_TYPE = 176,
    PTR_TYPE = 177,
    ARRAY_TYPE = 178,
    SLICE_TYPE = 179,
    TUPLE_TYPE = 180,
    PAREN_TYPE = 181,
    NEVER_TYPE = 182,
    INFER_TYPE = 183,
    FN_PTR_TYPE = 184,
    FOR_TYPE = 185,
    IMPL_TRAIT_TYPE = 186,
    DYN_TRAIT_TYPE = 187,
    MACRO_TYPE = 188,
    IDENT_PAT = 189,
    WILDCARD_PAT = 190,
    LITERAL_PAT = 191,
    RANGE_PAT = 192,
    PATH_PAT = 193,
    TUPLE_STRUCT_PAT = 194,
    RECORD_PAT = 195,
    RECORD_PAT_FIELD_LIST = 196,
    RECORD_PAT_FIELD = 197,
    TUPLE_PAT = 198,
    SLICE_PAT = 199,
    REF_PAT = 200,
    OR_PAT = 201,
    REST_PAT = 202,
    PAREN_PAT = 203,
    MACRO_PAT = 204,
    LITERAL = 205,
    PATH_EXPR = 206,
    TUPLE_EXPR = 207,
    PAREN_EXPR = 208,
    ARRAY_EXPR = 209,
    BLOCK_EXPR = 210,
    LABEL = 211,
    LOOP_EXPR = 212,
    WHILE_EXPR = 213,
    FOR_EXPR = 214,
    IF_EXPR = 215,
    LET_EXPR = 216,
    MATCH_EXPR = 217,
    MATCH_ARM_LIST = 218,
    MATCH_ARM = 219,
    MATCH_GUARD = 220,
    BREAK_EXPR = 221,
    CONTINUE_EXPR = 222,
    RETURN_EXPR = 223,
    CLOSURE_EXPR = 224,
    PREFIX_EXPR = 225,
    REF_EXPR = 226,
    BIN_EXPR = 227,
    CAST_EXPR = 228,
    RANGE_EXPR = 229,
    CALL_EXPR = 230,
    ARG_LIST = 231,
    METHOD_CALL_EXPR = 232,
    FIELD_EXPR = 233,
    INDEX_EXPR = 234,
    TRY_EXPR = 235,
    AWAIT_EXPR = 236,
    RECORD_EXPR = 237,
    RECORD_EXPR_FIELD_LIST = 238,
    RECORD_EXPR_FIELD = 239,
    UNDERSCORE_EXPR = 240,
    MACRO_EXPR = 241,
    LET_STMT = 242,
    LET_ELSE = 243,
    EXPR_STMT = 244,
    MACRO_ITEMS = 245,
    MACRO_STMTS = 246,
    MACRO_FRAGMENT = 247,
    SAFE_KW = 248,
    DEFAULT_KW = 249,
    BOX_PAT = 250,
    SHEBANG = 251,
    FRONTMATTER = 252,
}

impl Encode for crate::ProcMacroKind {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        let tag = match self {
            Self::Derive => 0u8,
            Self::Attribute => 1,
            Self::Function => 2,
        };
        tag.encode(e)
    }
}
impl Decode for crate::ProcMacroKind {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        match u8::decode(d)? {
            0 => Ok(Self::Derive),
            1 => Ok(Self::Attribute),
            2 => Ok(Self::Function),
            _ => Err(Error("invalid procedural macro kind")),
        }
    }
}

impl Encode for crate::ProcMacroToken {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        self.edition.encode(e)?;
        self.kind.encode(e)?;
        self.text.encode(e)?;
        self.joint.encode(e)?;
        self.origin.encode(e)
    }
}
impl Decode for crate::ProcMacroToken {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        Ok(Self {
            edition: Decode::decode(d)?,
            kind: Decode::decode(d)?,
            text: Decode::decode(d)?,
            joint: Decode::decode(d)?,
            origin: Decode::decode(d)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syntax_kinds_round_trip() {
        for (i, kind) in SYNTAX_KINDS.iter().enumerate() {
            assert!(!SYNTAX_KINDS[..i].contains(kind));
            let mut encoder = Encoder::new();
            kind.encode(&mut encoder).unwrap();
            let bytes = encoder.into_bytes();
            assert_eq!(SyntaxKind::decode(&mut Decoder::new(&bytes)), Ok(*kind));
        }
    }

    #[test]
    fn macro_tokens_are_source_tokens() {
        let token = |kind, text| Tok {
            edition: flux_syntax::Edition::E2024,
            kind,
            text: flux_intern::Symbol::intern(text),
            joint: false,
            origin: TokenOrigin {
                range: flux_syntax::TextRange::empty(0),
                group: 0,
                ctxt: 0,
            },
        };
        for (kind, text) in [
            (SyntaxKind::DOLLAR, "$"),
            (SyntaxKind::TRUE_KW, "true"),
            (SyntaxKind::IDENT, "r#fn"),
            (SyntaxKind::IDENT, "union"),
            (SyntaxKind::STRING, "\"a b\""),
            (SyntaxKind::LIFETIME_IDENT, "'a"),
            (SyntaxKind::UNDERSCORE, "_"),
        ] {
            assert!(check_lexemes(&[token(kind, text)]).is_ok(), "{text}");
        }
        for (kind, text) in [
            (SyntaxKind::EOF, "true"),
            (SyntaxKind::TOMBSTONE, "$"),
            (SyntaxKind::COMMENT, "/*vis*/"),
            (SyntaxKind::WHITESPACE, " "),
            (SyntaxKind::PATH_EXPR, "x"),
            (SyntaxKind::COLON2, "::"),
            (SyntaxKind::IDENT, ""),
            (SyntaxKind::IDENT, "a /* b"),
            (SyntaxKind::STRING, "\"a"),
            (SyntaxKind::PLUS, "-"),
            (SyntaxKind::IDENT, "123"),
            (SyntaxKind::TRUE_KW, "foo"),
            (SyntaxKind::STRING, "x"),
        ] {
            assert!(check_lexemes(&[token(kind, text)]).is_err(), "{text}");
        }
    }

    #[test]
    fn flat_macro_tokens_cannot_overflow_matcher_reconstruction() {
        let token = |kind| Tok {
            edition: flux_syntax::Edition::E2024,
            kind,
            text: flux_intern::Symbol::intern(""),
            joint: false,
            origin: TokenOrigin {
                range: flux_syntax::TextRange::empty(0),
                group: 0,
                ctxt: 0,
            },
        };
        let depth = super::super::MAX_NESTING_DEPTH as usize;
        let mut tokens = vec![token(SyntaxKind::L_PAREN); depth];
        tokens.extend(vec![token(SyntaxKind::R_PAREN); depth]);
        assert!(validate_rule_tokens(&tokens).is_ok());
        tokens.insert(0, token(SyntaxKind::L_PAREN));
        tokens.push(token(SyntaxKind::R_PAREN));
        assert!(validate_rule_tokens(&tokens).is_err());
    }
}
