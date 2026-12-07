//! Preprocessing tokens (GLSL ES 1.00.17 §3.3, phase 2).

use crate::source::SourceLoc;
use crate::symbol::Symbol;

/// The operators and punctuation of GLSL ES 1.00 (§5.1 and the grammar),
/// including the ones reserved for future use (`%`, `&`, `|`, `^`, `~`,
/// `<<`, `>>` and their assignment forms), which the parser rejects. `#`
/// is a token only so that one outside a directive can be reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Punct {
    LeftParen,
    RightParen,
    LeftBracket,
    RightBracket,
    LeftBrace,
    RightBrace,
    Dot,
    Comma,
    Semicolon,
    Colon,
    Question,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Less,
    Greater,
    LessEqual,
    GreaterEqual,
    EqualEqual,
    NotEqual,
    Bang,
    Tilde,
    Ampersand,
    Pipe,
    Caret,
    AndAnd,
    OrOr,
    XorXor,
    LeftShift,
    RightShift,
    Equal,
    PlusEqual,
    MinusEqual,
    StarEqual,
    SlashEqual,
    PercentEqual,
    LeftShiftEqual,
    RightShiftEqual,
    AndEqual,
    OrEqual,
    XorEqual,
    PlusPlus,
    MinusMinus,
    Hash,
}

// Checked when the crate compiles (Task 2 review): `ALL` holds
// `COUNT` punctuators, each at its own index, ending with the last
// variant, and `BY_LENGTH` holds as many.
const _: () = {
    assert!(Punct::ALL.len() == Punct::COUNT);
    assert!(Punct::BY_LENGTH.len() == Punct::COUNT);
    assert!(Punct::Hash as usize == Punct::COUNT - 1);
    let mut i = 0;
    while i < Punct::COUNT {
        assert!(Punct::ALL[i] as usize == i);
        i += 1;
    }
};

impl Punct {
    pub(crate) const COUNT: usize = 46;

