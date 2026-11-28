//! `#if`, `#elif` and `#line` expressions (GLSL ES 1.00.17 §3.4).
//!
//! The operands are integer constants (decimal, octal or hexadecimal, no
//! suffix); `defined` has already been replaced by `1` or `0` during macro
//! expansion. The operators and their precedence are §3.4's table. The
//! semantics are C++'s, except that an identifier left after expansion is
//! an error rather than 0, and the second operand of `&&` and `||` is
//! evaluated only when the first does not decide the result; an operand
//! that is not evaluated may hold undefined identifiers, and (by the same
//! reading) divide by zero, without error.
//!
//! Arithmetic is on 32-bit integers, the width of a GLSL `int` constant.
//! `+`, `-` and `*` wrap; division and remainder by zero and shift counts
//! outside 0..32 (undefined in C++) are errors. Nesting deeper than
//! [`MAX_EXPRESSION_DEPTH`] is an error, so a hostile expression cannot
//! exhaust the stack.

use alloc::format;
use alloc::string::String;

use super::token::{Punct, Token, TokenKind};
use crate::log::Quoted;
use crate::source::SourceLoc;
use crate::symbol::Symbols;

/// Parentheses and unary operators nested deeper than this are an error.
pub const MAX_EXPRESSION_DEPTH: usize = 64;

pub(crate) struct ExprError {
    pub(crate) loc: SourceLoc,
    pub(crate) message: String,
}

pub(crate) struct ExprParser<'t> {
    tokens: &'t [Token],
    symbols: &'t Symbols,
    pos: usize,
    depth: usize,
    /// Where an error at the end of the tokens is reported.
    end_loc: SourceLoc,
}

/// Parses an integer constant as GLSL ES 1.00 spells one (§4.1.3): decimal,
/// `0`-prefixed octal or `0x`-prefixed hexadecimal, no suffix. Values up to
/// 2^32 - 1 are accepted and taken modulo 2^32.
pub(crate) fn parse_integer(text: &str) -> Option<i32> {
    let (digits, radix) =
        if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
            (hex, 16)
        } else if text.len() > 1 && text.starts_with('0') {
            (&text[1..], 8)
        } else {
            (text, 10)
        };
    if digits.is_empty() {
        return None;
    }
    let value = u32::from_str_radix(digits, radix).ok()?;
    Some(value as i32)
}

#[derive(Clone, Copy)]
enum BinOp {
    OrOr,
    AndAnd,
    Or,
    Xor,
    And,
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    Shl,
    Shr,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl BinOp {
    fn of(p: Punct) -> Option<(BinOp, u8)> {
        Some(match p {
            Punct::OrOr => (BinOp::OrOr, 1),
            Punct::AndAnd => (BinOp::AndAnd, 2),
            Punct::Pipe => (BinOp::Or, 3),
            Punct::Caret => (BinOp::Xor, 4),
            Punct::Ampersand => (BinOp::And, 5),
            Punct::EqualEqual => (BinOp::Eq, 6),
            Punct::NotEqual => (BinOp::Ne, 6),
            Punct::Less => (BinOp::Lt, 7),
            Punct::Greater => (BinOp::Gt, 7),
            Punct::LessEqual => (BinOp::Le, 7),
            Punct::GreaterEqual => (BinOp::Ge, 7),
            Punct::LeftShift => (BinOp::Shl, 8),
            Punct::RightShift => (BinOp::Shr, 8),
            Punct::Plus => (BinOp::Add, 9),
            Punct::Minus => (BinOp::Sub, 9),
            Punct::Star => (BinOp::Mul, 10),
            Punct::Slash => (BinOp::Div, 10),
            Punct::Percent => (BinOp::Rem, 10),
            _ => return None,
        })
    }
}

impl<'t> ExprParser<'t> {
    pub(crate) fn new(tokens: &'t [Token], symbols: &'t Symbols, end_loc: SourceLoc) -> Self {
        Self {
            tokens,
            symbols,
            pos: 0,
            depth: 0,
            end_loc,
        }
    }

    pub(crate) fn at_end(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn peek(&self) -> Option<&'t Token> {
        self.tokens.get(self.pos)
    }

    fn error_here(&self, message: impl Into<String>) -> ExprError {
        ExprError {
            loc: self.peek().map_or(self.end_loc, |t| t.loc),
            message: message.into(),
        }
    }

    /// An error unless every token was consumed.
    pub(crate) fn expect_end(&self, what: &str) -> Result<(), ExprError> {
        match self.peek() {
            None => Ok(()),
            Some(t) => Err(self.error_here(format!(
                "unexpected '{}' after {what}",
                Quoted(&self.symbols[t.sym])
            ))),
        }
    }

    /// One complete expression, evaluated.
    pub(crate) fn expression(&mut self) -> Result<i32, ExprError> {
        self.binary(1, true)
    }

