//! Preprocessing tokens to the grammar's tokens (GLSL ES 1.00.17 §3.3
//! phase 4, §3.6–§3.8, §4.1.3, §4.1.4).
//!
//! The parser reads the preprocessor's tokens directly and asks this
//! module what each one is ([`classify`]); no second token vector is
//! built. A keyword is recognized by its symbol alone: [`Symbols::new`]
//! interns [`KEYWORDS`] and then [`RESERVED`] at fixed indices.
//!
//! The keyword set is exactly §3.7's. Words that are keywords only in
//! later GLSL or GLSL ES versions (`layout`, `centroid`, `smooth`, `uint`,
//! `sample`, `buffer`, `shared`, `patch`, ...) are ordinary identifiers.
//!
//! [`check`] reports the lexical errors of a whole token stream before
//! parsing starts: reserved keywords, identifiers containing `__`, and
//! pp-numbers that are not GLSL ES 1.00 constants.

use alloc::format;

use crate::log::{Diagnostics, Quoted};
use crate::pp::token::{Punct, Token, TokenKind};
use crate::symbol::{KEYWORD_BASE, Symbols};

/// The keywords of §3.7.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keyword {
    Attribute,
    Const,
    Uniform,
    Varying,
    Break,
    Continue,
    Do,
    For,
    While,
    If,
    Else,
    In,
    Out,
    InOut,
    Float,
    Int,
    Void,
    Bool,
    True,
    False,
    Lowp,
    Mediump,
    Highp,
    Precision,
    Invariant,
    Discard,
    Return,
    Mat2,
    Mat3,
    Mat4,
    Vec2,
    Vec3,
    Vec4,
    IVec2,
    IVec3,
    IVec4,
    BVec2,
    BVec3,
    BVec4,
    Sampler2D,
    SamplerCube,
    Struct,
    /// `samplerExternalOES` (GL_OES_EGL_image_external): a keyword only
    /// where the extension is enabled, so it is not in [`KEYWORDS`]; the
    /// parser recognizes its identifier then (`parse::parse_with`).
    SamplerExternalOes,
}

/// §3.7's keywords with their spellings, in symbol order.
pub(crate) const KEYWORDS: &[(&str, Keyword)] = &[
    ("attribute", Keyword::Attribute),
    ("const", Keyword::Const),
    ("uniform", Keyword::Uniform),
    ("varying", Keyword::Varying),
    ("break", Keyword::Break),
    ("continue", Keyword::Continue),
    ("do", Keyword::Do),
    ("for", Keyword::For),
    ("while", Keyword::While),
    ("if", Keyword::If),
    ("else", Keyword::Else),
    ("in", Keyword::In),
    ("out", Keyword::Out),
    ("inout", Keyword::InOut),
    ("float", Keyword::Float),
    ("int", Keyword::Int),
    ("void", Keyword::Void),
    ("bool", Keyword::Bool),
    ("true", Keyword::True),
    ("false", Keyword::False),
    ("lowp", Keyword::Lowp),
    ("mediump", Keyword::Mediump),
    ("highp", Keyword::Highp),
    ("precision", Keyword::Precision),
    ("invariant", Keyword::Invariant),
    ("discard", Keyword::Discard),
    ("return", Keyword::Return),
    ("mat2", Keyword::Mat2),
    ("mat3", Keyword::Mat3),
    ("mat4", Keyword::Mat4),
    ("vec2", Keyword::Vec2),
    ("vec3", Keyword::Vec3),
    ("vec4", Keyword::Vec4),
    ("ivec2", Keyword::IVec2),
    ("ivec3", Keyword::IVec3),
    ("ivec4", Keyword::IVec4),
    ("bvec2", Keyword::BVec2),
    ("bvec3", Keyword::BVec3),
    ("bvec4", Keyword::BVec4),
    ("sampler2D", Keyword::Sampler2D),
    ("samplerCube", Keyword::SamplerCube),
    ("struct", Keyword::Struct),
];

/// §3.7: "keywords reserved for future use. Using them will result in an
/// error."
pub(crate) const RESERVED: &[&str] = &[
    "asm",
    "class",
    "union",
    "enum",
    "typedef",
    "template",
    "this",
    "packed",
    "goto",
    "switch",
    "default",
    "inline",
    "noinline",
    "volatile",
    "public",
    "static",
    "extern",
    "external",
    "interface",
    "flat",
    "long",
    "short",
    "double",
    "half",
    "fixed",
    "unsigned",
    "superp",
    "input",
    "output",
    "hvec2",
    "hvec3",
    "hvec4",
    "dvec2",
    "dvec3",
    "dvec4",
    "fvec2",
    "fvec3",
    "fvec4",
    "sampler1D",
    "sampler3D",
    "sampler1DShadow",
    "sampler2DShadow",
    "sampler2DRect",
    "sampler3DRect",
    "sampler2DRectShadow",
    "sizeof",
    "cast",
    "namespace",
    "using",
];

