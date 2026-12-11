//! Preprocessing tokens to the grammar's tokens (GLSL ES 1.00.17 §3.3
//! phase 4, §3.6–§3.8, §4.1.3, §4.1.4, and the same rules of GLSL ES
//! 3.00.6).
//!
//! The parser reads the preprocessor's tokens directly and asks this
//! module what each one is ([`classify`]); no second token vector is
//! built. A keyword is recognized by its symbol alone: [`Symbols::new`]
//! interns [`WORDS`] at fixed indices.
//!
//! The two languages differ in their words: GLSL ES 3.00 turns some 1.00
//! reserved words into keywords (`switch`, `flat`, `sampler3D`, ...),
//! reserves two 1.00 keywords (`attribute`, `varying`), and adds keywords
//! and reserved words 1.00 does not know, which are ordinary identifiers
//! there. [`WORDS`] gives each word's meaning in both, so the keyword sets
//! are exactly those of the two specifications (1.00.17 §3.7, and the
//! keyword section of 3.00.6).
//!
//! [`check`] reports the lexical errors of a whole token stream before
//! parsing starts: reserved keywords, identifiers containing `__`, and
//! pp-numbers that are not constants of the unit's version.

use alloc::format;

use crate::Version;
use crate::log::{Diagnostics, Quoted};
use crate::pp::token::{Punct, Token, TokenKind};
use crate::symbol::{KEYWORD_BASE, Symbols};

/// The keywords of GLSL ES 1.00 (§3.7) and 3.00.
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
    /// where the extension is enabled, so it is not in [`WORDS`]; the
    /// parser recognizes its identifier then (`parse::parse_with`).
    SamplerExternalOes,
    // GLSL ES 3.00 only.
    Layout,
    Centroid,
    Flat,
    Smooth,
    Switch,
    Case,
    Default,
    Uint,
    UVec2,
    UVec3,
    UVec4,
    Mat2x2,
    Mat2x3,
    Mat2x4,
    Mat3x2,
    Mat3x3,
    Mat3x4,
    Mat4x2,
    Mat4x3,
    Mat4x4,
    Sampler3D,
    Sampler2DShadow,
    SamplerCubeShadow,
    Sampler2DArray,
    Sampler2DArrayShadow,
    ISampler2D,
    ISampler3D,
    ISamplerCube,
    ISampler2DArray,
    USampler2D,
    USampler3D,
    USamplerCube,
    USampler2DArray,
}

/// What a word is in one language version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Word {
    Keyword(Keyword),
    /// Reserved for future use: using it is an error.
    Reserved,
    /// Not a keyword in this version.
    Identifier,
}

use Keyword as K;
use Word::{Identifier as I, Keyword as Kw, Reserved as R};

