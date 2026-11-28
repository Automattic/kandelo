//! The GLSL ES 1.00 preprocessor (GLSL ES 1.00.17 §3.4).
//!
//! It runs as three pulled stages:
//!
//! 1. [`lexer`] turns the concatenated source strings into preprocessing
//!    tokens and new-lines.
//! 2. The directive stage ([`Preprocessor::next_text`]) executes a `#`
//!    line's directive, drops the groups `#if` excludes, and passes text
//!    tokens on.
//! 3. The expander ([`Preprocessor::next_expanded`]) performs macro
//!    replacement as C++ defines it (§3.4 "#define and #undef functionality
//!    are defined as for C++"; issue 10.32 "Follow the C++
//!    specification"): a function-like macro's arguments are fully
//!    replaced before substitution, and a macro's name is not replaced
//!    again while its own replacement is rescanned.
//!
//! Replacement runs on a stack of token contexts: one per macro being
//! rescanned, plus "barrier" contexts that hold an argument or a directive
//! line being expanded in isolation. A context is popped only when a token
//! is read after its last one, so a macro stays disabled until its whole
//! replacement has been read.
//!
//! The front end must end hostile input in a compile error, never a stack
//! overflow, panic or hang (plan review focus 1). The bounds are
//! [`MAX_MACRO_EXPANSION_DEPTH`], [`MAX_EXPANDED_TOKENS`],
//! [`MAX_CONDITIONAL_NESTING`], [`expr::MAX_EXPRESSION_DEPTH`] and the
//! diagnostic cap ([`crate::log::MAX_DIAGNOSTICS`]); reaching any of them
//! stops preprocessing.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::Stage;
use crate::log::Diagnostics;
use crate::source::SourceLoc;

mod expr;
mod lexer;
pub mod token;

pub use expr::MAX_EXPRESSION_DEPTH;
use expr::{ExprError, ExprParser, parse_integer};
use lexer::Lexer;
use token::{Punct, Token, TokenKind};

/// Nested macro replacements (including argument pre-expansion) deeper
/// than this are a compile error.
pub const MAX_MACRO_EXPANSION_DEPTH: usize = 64;
/// Tokens produced by macro replacement over a whole compilation unit
/// beyond this are a compile error.
pub const MAX_EXPANDED_TOKENS: usize = 1_000_000;
/// `#if`/`#ifdef`/`#ifndef` nested deeper than this is a compile error.
pub const MAX_CONDITIONAL_NESTING: usize = 64;

/// The only language version (§3.4 `#version`).
const VERSION: i32 = 100;