/// What a token is to the grammar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lexeme {
    Keyword(Keyword),
    /// A keyword reserved for future use; [`check`] has reported it.
    Reserved,
    Identifier,
    /// A pp-number; [`number`] gives its value.
    Number,
    Punct(Punct),
    /// A character outside the character set or a stray new-line (the
    /// preprocessor never passes these on).
    Other,
}

pub fn classify(t: &Token) -> Lexeme {
    match t.kind {
        TokenKind::Identifier => {
            let i = t.sym.index().wrapping_sub(KEYWORD_BASE as usize);
            if i < KEYWORDS.len() {
                Lexeme::Keyword(KEYWORDS[i].1)
            } else if i < KEYWORDS.len() + RESERVED.len() {
                Lexeme::Reserved
            } else {
                Lexeme::Identifier
            }
        }
        TokenKind::Number => Lexeme::Number,
        TokenKind::Punct(p) => Lexeme::Punct(p),
        TokenKind::Invalid | TokenKind::Newline => Lexeme::Other,
    }
}

/// A constant's value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Literal {
    Int(u32),
    Float(f32),
}

/// The value of a pp-number, or why it is not a GLSL ES 1.00 constant.
pub fn number(text: &str) -> Result<Literal, &'static str> {
    let bytes = text.as_bytes();
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid hexadecimal integer constant");
        }
        return u32::from_str_radix(hex, 16)
            .map(Literal::Int)
            .map_err(|_| "integer constant does not fit in 32 bits");
    }
    if bytes.iter().all(u8::is_ascii_digit) {
        // §4.1.3: a leading 0 makes the constant octal.
        let (digits, radix) = if bytes.len() > 1 && bytes[0] == b'0' {
            if !bytes.iter().all(|b| (b'0'..=b'7').contains(b)) {
                return Err("invalid digit in octal integer constant");
            }
            (&text[1..], 8)
        } else {
            (text, 10)
        };
        return u32::from_str_radix(digits, radix)
            .map(Literal::Int)
            .map_err(|_| "integer constant does not fit in 32 bits");
    }
    if is_floating_constant(bytes) {
        // The syntax is checked; Rust's parser rounds to nearest.
        return text
            .parse::<f32>()
            .map(Literal::Float)
            .map_err(|_| "invalid floating-point constant");
    }
    Err("not a valid integer or floating-point constant (GLSL ES 1.00 constants have no suffix)")
}

/// §4.1.4: `digits . digits? exponent?`, `. digits exponent?` or
/// `digits exponent`, where `exponent` is `e`/`E`, an optional sign and
/// digits.
fn is_floating_constant(b: &[u8]) -> bool {
    let digits = |i: &mut usize| {
        let start = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - start
    };
    let mut i = 0;
    let whole = digits(&mut i);
    let mut point = false;
    let mut fraction = 0;
    if i < b.len() && b[i] == b'.' {
        point = true;
        i += 1;
        fraction = digits(&mut i);
    }
    if whole + fraction == 0 {
        return false;
    }
    let mut exponent = false;
    if i < b.len() && matches!(b[i], b'e' | b'E') {
        i += 1;
        if i < b.len() && matches!(b[i], b'+' | b'-') {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return false;
        }
        exponent = true;
    }
    i == b.len() && (point || exponent)
}

/// Reports every lexical error in `tokens`; true when there was none.
pub fn check(tokens: &[Token], symbols: &Symbols, diags: &mut Diagnostics) -> bool {
    let before = diags.error_count();
    for t in tokens {
        if diags.full() {
            break;
        }
        let text = &symbols[t.sym];
        match classify(t) {
            Lexeme::Reserved => diags.error(
                t.loc,
                format!("'{text}' is a keyword reserved for future use (§3.7)"),
            ),
            Lexeme::Identifier if text.contains("__") => diags.error(
                t.loc,
                format!(
                    "identifier '{}' is reserved: identifiers containing '__' are reserved (§3.7)",
                    Quoted(text)
                ),
            ),
            Lexeme::Number => {
                if let Err(why) = number(text) {
                    diags.error(t.loc, format!("'{}': {why}", Quoted(text)));
                }
            }
            _ => {}
        }
    }
    diags.error_count() == before
}