    fn binary(&mut self, min_prec: u8, eval: bool) -> Result<i32, ExprError> {
        let mut lhs = self.unary(eval)?;
        loop {
            let Some((op, prec)) = self.peek().and_then(|t| match t.kind {
                TokenKind::Punct(p) => BinOp::of(p),
                _ => None,
            }) else {
                return Ok(lhs);
            };
            if prec < min_prec {
                return Ok(lhs);
            }
            let op_token = &self.tokens[self.pos];
            self.pos += 1;
            let rhs_eval = match op {
                BinOp::AndAnd => eval && lhs != 0,
                BinOp::OrOr => eval && lhs == 0,
                _ => eval,
            };
            let rhs = self.binary(prec + 1, rhs_eval)?;
            lhs = apply(op, lhs, rhs, eval).map_err(|message| ExprError {
                loc: op_token.loc,
                message,
            })?;
        }
    }

    fn unary(&mut self, eval: bool) -> Result<i32, ExprError> {
        self.depth += 1;
        if self.depth > MAX_EXPRESSION_DEPTH {
            return Err(self.error_here(format!(
                "preprocessor expression nested deeper than {MAX_EXPRESSION_DEPTH}"
            )));
        }
        let result = self.unary_inner(eval);
        self.depth -= 1;
        result
    }

    fn unary_inner(&mut self, eval: bool) -> Result<i32, ExprError> {
        let Some(t) = self.peek() else {
            return Err(self.error_here("expected an expression"));
        };
        match t.kind {
            TokenKind::Punct(Punct::Plus) => {
                self.pos += 1;
                self.unary(eval)
            }
            TokenKind::Punct(Punct::Minus) => {
                self.pos += 1;
                Ok(self.unary(eval)?.wrapping_neg())
            }
            TokenKind::Punct(Punct::Tilde) => {
                self.pos += 1;
                Ok(!self.unary(eval)?)
            }
            TokenKind::Punct(Punct::Bang) => {
                self.pos += 1;
                Ok(i32::from(self.unary(eval)? == 0))
            }
            TokenKind::Punct(Punct::LeftParen) => {
                self.pos += 1;
                let v = self.binary(1, eval)?;
                match self.peek() {
                    Some(t) if t.is_punct(Punct::RightParen) => {
                        self.pos += 1;
                        Ok(v)
                    }
                    _ => Err(self.error_here("expected ')' in preprocessor expression")),
                }
            }
            TokenKind::Number => match parse_integer(&self.symbols[t.sym]) {
                Some(v) => {
                    self.pos += 1;
                    Ok(v)
                }
                None => Err(self.error_here(format!(
                    "'{}' is not an integer constant; preprocessor expressions are integer only",
                    Quoted(&self.symbols[t.sym])
                ))),
            },
            TokenKind::Identifier if !eval => {
                self.pos += 1;
                Ok(0)
            }
            TokenKind::Identifier => Err(self.error_here(format!(
                "undefined identifier '{}' in preprocessor expression",
                Quoted(&self.symbols[t.sym])
            ))),
            _ => Err(self.error_here(format!(
                "unexpected '{}' in preprocessor expression",
                Quoted(&self.symbols[t.sym])
            ))),
        }
    }
}

fn apply(op: BinOp, a: i32, b: i32, eval: bool) -> Result<i32, String> {
    Ok(match op {
        BinOp::OrOr => i32::from(a != 0 || b != 0),
        BinOp::AndAnd => i32::from(a != 0 && b != 0),
        BinOp::Or => a | b,
        BinOp::Xor => a ^ b,
        BinOp::And => a & b,
        BinOp::Eq => i32::from(a == b),
        BinOp::Ne => i32::from(a != b),
        BinOp::Lt => i32::from(a < b),
        BinOp::Gt => i32::from(a > b),
        BinOp::Le => i32::from(a <= b),
        BinOp::Ge => i32::from(a >= b),
        BinOp::Add => a.wrapping_add(b),
        BinOp::Sub => a.wrapping_sub(b),
        BinOp::Mul => a.wrapping_mul(b),
        BinOp::Div | BinOp::Rem if !eval => 0,
        BinOp::Div | BinOp::Rem if b == 0 => {
            return Err("division by zero in preprocessor expression".into());
        }
        BinOp::Div => a.wrapping_div(b),
        BinOp::Rem => a.wrapping_rem(b),
        BinOp::Shl | BinOp::Shr if !eval => 0,
        BinOp::Shl | BinOp::Shr if !(0..32).contains(&b) => {
            return Err(format!(
                "shift count {b} is out of range in preprocessor expression"
            ));
        }
        BinOp::Shl => ((a as u32) << b) as i32,
        BinOp::Shr => a >> b,
    })
}