/// Preprocesses one compilation unit. Returns the tokens for the parser, or
/// `None` when an error was reported to `diags`.
///
/// `GL_FRAGMENT_PRECISION_HIGH` is defined in both stages: the driver
/// supports `highp` in fragment shaders, and §4.5.4 makes the macro
/// "available in both the vertex and fragment languages" when it is. No
/// shader extension is exposed, so no extension macro is defined.
pub fn preprocess(_stage: Stage, sources: &[&str], diags: &mut Diagnostics) -> Option<Vec<Token>> {
    let mut pp = Preprocessor::new(sources, diags);
    let mut out = Vec::new();
    while let Some(t) = pp.next_expanded(false) {
        match t.kind {
            TokenKind::Invalid => {
                let message = format!("'{}' is not in the GLSL ES character set", t.text);
                pp.error(t.loc, message);
            }
            TokenKind::Punct(Punct::Hash) => {
                pp.error(t.loc, "'#' must begin a directive line");
            }
            _ => out.push(t),
        }
        if pp.diags.full() {
            pp.aborted = true;
        }
    }
    if pp.diags.has_errors() {
        None
    } else {
        Some(out)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dynamic {
    Line,
    File,
}

#[derive(Clone, Debug)]
struct Macro {
    /// `Some` for a function-like macro.
    params: Option<Vec<String>>,
    body: Vec<Token>,
    /// `__LINE__`, `__FILE__`, `__VERSION__`, `GL_ES` and
    /// `GL_FRAGMENT_PRECISION_HIGH`: they may not be redefined or undefined.
    predefined: bool,
    dynamic: Option<Dynamic>,
}

impl Macro {
    /// C++ \[cpp.replace\]: a redefinition must have the same parameters
    /// and the same replacement list, with white space in the same places.
    fn same_definition(&self, other: &Macro) -> bool {
        self.params == other.params
            && self.body.len() == other.body.len()
            && self
                .body
                .iter()
                .zip(&other.body)
                .enumerate()
                .all(|(i, (a, b))| {
                    a.kind == b.kind
                        && a.text == b.text
                        && (i == 0 || a.leading_space == b.leading_space)
                })
    }
}

struct Context {
    /// Remaining tokens, last first.
    tokens: Vec<Token>,
    /// The macro whose replacement this is; disabled while the context is
    /// on the stack.
    macro_name: Option<String>,
    /// Reading past the end of a barrier yields the end of input instead of
    /// the tokens below it.
    barrier: bool,
}

struct Cond {
    /// The current group's tokens are kept.
    active: bool,
    /// A group of this `#if` has been kept (so later ones are not).
    taken: bool,
    seen_else: bool,
    /// The enclosing group is kept; when it is not, nothing in this `#if`
    /// is evaluated or checked.
    parent_active: bool,
    /// The opening directive, for the error when it is never closed.
    loc: SourceLoc,
}

struct Preprocessor<'a, 'd> {
    lexer: Lexer<'a>,
    diags: &'d mut Diagnostics,
    macros: BTreeMap<String, Macro>,
    conds: Vec<Cond>,
    contexts: Vec<Context>,
    /// The next token from the lexer begins a line.
    at_line_start: bool,
    /// A token (or directive) has been seen: `#version` is no longer first.
    seen_token: bool,
    /// A text token has passed the directive stage: `#extension` may no
    /// longer appear (§3.4: "before any non-preprocessor tokens").
    seen_text: bool,
    expanded_tokens: usize,
    /// A limit was exceeded or the diagnostics are full: stop.
    aborted: bool,
}

fn number(text: &str, loc: SourceLoc) -> Token {
    Token {
        kind: TokenKind::Number,
        text: text.to_string(),
        loc,
        leading_space: false,
        no_expand: false,
    }
}

fn spell(tokens: &[Token]) -> String {
    let mut s = String::new();
    for (i, t) in tokens.iter().enumerate() {
        if i > 0 && t.leading_space {
            s.push(' ');
        }
        s.push_str(&t.text);
    }
    s
}

impl<'a, 'd> Preprocessor<'a, 'd> {
    fn new(sources: &'a [&'a str], diags: &'d mut Diagnostics) -> Self {
        let mut macros = BTreeMap::new();
        let loc = SourceLoc::default();
        let mut predefine = |name: &str, body: Vec<Token>, dynamic: Option<Dynamic>| {
            macros.insert(
                name.to_string(),
                Macro {
                    params: None,
                    body,
                    predefined: true,
                    dynamic,
                },
            );
        };
        predefine("__LINE__", Vec::new(), Some(Dynamic::Line));
        predefine("__FILE__", Vec::new(), Some(Dynamic::File));
        predefine("__VERSION__", vec![number("100", loc)], None);
        predefine("GL_ES", vec![number("1", loc)], None);
        predefine("GL_FRAGMENT_PRECISION_HIGH", vec![number("1", loc)], None);
        Self {
            lexer: Lexer::new(sources),
            diags,
            macros,
            conds: Vec::new(),
            contexts: Vec::new(),
            at_line_start: true,
            seen_token: false,
            seen_text: false,
            expanded_tokens: 0,
            aborted: false,
        }
    }

    fn error(&mut self, loc: SourceLoc, message: impl Into<String>) {
        self.diags.error(loc, message);
        if self.diags.full() {
            self.aborted = true;
        }
    }

    /// Reports an exceeded limit and stops preprocessing.
    fn limit(&mut self, loc: SourceLoc, message: String) {
        self.diags.error(loc, message);
        self.aborted = true;
    }

    fn active(&self) -> bool {
        self.conds.last().is_none_or(|c| c.active)
    }

    // ---- Directive stage -------------------------------------------------

    /// The next text token of the kept groups, executing directives on the
    /// way; `None` at the end of input.
    fn next_text(&mut self) -> Option<Token> {
        loop {
            if self.aborted {
                return None;
            }
            let Some(t) = self.lexer.next(self.diags) else {
                if let Some(open) = self.conds.last() {
                    let loc = open.loc;
                    self.conds.clear();
                    self.error(loc, "unterminated #if, #ifdef or #ifndef (no #endif)");
                }
                return None;
            };
            if t.kind == TokenKind::Newline {
                self.at_line_start = true;
                continue;
            }
            let line_start = core::mem::replace(&mut self.at_line_start, false);
            let first = !self.seen_token;
            self.seen_token = true;
            if line_start && t.is_punct(Punct::Hash) {
                let line = self.read_line();
                self.at_line_start = true;
                self.directive(t.loc, line, first);
                continue;
            }
            if self.active() {
                self.seen_text = true;
                return Some(t);
            }
        }
    }

    /// The rest of the current line, consuming its new-line.
    fn read_line(&mut self) -> Vec<Token> {
        let mut line = Vec::new();
        while let Some(t) = self.lexer.next(self.diags) {
            if t.kind == TokenKind::Newline {
                break;
            }
            line.push(t);
        }
        line
    }

    fn directive(&mut self, hash_loc: SourceLoc, line: Vec<Token>, first: bool) {
        let Some(name) = line.first() else {
            return; // The null directive.
        };
        let args = &line[1..];
        let loc = name.loc;
        let name = if name.is_identifier() {
            name.text.as_str()
        } else {
            ""
        };
        match name {
            "if" | "ifdef" | "ifndef" => self.directive_if(name, loc, args),
            "elif" => self.directive_elif(loc, args),
            "else" | "endif" => self.directive_else_endif(name, loc, args),
            _ if !self.active() => {}
            "define" => self.directive_define(loc, args),
            "undef" => self.directive_undef(loc, args),
            "error" => {
                let message = if args.is_empty() {
                    String::from("#error")
                } else {
                    format!("#error {}", spell(args))
                };
                self.error(loc, message);
            }
            "pragma" => {
                // Not macro expanded; an unrecognized pragma is ignored
                // (§3.4). `optimize`, `debug` and `STDGL` have no effect on
                // compile status.
            }
            "extension" => self.directive_extension(loc, args),
            "version" => self.directive_version(hash_loc, loc, args, first),
            "line" => self.directive_line(loc, args),
            "" => self.error(loc, "invalid preprocessor directive"),
            other => {
                let message = format!("unknown preprocessor directive '#{other}'");
                self.error(loc, message);
            }
        }
    }

    fn directive_if(&mut self, name: &str, loc: SourceLoc, args: &[Token]) {
        if self.conds.len() >= MAX_CONDITIONAL_NESTING {
            self.limit(
                loc,
                format!("#if, #ifdef and #ifndef nested deeper than {MAX_CONDITIONAL_NESTING}"),
            );
            return;
        }
        let parent_active = self.active();
        let value = if !parent_active {
            false
        } else if name == "if" {
            self.condition(loc, args)
        } else {
            match self.single_identifier(name, loc, args) {
                Some(id) => self.macros.contains_key(id.as_str()) == (name == "ifdef"),
                None => false,
            }
        };
        self.conds.push(Cond {
            active: value,
            taken: value || !parent_active,
            seen_else: false,
            parent_active,
            loc,
        });
    }

    fn directive_elif(&mut self, loc: SourceLoc, args: &[Token]) {
        let Some(top) = self.conds.last() else {
            self.error(loc, "#elif without #if");
            return;
        };
        if top.seen_else {
            self.error(loc, "#elif after #else");
            return;
        }
        let (parent_active, taken) = (top.parent_active, top.taken);
        // A group after a kept one is skipped without evaluating its
        // condition (C++ [cpp.cond]).
        let value = parent_active && !taken && self.condition(loc, args);
        let top = self.conds.last_mut().unwrap();
        top.active = value;
        top.taken |= value;
    }

    fn directive_else_endif(&mut self, name: &str, loc: SourceLoc, args: &[Token]) {
        let Some(top) = self.conds.last() else {
            let message = format!("#{name} without #if");
            self.error(loc, message);
            return;
        };
        let (parent_active, seen_else) = (top.parent_active, top.seen_else);
        if parent_active && !args.is_empty() {
            let message = format!("unexpected tokens after #{name}");
            self.error(args[0].loc, message);
        }
        if name == "endif" {
            self.conds.pop();
            return;
        }
        if seen_else {
            self.error(loc, "#else after #else");
            return;
        }
        let top = self.conds.last_mut().unwrap();
        top.seen_else = true;
        top.active = parent_active && !top.taken;
        top.taken = true;
    }

    /// The identifier that is a directive's only argument, or an error.
    fn single_identifier(
        &mut self,
        directive: &str,
        loc: SourceLoc,
        args: &[Token],
    ) -> Option<String> {
        match args {
            [] => {
                let message = format!("#{directive} requires an identifier");
                self.error(loc, message);
                None
            }
            [id, ..] if !id.is_identifier() => {
                let message = format!("#{directive} requires an identifier, not '{}'", id.text);
                self.error(id.loc, message);
                None
            }
            [id] => Some(id.text.clone()),
            [_, extra, ..] => {
                let message = format!("unexpected '{}' after #{directive}", extra.text);
                self.error(extra.loc, message);
                None
            }
        }
    }

    /// Evaluates a `#if`/`#elif` condition; an error counts as false.
    fn condition(&mut self, loc: SourceLoc, args: &[Token]) -> bool {
        let errors = self.diags.error_count();
        let tokens = self.expand_list(args.to_vec(), true);
        if self.diags.error_count() != errors || self.aborted {
            return false;
        }
        let mut parser = ExprParser::new(&tokens, loc);
        match parser
            .expression()
            .and_then(|v| parser.expect_end("the #if expression").map(|()| v))
        {
            Ok(v) => v != 0,
            Err(ExprError { loc, message }) => {
                self.error(loc, message);
                false
            }
        }
    }

    fn check_macro_name(&mut self, directive: &str, t: &Token) -> bool {
        if !t.is_identifier() {
            let message = format!("#{directive} requires a macro name, not '{}'", t.text);
            self.error(t.loc, message);
            return false;
        }
        let name = t.text.as_str();
        if name == "defined" {
            self.error(t.loc, "'defined' cannot be used as a macro name");
            return false;
        }
        if self.macros.get(name).is_some_and(|m| m.predefined) {
            let message = format!("#{directive} of the predefined macro '{name}'");
            self.error(t.loc, message);
            return false;
        }
        if directive == "define" {
            // §3.4: "All macro names prefixed with "GL_" ... are also
            // reserved."
            if name.starts_with("GL_") {
                let message = format!("macro name '{name}' is reserved (GL_ prefix)");
                self.error(t.loc, message);
                return false;
            }
            // §3.4: names containing "__" are reserved "for future use as
            // predefined macro names"; dEQP's
            // preprocessor.basic.identifier_with_double_underscore must
            // compile, so this warns.
            if name.contains("__") {
                let message = format!("macro name '{name}' is reserved (contains '__')");
                self.diags.warning(t.loc, message);
            }
        }
        true
    }

    fn directive_define(&mut self, loc: SourceLoc, args: &[Token]) {
        let Some(name_tok) = args.first() else {
            self.error(loc, "#define requires a macro name");
            return;
        };
        if !self.check_macro_name("define", name_tok) {
            return;
        }
        let mut rest = &args[1..];
        let mut params = None;
        if let Some(open) = rest
            .first()
            .filter(|t| t.is_punct(Punct::LeftParen) && !t.leading_space)
        {
            let mut list: Vec<String> = Vec::new();
            let mut i = 1;
            let mut expect_param = true;
            loop {
                let Some(t) = rest.get(i) else {
                    self.error(open.loc, "missing ')' in macro parameter list");
                    return;
                };
                i += 1;
                match (&t.kind, expect_param) {
                    (TokenKind::Punct(Punct::RightParen), _)
                        if list.is_empty() || !expect_param =>
                    {
                        break;
                    }
                    (TokenKind::Identifier, true) => {
                        if list.contains(&t.text) {
                            let message = format!("duplicate macro parameter '{}'", t.text);
                            self.error(t.loc, message);
                            return;
                        }
                        list.push(t.text.clone());
                        expect_param = false;
                    }
                    (TokenKind::Punct(Punct::Comma), false) => expect_param = true,
                    _ => {
                        let message = format!("unexpected '{}' in macro parameter list", t.text);
                        self.error(t.loc, message);
                        return;
                    }
                }
            }
            params = Some(list);
            rest = &rest[i..];
        }
        let new = Macro {
            params,
            body: rest.to_vec(),
            predefined: false,
            dynamic: None,
        };
        if let Some(old) = self.macros.get(&name_tok.text) {
            if !old.same_definition(&new) {
                let message = format!("macro '{}' redefined differently", name_tok.text);
                self.error(name_tok.loc, message);
                return;
            }
        }
        self.macros.insert(name_tok.text.clone(), new);
    }

    fn directive_undef(&mut self, loc: SourceLoc, args: &[Token]) {
        let Some(name_tok) = args.first() else {
            self.error(loc, "#undef requires a macro name");
            return;
        };
        if !self.check_macro_name("undef", name_tok) {
            return;
        }
        if let Some(extra) = args.get(1) {
            let message = format!("unexpected '{}' after #undef", extra.text);
            self.error(extra.loc, message);
            return;
        }
        self.macros.remove(&name_tok.text);
    }

    /// `#extension name : behavior`, not macro expanded (§3.4). No
    /// extension is supported yet.
    fn directive_extension(&mut self, loc: SourceLoc, args: &[Token]) {
        let (name, behavior) = match args {
            [name, colon, behavior]
                if name.is_identifier()
                    && colon.is_punct(Punct::Colon)
                    && behavior.is_identifier() =>
            {
                (name, behavior)
            }
            [] => {
                self.error(loc, "#extension requires 'name : behavior'");
                return;
            }
            [name, ..] if !name.is_identifier() => {
                let message = format!("invalid extension name '{}'", name.text);
                self.error(name.loc, message);
                return;
            }
            [_] => {
                self.error(args[0].loc, "expected ':' after the #extension name");
                return;
            }
            [_, colon, ..] if !colon.is_punct(Punct::Colon) => {
                let message = format!(
                    "expected ':' after the #extension name, not '{}'",
                    colon.text
                );
                self.error(colon.loc, message);
                return;
            }
            [_, colon] => {
                self.error(colon.loc, "#extension requires a behavior");
                return;
            }
            [_, _, behavior] => {
                let message = format!("invalid #extension behavior '{}'", behavior.text);
                self.error(behavior.loc, message);
                return;
            }
            [_, _, _, extra, ..] => {
                let message = format!("unexpected '{}' after #extension", extra.text);
                self.error(extra.loc, message);
                return;
            }
        };
        let b = behavior.text.as_str();
        if !matches!(b, "require" | "enable" | "warn" | "disable") {
            let message = format!("invalid #extension behavior '{b}'");
            self.error(behavior.loc, message);
            return;
        }
        if self.seen_text {
            self.error(
                loc,
                "#extension must come before any non-preprocessor tokens",
            );
            return;
        }
        if name.text == "all" {
            if matches!(b, "require" | "enable") {
                let message = format!("#extension all : {b} is not allowed");
                self.error(behavior.loc, message);
            }
        } else if b == "require" {
            let message = format!("extension '{}' is not supported", name.text);
            self.error(name.loc, message);
        } else {
            let message = format!("extension '{}' is not supported", name.text);
            self.diags.warning(name.loc, message);
        }
    }

    /// `#version 100`, first in the compilation unit and not macro
    /// expanded (§3.4).
    fn directive_version(
        &mut self,
        hash_loc: SourceLoc,
        loc: SourceLoc,
        args: &[Token],
        first: bool,
    ) {
        if !first {
            self.error(
                hash_loc,
                "#version must come before anything else except comments and white space",
            );
            return;
        }
        let Some(v) = args.first() else {
            self.error(loc, "#version requires a version number");
            return;
        };
        let value = (v.kind == TokenKind::Number)
            .then(|| parse_integer(&v.text))
            .flatten();
        match value {
            None => {
                let message = format!("invalid version number '{}'", v.text);
                self.error(v.loc, message);
            }
            Some(VERSION) => {
                if let Some(extra) = args.get(1) {
                    let message = format!("unexpected '{}' after #version {VERSION}", extra.text);
                    self.error(extra.loc, message);
                }
            }
            Some(n) => {
                let message = format!("GLSL ES version {n} is not supported (only {VERSION})");
                self.error(v.loc, message);
            }
        }
    }

    /// `#line line [source-string-number]`, after macro replacement (§3.4).
    fn directive_line(&mut self, loc: SourceLoc, args: &[Token]) {
        let errors = self.diags.error_count();
        let tokens = self.expand_list(args.to_vec(), false);
        if self.diags.error_count() != errors || self.aborted {
            return;
        }
        let mut parser = ExprParser::new(&tokens, loc);
        let parsed = (|| {
            let line = parser.expression()?;
            let string = if parser.at_end() {
                None
            } else {
                Some(parser.expression()?)
            };
            parser.expect_end("#line")?;
            Ok::<_, ExprError>((line, string))
        })();
        match parsed {
            Ok((line, string)) if line >= 0 && string.is_none_or(|s| s >= 0) => {
                self.lexer
                    .reader_mut()
                    .set_line(line as u32, string.map(|s| s as u32));
            }
            Ok(_) => self.error(loc, "#line numbers must not be negative"),
            Err(ExprError { loc, message }) => self.error(loc, message),
        }
    }

    // ---- Expander --------------------------------------------------------

    /// The next token from the context stack, or from the directive stage
    /// when the stack is empty. `None` at a barrier's end or the end of
    /// input.
    fn next_raw(&mut self) -> Option<Token> {
        loop {
            if self.aborted {
                return None;
            }
            match self.contexts.last_mut() {
                Some(ctx) => {
                    if let Some(t) = ctx.tokens.pop() {
                        return Some(t);
                    }
                    if ctx.barrier {
                        return None;
                    }
                    self.contexts.pop();
                }
                None => return self.next_text(),
            }
        }
    }

    /// Returns a token read by [`next_raw`](Self::next_raw) to the front.
    fn unread(&mut self, t: Token) {
        match self.contexts.last_mut() {
            Some(ctx) => ctx.tokens.push(t),
            None => self.contexts.push(Context {
                tokens: vec![t],
                macro_name: None,
                barrier: false,
            }),
        }
    }

    fn depth(&self) -> usize {
        self.contexts
            .iter()
            .filter(|c| c.macro_name.is_some() || c.barrier)
            .count()
    }

    fn is_disabled(&self, name: &str) -> bool {
        self.contexts
            .iter()
            .any(|c| c.macro_name.as_deref() == Some(name))
    }

    /// Checks the depth limit before pushing one more nested context.
    fn enter(&mut self, loc: SourceLoc) -> bool {
        if self.depth() >= MAX_MACRO_EXPANSION_DEPTH {
            self.limit(
                loc,
                format!("macro expansion depth exceeds {MAX_MACRO_EXPANSION_DEPTH}"),
            );
            return false;
        }
        true
    }

    /// The next fully macro-replaced token. With `in_if`, `defined X` and
    /// `defined ( X )` become `1` or `0`, including when a replacement
    /// produces them (dEQP conditional_inclusion.basic_2).
    fn next_expanded(&mut self, in_if: bool) -> Option<Token> {
        loop {
            let mut t = self.next_raw()?;
            if t.kind != TokenKind::Identifier || t.no_expand {
                return Some(t);
            }
            if in_if && t.text == "defined" {
                return Some(self.defined(t));
            }
            if !self.macros.contains_key(&t.text) {
                return Some(t);
            }
            if self.is_disabled(&t.text) {
                t.no_expand = true;
                return Some(t);
            }
            if let Some(t) = self.replace(t, in_if) {
                return Some(t);
            }
        }
    }

    /// The operand of `defined`, unexpanded, as a `1` or `0` token.
    fn defined(&mut self, op: Token) -> Token {
        let mut value = None;
        match self.next_raw() {
            Some(t) if t.is_identifier() => value = Some(self.macros.contains_key(&t.text)),
            Some(t) if t.is_punct(Punct::LeftParen) => {
                if let Some(id) = self.next_raw().filter(|t| t.is_identifier()) {
                    if self
                        .next_raw()
                        .is_some_and(|t| t.is_punct(Punct::RightParen))
                    {
                        value = Some(self.macros.contains_key(&id.text));
                    }
                }
            }
            _ => {}
        }
        match value {
            Some(v) => number(if v { "1" } else { "0" }, op.loc),
            None => {
                self.error(
                    op.loc,
                    "'defined' requires an identifier or '( identifier )'",
                );
                number("0", op.loc)
            }
        }
    }

    fn count_expanded(&mut self, n: usize, loc: SourceLoc) -> bool {
        self.expanded_tokens += n;
        if self.expanded_tokens > MAX_EXPANDED_TOKENS {
            self.limit(
                loc,
                format!("macro expansion produced more than {MAX_EXPANDED_TOKENS} tokens"),
            );
            return false;
        }
        true
    }

    fn push_replacement(&mut self, name: &str, mut tokens: Vec<Token>, loc: SourceLoc) {
        if !self.enter(loc) || !self.count_expanded(tokens.len(), loc) {
            return;
        }
        tokens.reverse();
        self.contexts.push(Context {
            tokens,
            macro_name: Some(name.to_string()),
            barrier: false,
        });
    }

    /// Replaces the macro `t` names. Returns `t` itself when it is not an
    /// invocation (a function-like macro's name without `(`) and the token
    /// a dynamic macro produces; otherwise pushes the replacement.
    fn replace(&mut self, t: Token, in_if: bool) -> Option<Token> {
        let m = self.macros.get(&t.text).unwrap();
        match m.dynamic {
            Some(Dynamic::Line) => return Some(number(&t.loc.line.to_string(), t.loc)),
            Some(Dynamic::File) => return Some(number(&t.loc.string.to_string(), t.loc)),
            None => {}
        }
        let Some(params) = m.params.clone() else {
            let mut body = m.body.clone();
            for (i, b) in body.iter_mut().enumerate() {
                b.loc = t.loc;
                if i == 0 {
                    b.leading_space = t.leading_space;
                }
            }
            self.push_replacement(&t.text, body, t.loc);
            return None;
        };
        let body = m.body.clone();

        // A function-like macro is invoked only when '(' follows.
        match self.next_raw() {
            Some(open) if open.is_punct(Punct::LeftParen) => {}
            Some(other) => {
                self.unread(other);
                return Some(t);
            }
            None => return Some(t),
        }
        let mut args: Vec<Vec<Token>> = vec![Vec::new()];
        let mut nesting = 0usize;
        let close = loop {
            let Some(a) = self.next_raw() else {
                if !self.aborted {
                    let message = format!("unterminated invocation of macro '{}'", t.text);
                    self.error(t.loc, message);
                }
                return None;
            };
            match a.kind {
                TokenKind::Punct(Punct::LeftParen) => nesting += 1,
                TokenKind::Punct(Punct::RightParen) if nesting == 0 => break a,
                TokenKind::Punct(Punct::RightParen) => nesting -= 1,
                TokenKind::Punct(Punct::Comma) if nesting == 0 => {
                    args.push(Vec::new());
                    continue;
                }
                _ => {}
            }
            args.last_mut().unwrap().push(a);
        };
        let arity_ok = if params.is_empty() {
            args.len() == 1 && args[0].is_empty()
        } else {
            args.len() == params.len()
        };
        if !arity_ok {
            let message = format!(
                "macro '{}' takes {} argument(s), {} given",
                t.text,
                params.len(),
                args.len()
            );
            self.error(t.loc, message);
            return None;
        }

        // Each argument is fully replaced first, as if it were the rest of
        // the file (C++ [cpp.subst]).
        let mut expanded = Vec::with_capacity(args.len());
        for arg in args {
            expanded.push(self.expand_list(arg, in_if));
            if self.aborted {
                return None;
            }
        }
        let mut out = Vec::with_capacity(body.len());
        for b in &body {
            let param = b
                .is_identifier()
                .then(|| params.iter().position(|p| *p == b.text))
                .flatten();
            match param {
                Some(i) => {
                    let start = out.len();
                    out.extend(expanded[i].iter().cloned());
                    if let Some(first) = out.get_mut(start) {
                        first.leading_space = b.leading_space;
                    }
                }
                None => {
                    // A replacement-list token is placed where the
                    // invocation ends, so a __LINE__ in it reports that
                    // line (dEQP predefined_macros.line_2).
                    let mut b = b.clone();
                    b.loc = close.loc;
                    out.push(b);
                }
            }
        }
        if let Some(first) = out.first_mut() {
            first.leading_space = t.leading_space;
        }
        self.push_replacement(&t.text, out, t.loc);
        None
    }

    /// Fully macro-replaces `tokens` in isolation (a directive line or an
    /// argument).
    fn expand_list(&mut self, mut tokens: Vec<Token>, in_if: bool) -> Vec<Token> {
        let loc = tokens
            .first()
            .map_or_else(|| self.lexer.reader_mut().loc(), |t| t.loc);
        if !self.enter(loc) {
            return Vec::new();
        }
        let base = self.contexts.len();
        tokens.reverse();
        self.contexts.push(Context {
            tokens,
            macro_name: None,
            barrier: true,
        });
        let mut out = Vec::new();
        while let Some(t) = self.next_expanded(in_if) {
            out.push(t);
        }
        self.contexts.truncate(base);
        out
    }
}

#[cfg(test)]
mod tests;