    /// Every punctuator in declaration order: `ALL[p as usize] == p`.
    pub(crate) const ALL: &'static [Punct] = &[
        Punct::LeftParen,
        Punct::RightParen,
        Punct::LeftBracket,
        Punct::RightBracket,
        Punct::LeftBrace,
        Punct::RightBrace,
        Punct::Dot,
        Punct::Comma,
        Punct::Semicolon,
        Punct::Colon,
        Punct::Question,
        Punct::Plus,
        Punct::Minus,
        Punct::Star,
        Punct::Slash,
        Punct::Percent,
        Punct::Less,
        Punct::Greater,
        Punct::LessEqual,
        Punct::GreaterEqual,
        Punct::EqualEqual,
        Punct::NotEqual,
        Punct::Bang,
        Punct::Tilde,
        Punct::Ampersand,
        Punct::Pipe,
        Punct::Caret,
        Punct::AndAnd,
        Punct::OrOr,
        Punct::XorXor,
        Punct::LeftShift,
        Punct::RightShift,
        Punct::Equal,
        Punct::PlusEqual,
        Punct::MinusEqual,
        Punct::StarEqual,
        Punct::SlashEqual,
        Punct::PercentEqual,
        Punct::LeftShiftEqual,
        Punct::RightShiftEqual,
        Punct::AndEqual,
        Punct::OrEqual,
        Punct::XorEqual,
        Punct::PlusPlus,
        Punct::MinusMinus,
        Punct::Hash,
    ];

    /// Every punctuator, longest spellings first, for maximal munch.
    pub(crate) const BY_LENGTH: &'static [Punct] = &[
        Punct::LeftShiftEqual,
        Punct::RightShiftEqual,
        Punct::LessEqual,
        Punct::GreaterEqual,
        Punct::EqualEqual,
        Punct::NotEqual,
        Punct::AndAnd,
        Punct::OrOr,
        Punct::XorXor,
        Punct::LeftShift,
        Punct::RightShift,
        Punct::PlusEqual,
        Punct::MinusEqual,
        Punct::StarEqual,
        Punct::SlashEqual,
        Punct::PercentEqual,
        Punct::AndEqual,
        Punct::OrEqual,
        Punct::XorEqual,
        Punct::PlusPlus,
        Punct::MinusMinus,
        Punct::LeftParen,
        Punct::RightParen,
        Punct::LeftBracket,
        Punct::RightBracket,
        Punct::LeftBrace,
        Punct::RightBrace,
        Punct::Dot,
        Punct::Comma,
        Punct::Semicolon,
        Punct::Colon,
        Punct::Question,
        Punct::Plus,
        Punct::Minus,
        Punct::Star,
        Punct::Slash,
        Punct::Percent,
        Punct::Less,
        Punct::Greater,
        Punct::Bang,
        Punct::Tilde,
        Punct::Ampersand,
        Punct::Pipe,
        Punct::Caret,
        Punct::Equal,
        Punct::Hash,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Punct::LeftParen => "(",
            Punct::RightParen => ")",
            Punct::LeftBracket => "[",
            Punct::RightBracket => "]",
            Punct::LeftBrace => "{",
            Punct::RightBrace => "}",
            Punct::Dot => ".",
            Punct::Comma => ",",
            Punct::Semicolon => ";",
            Punct::Colon => ":",
            Punct::Question => "?",
            Punct::Plus => "+",
            Punct::Minus => "-",
            Punct::Star => "*",
            Punct::Slash => "/",
            Punct::Percent => "%",
            Punct::Less => "<",
            Punct::Greater => ">",
            Punct::LessEqual => "<=",
            Punct::GreaterEqual => ">=",
            Punct::EqualEqual => "==",
            Punct::NotEqual => "!=",
            Punct::Bang => "!",
            Punct::Tilde => "~",
            Punct::Ampersand => "&",
            Punct::Pipe => "|",
            Punct::Caret => "^",
            Punct::AndAnd => "&&",
            Punct::OrOr => "||",
            Punct::XorXor => "^^",
            Punct::LeftShift => "<<",
            Punct::RightShift => ">>",
            Punct::Equal => "=",
            Punct::PlusEqual => "+=",
            Punct::MinusEqual => "-=",
            Punct::StarEqual => "*=",
            Punct::SlashEqual => "/=",
            Punct::PercentEqual => "%=",
            Punct::LeftShiftEqual => "<<=",
            Punct::RightShiftEqual => ">>=",
            Punct::AndEqual => "&=",
            Punct::OrEqual => "|=",
            Punct::XorEqual => "^=",
            Punct::PlusPlus => "++",
            Punct::MinusMinus => "--",
            Punct::Hash => "#",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Identifier,
    /// A preprocessing number (C++ pp-number): a digit, or `.` and a digit,
    /// followed by letters, digits, `_`, `.` and `e+`/`e-`/`E+`/`E-`. The
    /// lexer that follows the preprocessor converts it to an integer or
    /// floating constant, and fails on spellings such as `1e` or `1xyz`
    /// (§3.3 phase 4; issue 10.15: "Follow c++ rules").
    Number,
    Punct(Punct),
    /// A character outside the GLSL ES character set (§3.1). The
    /// preprocessor reports it when it would reach the parser; a skipped
    /// group or an ignored `#pragma` may contain it.
    Invalid,
    /// The end of a line (preprocessing only; never in the output).
    Newline,
}

/// A preprocessing token. It is `Copy` and owns no heap memory: its
/// spelling is a [`Symbol`] in the compilation unit's
/// [`Symbols`](crate::symbol::Symbols) (plan ruling E6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    /// The spelling. For a punctuator it is [`Symbol::of_punct`].
    pub sym: Symbol,
    pub loc: SourceLoc,
    /// Whether white space (or a comment) precedes the token on its line.
    /// Macro redefinition compares it (C++ \[cpp.replace\]).
    pub leading_space: bool,
    /// Set on an identifier that named a macro while that macro was being
    /// replaced; it is never replaced again (C++ \[cpp.rescan\]).
    pub(crate) no_expand: bool,
}

// A token is four words at most: the token vectors of a hostile source
// stay a fixed multiple of its size.
const _: () = assert!(core::mem::size_of::<Token>() <= 16);

impl Token {
    pub fn is_punct(&self, p: Punct) -> bool {
        self.kind == TokenKind::Punct(p)
    }

    pub fn is_identifier(&self) -> bool {
        self.kind == TokenKind::Identifier
    }
}
