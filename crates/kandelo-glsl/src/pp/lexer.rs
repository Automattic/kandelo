//! Source text to preprocessing tokens (GLSL ES 1.00.17 §3.3 phase 2).
//!
//! Comments become white space (§3.5), keeping their new-lines for line
//! counting; a comment spanning lines does not end a directive, which is
//! C++ behavior and what dEQP's `predefined_macros.line_2` and
//! `comments.multiline_comment_define` expect. Every other new-line is a
//! [`TokenKind::Newline`] token, which ends a directive. GLSL ES 1.00 has
//! no line continuation (§3.1): `\` is an ordinary character outside the
//! set. GLSL ES 3.00's continuations never reach this lexer: the reader
//! removes them (`crate::source`).

use alloc::string::String;

use super::token::{Punct, Token, TokenKind};
use crate::log::Diagnostics;
use crate::source::SourceReader;
use crate::symbol::{NEWLINE, Symbol, Symbols};

pub(crate) struct Lexer<'a> {
    reader: SourceReader<'a>,
    /// White space or a comment came before the next token on its line.
    space: bool,
    done: bool,
    /// The spelling being read; reused, so a token costs no allocation of
    /// its own (its text is interned).
    scratch: String,
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_ident_continue(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

impl<'a> Lexer<'a> {
    pub(crate) fn new(sources: &'a [&'a str]) -> Self {
        Self {
            reader: SourceReader::new(sources),
            space: false,
            done: false,
            scratch: String::new(),
        }
    }

    pub(crate) fn reader_mut(&mut self) -> &mut SourceReader<'a> {
        &mut self.reader
    }

    /// The next token, or `None` at the end of input (or after an
    /// unterminated comment, which is reported).
    pub(crate) fn next(&mut self, symbols: &mut Symbols, diags: &mut Diagnostics) -> Option<Token> {
        if self.done {
            return None;
        }
        loop {
            let Some(c) = self.reader.peek() else {
                self.done = true;
                return None;
            };
            match c {
                ' ' | '\t' | '\u{b}' | '\u{c}' => {
                    self.reader.bump();
                    self.space = true;
                }
                '/' if self.reader.peek_at(1) == Some('/') => {
                    while !matches!(self.reader.peek(), None | Some('\n' | '\r')) {
                        self.reader.bump();
                    }
                    self.space = true;
                }
                '/' if self.reader.peek_at(1) == Some('*') => {
                    let start = self.reader.loc();
                    self.reader.bump();
                    self.reader.bump();
                    loop {
                        match self.reader.peek() {
                            None => {
                                diags.error(start, "unterminated comment");
                                self.done = true;
                                return None;
                            }
                            Some('*') if self.reader.peek_at(1) == Some('/') => {
                                self.reader.bump();
                                self.reader.bump();
                                break;
                            }
                            Some('\n' | '\r') => self.reader.bump_newline(),
                            Some(_) => {
                                self.reader.bump();
                            }
                        }
                    }
                    self.space = true;
                }
                '\n' | '\r' => {
                    let loc = self.reader.loc();
                    self.reader.bump_newline();
                    self.space = false;
                    return Some(Token {
                        kind: TokenKind::Newline,
                        sym: NEWLINE,
                        loc,
                        leading_space: false,
                        no_expand: false,
                    });
                }
                _ => return Some(self.token(c, symbols)),
            }
        }
    }

    fn token(&mut self, c: char, symbols: &mut Symbols) -> Token {
        let loc = self.reader.loc();
        let leading_space = core::mem::replace(&mut self.space, false);
        let mut text = core::mem::take(&mut self.scratch);
        text.clear();
        let kind = if is_ident_start(c) {
            while let Some(c) = self.reader.peek().filter(|&c| is_ident_continue(c)) {
                text.push(c);
                self.reader.bump();
            }
            TokenKind::Identifier
        } else if c.is_ascii_digit()
            || (c == '.' && self.reader.peek_at(1).is_some_and(|d| d.is_ascii_digit()))
        {
            // C++ pp-number.
            while let Some(c) = self.reader.peek() {
                if matches!(c, 'e' | 'E') && matches!(self.reader.peek_at(1), Some('+' | '-')) {
                    text.push(c);
                    self.reader.bump();
                    text.push(self.reader.bump().unwrap());
                } else if is_ident_continue(c) || c == '.' {
                    text.push(c);
                    self.reader.bump();
                } else {
                    break;
                }
            }
            TokenKind::Number
        } else if let Some(p) = self.punct() {
            for _ in 0..p.as_str().len() {
                self.reader.bump();
            }
            self.scratch = text;
            return Token {
                kind: TokenKind::Punct(p),
                sym: Symbol::of_punct(p),
                loc,
                leading_space,
                no_expand: false,
            };
        } else {
            text.push(c);
            self.reader.bump();
            TokenKind::Invalid
        };
        let sym = symbols.intern(&text);
        self.scratch = text;
        Token {
            kind,
            sym,
            loc,
            leading_space,
            no_expand: false,
        }
    }

    /// The longest punctuator at the current position.
    fn punct(&self) -> Option<Punct> {
        Punct::BY_LENGTH.iter().copied().find(|p| {
            p.as_str()
                .chars()
                .enumerate()
                .all(|(i, c)| self.reader.peek_at(i) == Some(c))
        })
    }
}