/// Every word that is a keyword or reserved in either version, in symbol
/// order, with its meaning in GLSL ES 1.00 and in 3.00.
pub(crate) const WORDS: &[(&str, Word, Word)] = &[
    // Keywords of both.
    ("const", Kw(K::Const), Kw(K::Const)),
    ("uniform", Kw(K::Uniform), Kw(K::Uniform)),
    ("break", Kw(K::Break), Kw(K::Break)),
    ("continue", Kw(K::Continue), Kw(K::Continue)),
    ("do", Kw(K::Do), Kw(K::Do)),
    ("for", Kw(K::For), Kw(K::For)),
    ("while", Kw(K::While), Kw(K::While)),
    ("if", Kw(K::If), Kw(K::If)),
    ("else", Kw(K::Else), Kw(K::Else)),
    ("in", Kw(K::In), Kw(K::In)),
    ("out", Kw(K::Out), Kw(K::Out)),
    ("inout", Kw(K::InOut), Kw(K::InOut)),
    ("float", Kw(K::Float), Kw(K::Float)),
    ("int", Kw(K::Int), Kw(K::Int)),
    ("void", Kw(K::Void), Kw(K::Void)),
    ("bool", Kw(K::Bool), Kw(K::Bool)),
    ("true", Kw(K::True), Kw(K::True)),
    ("false", Kw(K::False), Kw(K::False)),
    ("lowp", Kw(K::Lowp), Kw(K::Lowp)),
    ("mediump", Kw(K::Mediump), Kw(K::Mediump)),
    ("highp", Kw(K::Highp), Kw(K::Highp)),
    ("precision", Kw(K::Precision), Kw(K::Precision)),
    ("invariant", Kw(K::Invariant), Kw(K::Invariant)),
    ("discard", Kw(K::Discard), Kw(K::Discard)),
    ("return", Kw(K::Return), Kw(K::Return)),
    ("mat2", Kw(K::Mat2), Kw(K::Mat2)),
    ("mat3", Kw(K::Mat3), Kw(K::Mat3)),
    ("mat4", Kw(K::Mat4), Kw(K::Mat4)),
    ("vec2", Kw(K::Vec2), Kw(K::Vec2)),
    ("vec3", Kw(K::Vec3), Kw(K::Vec3)),
    ("vec4", Kw(K::Vec4), Kw(K::Vec4)),
    ("ivec2", Kw(K::IVec2), Kw(K::IVec2)),
    ("ivec3", Kw(K::IVec3), Kw(K::IVec3)),
    ("ivec4", Kw(K::IVec4), Kw(K::IVec4)),
    ("bvec2", Kw(K::BVec2), Kw(K::BVec2)),
    ("bvec3", Kw(K::BVec3), Kw(K::BVec3)),
    ("bvec4", Kw(K::BVec4), Kw(K::BVec4)),
    ("sampler2D", Kw(K::Sampler2D), Kw(K::Sampler2D)),
    ("samplerCube", Kw(K::SamplerCube), Kw(K::SamplerCube)),
    ("struct", Kw(K::Struct), Kw(K::Struct)),
    // 1.00 keywords that 3.00 reserves.
    ("attribute", Kw(K::Attribute), R),
    ("varying", Kw(K::Varying), R),
    // 1.00 reserved words that 3.00 makes keywords.
    ("switch", R, Kw(K::Switch)),
    ("default", R, Kw(K::Default)),
    ("flat", R, Kw(K::Flat)),
    ("sampler3D", R, Kw(K::Sampler3D)),
    ("sampler2DShadow", R, Kw(K::Sampler2DShadow)),
    // 3.00 keywords that 1.00 does not know.
    ("layout", I, Kw(K::Layout)),
    ("centroid", I, Kw(K::Centroid)),
    ("smooth", I, Kw(K::Smooth)),
    ("case", I, Kw(K::Case)),
    ("uint", I, Kw(K::Uint)),
    ("uvec2", I, Kw(K::UVec2)),
    ("uvec3", I, Kw(K::UVec3)),
    ("uvec4", I, Kw(K::UVec4)),
    ("mat2x2", I, Kw(K::Mat2x2)),
    ("mat2x3", I, Kw(K::Mat2x3)),
    ("mat2x4", I, Kw(K::Mat2x4)),
    ("mat3x2", I, Kw(K::Mat3x2)),
    ("mat3x3", I, Kw(K::Mat3x3)),
    ("mat3x4", I, Kw(K::Mat3x4)),
    ("mat4x2", I, Kw(K::Mat4x2)),
    ("mat4x3", I, Kw(K::Mat4x3)),
    ("mat4x4", I, Kw(K::Mat4x4)),
    ("samplerCubeShadow", I, Kw(K::SamplerCubeShadow)),
    ("sampler2DArray", I, Kw(K::Sampler2DArray)),
    ("sampler2DArrayShadow", I, Kw(K::Sampler2DArrayShadow)),
    ("isampler2D", I, Kw(K::ISampler2D)),
    ("isampler3D", I, Kw(K::ISampler3D)),
    ("isamplerCube", I, Kw(K::ISamplerCube)),
    ("isampler2DArray", I, Kw(K::ISampler2DArray)),
    ("usampler2D", I, Kw(K::USampler2D)),
    ("usampler3D", I, Kw(K::USampler3D)),
    ("usamplerCube", I, Kw(K::USamplerCube)),
    ("usampler2DArray", I, Kw(K::USampler2DArray)),
    // Reserved in both.
    ("asm", R, R),
    ("class", R, R),
    ("union", R, R),
    ("enum", R, R),
    ("typedef", R, R),
    ("template", R, R),
    ("this", R, R),
    ("goto", R, R),
    ("inline", R, R),
    ("noinline", R, R),
    ("volatile", R, R),
    ("public", R, R),
    ("static", R, R),
    ("extern", R, R),
    ("external", R, R),
    ("interface", R, R),
    ("long", R, R),
    ("short", R, R),
    ("double", R, R),
    ("half", R, R),
    ("fixed", R, R),
    ("unsigned", R, R),
    ("superp", R, R),
    ("input", R, R),
    ("output", R, R),
    ("hvec2", R, R),
    ("hvec3", R, R),
    ("hvec4", R, R),
    ("dvec2", R, R),
    ("dvec3", R, R),
    ("dvec4", R, R),
    ("fvec2", R, R),
    ("fvec3", R, R),
    ("fvec4", R, R),
    ("sampler1D", R, R),
    ("sampler1DShadow", R, R),
    ("sampler2DRect", R, R),
    ("sampler3DRect", R, R),
    ("sampler2DRectShadow", R, R),
    ("sizeof", R, R),
    ("cast", R, R),
    ("namespace", R, R),
    ("using", R, R),
    // Reserved in 1.00 only.
    ("packed", R, I),
    // Reserved in 3.00 only.
    ("coherent", I, R),
    ("restrict", I, R),
    ("readonly", I, R),
    ("writeonly", I, R),
    ("resource", I, R),
    ("atomic_uint", I, R),
    ("noperspective", I, R),
    ("patch", I, R),
    ("sample", I, R),
    ("subroutine", I, R),
    ("common", I, R),
    ("partition", I, R),
    ("active", I, R),
    ("filter", I, R),
    ("image1D", I, R),
    ("image2D", I, R),
    ("image3D", I, R),
    ("imageCube", I, R),
    ("iimage1D", I, R),
    ("iimage2D", I, R),
    ("iimage3D", I, R),
    ("iimageCube", I, R),
    ("uimage1D", I, R),
    ("uimage2D", I, R),
    ("uimage3D", I, R),
    ("uimageCube", I, R),
    ("image1DArray", I, R),
    ("image2DArray", I, R),
    ("iimage1DArray", I, R),
    ("iimage2DArray", I, R),
    ("uimage1DArray", I, R),
    ("uimage2DArray", I, R),
    ("imageBuffer", I, R),
    ("iimageBuffer", I, R),
    ("uimageBuffer", I, R),
    ("sampler1DArray", I, R),
    ("sampler1DArrayShadow", I, R),
    ("isampler1D", I, R),
    ("isampler1DArray", I, R),
    ("usampler1D", I, R),
    ("usampler1DArray", I, R),
    ("isampler2DRect", I, R),
    ("usampler2DRect", I, R),
    ("samplerBuffer", I, R),
    ("isamplerBuffer", I, R),
    ("usamplerBuffer", I, R),
    ("sampler2DMS", I, R),
    ("isampler2DMS", I, R),
    ("usampler2DMS", I, R),
    ("sampler2DMSArray", I, R),
    ("isampler2DMSArray", I, R),
    ("usampler2DMSArray", I, R),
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

pub fn classify(t: &Token, version: Version) -> Lexeme {
    match t.kind {
        TokenKind::Identifier => {
            let i = t.sym.index().wrapping_sub(KEYWORD_BASE as usize);
            let word = match WORDS.get(i) {
                Some((_, w, _)) if version == Version::V100 => *w,
                Some((_, _, w)) => *w,
                None => Word::Identifier,
            };
            match word {
                Word::Keyword(k) => Lexeme::Keyword(k),
                Word::Reserved => Lexeme::Reserved,
                Word::Identifier => Lexeme::Identifier,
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
    /// GLSL ES 3.00: an integer constant with a `u` or `U` suffix.
    Uint(u32),
    Float(f32),
}

/// The value of a pp-number, or why it is not a constant of `version`.
/// GLSL ES 3.00 adds the `u`/`U` suffix of unsigned integer constants
/// (§4.1.3) and the `f`/`F` suffix of floating-point ones (§4.1.4).
pub fn number(text: &str, version: Version) -> Result<Literal, &'static str> {
    if version >= Version::V300 {
        if let Some(int) = text.strip_suffix(['u', 'U']) {
            return match number(int, Version::V100) {
                Ok(Literal::Int(v)) => Ok(Literal::Uint(v)),
                Ok(_) => Err("invalid unsigned integer constant"),
                Err(why) => Err(why),
            };
        }
        if let Some(float) = text.strip_suffix(['f', 'F'])
            && !float.starts_with("0x")
            && !float.starts_with("0X")
            && is_floating_constant(float.as_bytes())
        {
            return float
                .parse::<f32>()
                .map(Literal::Float)
                .map_err(|_| "invalid floating-point constant");
        }
    }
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
    Err(match version {
        Version::V100 => {
            "not a valid integer or floating-point constant (GLSL ES 1.00 constants have no suffix)"
        }
        Version::V300 => "not a valid integer or floating-point constant",
    })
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
pub fn check(tokens: &[Token], symbols: &Symbols, version: Version, diags: &mut Diagnostics) -> bool {
    let before = diags.error_count();
    for t in tokens {
        if diags.full() {
            break;
        }
        let text = &symbols[t.sym];
        match classify(t, version) {
            Lexeme::Reserved => diags.error(
                t.loc,
                match version {
                    Version::V100 => format!("'{text}' is a keyword reserved for future use (§3.7)"),
                    Version::V300 => format!("'{text}' is a keyword reserved for future use"),
                },
            ),
            Lexeme::Identifier if text.contains("__") => diags.error(
                t.loc,
                format!(
                    "identifier '{}' is reserved: identifiers containing '__' are reserved (§3.7)",
                    Quoted(text)
                ),
            ),
            Lexeme::Number => {
                if let Err(why) = number(text, version) {
                    diags.error(t.loc, format!("'{}': {why}", Quoted(text)));
                }
            }
            _ => {}
        }
    }
    diags.error_count() == before
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pp::token::TokenKind;
    use crate::source::SourceLoc;

    fn classify_word(word: &str, version: Version) -> Lexeme {
        let mut symbols = Symbols::new();
        let t = Token {
            kind: TokenKind::Identifier,
            sym: symbols.intern(word),
            loc: SourceLoc::default(),
            leading_space: false,
            no_expand: false,
        };
        classify(&t, version)
    }

    #[test]
    fn words_differ_by_version() {
        use Version::{V100, V300};
        for (word, v100, v300) in [
            ("attribute", Lexeme::Keyword(Keyword::Attribute), Lexeme::Reserved),
            ("varying", Lexeme::Keyword(Keyword::Varying), Lexeme::Reserved),
            ("switch", Lexeme::Reserved, Lexeme::Keyword(Keyword::Switch)),
            ("flat", Lexeme::Reserved, Lexeme::Keyword(Keyword::Flat)),
            ("sampler3D", Lexeme::Reserved, Lexeme::Keyword(Keyword::Sampler3D)),
            ("case", Lexeme::Identifier, Lexeme::Keyword(Keyword::Case)),
            ("uint", Lexeme::Identifier, Lexeme::Keyword(Keyword::Uint)),
            ("mat3x2", Lexeme::Identifier, Lexeme::Keyword(Keyword::Mat3x2)),
            ("usampler2DArray", Lexeme::Identifier, Lexeme::Keyword(Keyword::USampler2DArray)),
            ("packed", Lexeme::Reserved, Lexeme::Identifier),
            ("patch", Lexeme::Identifier, Lexeme::Reserved),
            ("image2D", Lexeme::Identifier, Lexeme::Reserved),
            ("goto", Lexeme::Reserved, Lexeme::Reserved),
            ("float", Lexeme::Keyword(Keyword::Float), Lexeme::Keyword(Keyword::Float)),
            ("std140", Lexeme::Identifier, Lexeme::Identifier),
        ] {
            assert_eq!(classify_word(word, V100), v100, "{word} in 1.00");
            assert_eq!(classify_word(word, V300), v300, "{word} in 3.00");
        }
    }

    #[test]
    fn words_are_distinct() {
        let mut seen = alloc::collections::BTreeSet::new();
        for (w, _, _) in WORDS {
            assert!(seen.insert(*w), "{w} twice");
        }
    }

    #[test]
    fn constant_suffixes_are_3_00_only() {
        use Version::{V100, V300};
        assert_eq!(number("7u", V300), Ok(Literal::Uint(7)));
        assert_eq!(number("0xFFFFFFFFU", V300), Ok(Literal::Uint(u32::MAX)));
        assert_eq!(number("010u", V300), Ok(Literal::Uint(8)));
        assert_eq!(number("1.5f", V300), Ok(Literal::Float(1.5)));
        assert_eq!(number("2e3F", V300), Ok(Literal::Float(2000.0)));
        assert_eq!(number("7", V300), Ok(Literal::Int(7)));
        for bad in ["1f", "1ul", "1l", "1.0u", "0x1f.0", "09U", "0X1h7u", "1uu", "1.0ff"] {
            assert!(number(bad, V300).is_err(), "{bad}");
        }
        for bad in ["7u", "1.5f"] {
            assert!(number(bad, V100).is_err(), "{bad} in 1.00");
        }
        // 0x1f is a hexadecimal integer, not 0x1 with a float suffix.
        assert_eq!(number("0x1f", V300), Ok(Literal::Int(31)));
    }
}
