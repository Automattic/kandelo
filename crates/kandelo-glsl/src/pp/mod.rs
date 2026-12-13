//! The GLSL ES preprocessor (GLSL ES 1.00.17 §3.4, and GLSL ES 3.00.6's
//! preprocessor, which adds line continuation and `#version 300 es`).
//!
//! The `#version` line, which must come first, decides the unit's
//! language version ([`Version`]); the caller says the newest version its
//! context accepts.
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
//! stops preprocessing. Macro replacement charges each replacement to
//! [`MAX_EXPANDED_TOKENS`] before it builds it, so the budget bounds the
//! memory replacement uses: a token is a fixed-size value whose spelling
//! is interned (crate::symbol), so copying even a 1 MiB identifier costs
//! one token.
//!
//! Besides the tokens, [`preprocess`] returns the `#pragma` and
//! `#extension` directives it executed ([`Preprocessed`]), for the
//! semantic phase (plan ruling E6).

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::log::{Diagnostics, Quoted};
use crate::source::SourceLoc;
use crate::symbol::{Symbol, Symbols};
use crate::{Stage, Version};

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

/// `GL_OES_standard_derivatives`, the shader extension this front end
/// supports (plan ruling F4): `dFdx`, `dFdy` and `fwidth` in fragment
/// shaders.
pub const STANDARD_DERIVATIVES: &str = "GL_OES_standard_derivatives";

/// `GL_OES_EGL_image_external`: the `samplerExternalOES` type and its
/// three texture lookups (slice 7 Task 1), which the translator emits as
/// `sampler2D` (`emit::stage`).
pub const EGL_IMAGE_EXTERNAL: &str = "GL_OES_EGL_image_external";

/// The extensions `#extension` accepts by name in a GLSL ES 1.00 shader.
/// Both are GLSL ES 1.00 extensions: derivatives are core in 3.00, and
/// external images there are GL_OES_EGL_image_external_essl3, which the
/// driver does not expose, so a 3.00 shader supports no extension.
const SUPPORTED_EXTENSIONS: &[&str] = &[STANDARD_DERIVATIVES, EGL_IMAGE_EXTERNAL];

fn supported_extensions(version: Version) -> &'static [&'static str] {
    match version {
        Version::V100 => SUPPORTED_EXTENSIONS,
        Version::V300 => &[],
    }
}

/// What preprocessing one compilation unit produced.
#[derive(Clone, Debug)]
pub struct Preprocessed {
    /// The language version the `#version` line chose.
    pub version: Version,
    /// The tokens for the parser: identifiers, pp-numbers and
    /// punctuators, fully macro-replaced.
    pub tokens: Vec<Token>,
    /// The spellings the tokens refer to.
    pub symbols: Symbols,
    /// The recognized `#pragma` directives, in order.
    pub pragmas: Vec<Pragma>,
    /// The `#extension` directives, in order.
    pub extensions: Vec<ExtensionDirective>,
}

/// A `#pragma` the language defines (§3.4, §4.6.1). Other pragmas are
/// ignored, as §3.4 requires, and not recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pragma {
    pub kind: PragmaKind,
    pub loc: SourceLoc,
    /// How many output tokens precede the directive. §4.6.1 requires
    /// `STDGL invariant(all)` before all declarations, and §3.4 allows
    /// `optimize` and `debug` only outside function definitions; the
    /// semantic phase decides both from this position.
    pub token_index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PragmaKind {
    /// `#pragma STDGL invariant(all)`.
    InvariantAll,
    /// `#pragma optimize(on)` / `optimize(off)`.
    Optimize(bool),
    /// `#pragma debug(on)` / `debug(off)`.
    Debug(bool),
}

/// An `#extension name : behavior` directive that was well formed. Its
/// diagnostics (require of an unsupported extension fails, the other
/// behaviors warn) were already reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtensionDirective {
    /// The extension name, or `all`.
    pub name: Symbol,
    pub behavior: ExtensionBehavior,
    pub loc: SourceLoc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtensionBehavior {
    Require,
    Enable,
    Warn,
    Disable,
}

/// The behavior the directives give extension `name` (§3.4): that of the
/// last directive naming it or `all`, and `disable` without one. Every
/// directive precedes the shader's text, so one behavior holds for the
/// whole shader.
pub fn extension_behavior(
    directives: &[ExtensionDirective],
    symbols: &Symbols,
    name: &str,
) -> ExtensionBehavior {
    directives
        .iter()
        .rev()
        .find(|d| matches!(&symbols[d.name], n if n == name || n == "all"))
        .map_or(ExtensionBehavior::Disable, |d| d.behavior)
}

/// Preprocesses one compilation unit. Returns its tokens and directive
/// state for the parser, or `None` when an error was reported to `diags`.
///
/// `GL_FRAGMENT_PRECISION_HIGH` is defined in both stages: the driver
/// supports `highp` in fragment shaders, and §4.5.4 makes the macro
/// "available in both the vertex and fragment languages" when it is.
/// The two shader extensions exposed define their macros to 1 in both
/// stages, as GLSL ES 1.00 §3.4 asks of every supported extension:
/// [`STANDARD_DERIVATIVES`] (plan ruling F4), whose functions exist only
/// in the fragment language, and [`EGL_IMAGE_EXTERNAL`] (slice 7 Task 1),
/// whose `samplerExternalOES` exists in both.
pub fn preprocess(
    _stage: Stage,
    max: Version,
    sources: &[&str],
    diags: &mut Diagnostics,
) -> Option<Preprocessed> {
    let mut pp = Preprocessor::new(sources, max, diags);
    while let Some(t) = pp.next_expanded(false) {
        match t.kind {
            TokenKind::Invalid => {
                let message = format!(
                    "'{}' is not in the GLSL ES character set",
                    Quoted(pp.text(&t))
                );
                pp.error(t.loc, message);
            }
            TokenKind::Punct(Punct::Hash) => {
                pp.error(t.loc, "'#' must begin a directive line");
            }
            _ => pp.out.push(t),
        }
        if pp.diags.full() {
            pp.aborted = true;
        }
    }
    if pp.diags.has_errors() {
        return None;
    }
    // The vector's doubling can leave up to half of it unused; the tokens
    // stay alive through parsing, so return the slack first.
    pp.out.shrink_to_fit();
    Some(Preprocessed {
        version: pp.version,
        tokens: pp.out,
        symbols: pp.symbols,
        pragmas: pp.pragmas,
        extensions: pp.extensions,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dynamic {
    Line,
    File,
}

#[derive(Clone, Debug)]
struct Macro {
    /// `Some` for a function-like macro.
    params: Option<Vec<Symbol>>,
    /// Shared, so an invocation reads it without copying it.
    body: Rc<[Token]>,
    /// For each body token of a function-like macro, the index of the
    /// parameter it names, found once at `#define` rather than by a scan
    /// of the parameters at every invocation.
    slots: Rc<[Option<u32>]>,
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
                .zip(other.body.iter())
                .enumerate()
                .all(|(i, (a, b))| {
                    a.kind == b.kind
                        && a.sym == b.sym
                        && (i == 0 || a.leading_space == b.leading_space)
                })
    }
}

struct Context {
    /// Remaining tokens, last first.
    tokens: Vec<Token>,
    /// The macro whose replacement this is; disabled while the context is
    /// on the stack.
    macro_name: Option<Symbol>,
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
    /// The newest version the caller accepts.
    max: Version,
    /// The unit's version: 1.00 until a `#version` line says otherwise.
    version: Version,
    diags: &'d mut Diagnostics,
    symbols: Symbols,
    /// The output so far.
    out: Vec<Token>,
    pragmas: Vec<Pragma>,
    extensions: Vec<ExtensionDirective>,
    macros: BTreeMap<Symbol, Macro>,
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

fn number(symbols: &mut Symbols, text: &str, loc: SourceLoc) -> Token {
    Token {
        kind: TokenKind::Number,
        sym: symbols.intern(text),
        loc,
        leading_space: false,
        no_expand: false,
    }
}

/// The tokens' spelling, for `#error`, cut like any quoted text.
fn spell(symbols: &Symbols, tokens: &[Token]) -> String {
    let mut s = String::new();
    for (i, t) in tokens.iter().enumerate() {
        if i > 0 && t.leading_space {
            s.push(' ');
        }
        s.push_str(&symbols[t.sym]);
        if s.len() > crate::log::MAX_QUOTED_BYTES {
            break;
        }
    }
    format!("{}", Quoted(&s))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Directive {
    If,
    Ifdef,
    Ifndef,
    Elif,
    Else,
    Endif,
    Define,
    Undef,
    Error,
    Pragma,
    Extension,
    Version,
    Line,
    /// Not an identifier.
    Invalid,
    Unknown,
}

impl Directive {
    fn of(name: &str) -> Directive {
        match name {
            "if" => Directive::If,
            "ifdef" => Directive::Ifdef,
            "ifndef" => Directive::Ifndef,
            "elif" => Directive::Elif,
            "else" => Directive::Else,
            "endif" => Directive::Endif,
            "define" => Directive::Define,
            "undef" => Directive::Undef,
            "error" => Directive::Error,
            "pragma" => Directive::Pragma,
            "extension" => Directive::Extension,
            "version" => Directive::Version,
            "line" => Directive::Line,
            _ => Directive::Unknown,
        }
    }
}

impl<'a, 'd> Preprocessor<'a, 'd> {
    fn new(sources: &'a [&'a str], max: Version, diags: &'d mut Diagnostics) -> Self {
        let mut symbols = Symbols::new();
        let mut macros = BTreeMap::new();
        let loc = SourceLoc::default();
        let v100 = number(&mut symbols, "100", loc);
        let one = number(&mut symbols, "1", loc);
        let mut predefine = |name: &str, body: Vec<Token>, dynamic: Option<Dynamic>| {
            macros.insert(
                symbols.intern(name),
                Macro {
                    params: None,
                    body: body.into(),
                    slots: Rc::from([]),
                    predefined: true,
                    dynamic,
                },
            );
        };
        predefine("__LINE__", Vec::new(), Some(Dynamic::Line));
        predefine("__FILE__", Vec::new(), Some(Dynamic::File));
        predefine("__VERSION__", vec![v100], None);
        predefine("GL_ES", vec![one], None);
        predefine("GL_FRAGMENT_PRECISION_HIGH", vec![one], None);
        predefine(STANDARD_DERIVATIVES, vec![one], None);
        // GLSL ES 1.00 §3.4: each supported extension's name is a macro
        // defined to 1.
        predefine(EGL_IMAGE_EXTERNAL, vec![one], None);
        Self {
            lexer: Lexer::new(sources),
            max,
            version: Version::V100,
            diags,
            symbols,
            out: Vec::new(),
            pragmas: Vec::new(),
            extensions: Vec::new(),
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

    /// A token's spelling.
    fn text(&self, t: &Token) -> &str {
        &self.symbols[t.sym]
    }

    /// A token's spelling, cut for quoting in a diagnostic.
    fn quoted(&self, t: &Token) -> String {
        format!("{}", Quoted(self.text(t)))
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
            let Some(t) = self.lexer.next(&mut self.symbols, self.diags) else {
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
        while let Some(t) = self.lexer.next(&mut self.symbols, self.diags) {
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
        let directive = if name.is_identifier() {
            Directive::of(self.text(name))
        } else {
            Directive::Invalid
        };
        match directive {
            Directive::If => self.directive_if("if", loc, args),
            Directive::Ifdef => self.directive_if("ifdef", loc, args),
            Directive::Ifndef => self.directive_if("ifndef", loc, args),
            Directive::Elif => self.directive_elif(loc, args),
            Directive::Else => self.directive_else_endif("else", loc, args),
            Directive::Endif => self.directive_else_endif("endif", loc, args),
            _ if !self.active() => {}
            Directive::Define => self.directive_define(loc, args),
            Directive::Undef => self.directive_undef(loc, args),
            Directive::Error => {
                let message = if args.is_empty() {
                    String::from("#error")
                } else {
                    format!("#error {}", spell(&self.symbols, args))
                };
                self.error(loc, message);
            }
            Directive::Pragma => self.directive_pragma(loc, args),
            Directive::Extension => self.directive_extension(loc, args),
            Directive::Version => self.directive_version(hash_loc, loc, args, first),
            Directive::Line => self.directive_line(loc, args),
            Directive::Invalid => self.error(loc, "invalid preprocessor directive"),
            Directive::Unknown => {
                let message = format!("unknown preprocessor directive '#{}'", self.quoted(name));
                self.error(loc, message);
            }
        }
    }

    /// `#pragma`, not macro expanded (§3.4). The pragmas the language
    /// defines are recorded for the semantic phase; any other pragma,
    /// including other `STDGL` ones and malformed forms of these, is
    /// ignored, as §3.4 requires of a pragma the implementation does not
    /// recognize.
    fn directive_pragma(&mut self, loc: SourceLoc, args: &[Token]) {
        let words: Vec<&str> = args.iter().map(|t| self.text(t)).collect();
        let kind = match words.as_slice() {
            ["STDGL", "invariant", "(", "all", ")"] => PragmaKind::InvariantAll,
            ["optimize", "(", on @ ("on" | "off"), ")"] => PragmaKind::Optimize(*on == "on"),
            ["debug", "(", on @ ("on" | "off"), ")"] => PragmaKind::Debug(*on == "on"),
            _ => return,
        };
        self.pragmas.push(Pragma {
            kind,
            loc,
            token_index: self.out.len(),
        });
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
                Some(id) => self.macros.contains_key(&id) == (name == "ifdef"),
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
    ) -> Option<Symbol> {
        match args {
            [] => {
                let message = format!("#{directive} requires an identifier");
                self.error(loc, message);
                None
            }
            [id, ..] if !id.is_identifier() => {
                let message = format!(
                    "#{directive} requires an identifier, not '{}'",
                    self.quoted(id)
                );
                self.error(id.loc, message);
                None
            }
            [id] => Some(id.sym),
            [_, extra, ..] => {
                let message = format!("unexpected '{}' after #{directive}", self.quoted(extra));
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
        let mut parser = ExprParser::new(&tokens, &self.symbols, loc);
        let result = parser
            .expression()
            .and_then(|v| parser.expect_end("the #if expression").map(|()| v));
        match result {
            Ok(v) => v != 0,
            Err(ExprError { loc, message }) => {
                self.error(loc, message);
                false
            }
        }
    }

    fn check_macro_name(&mut self, directive: &str, t: &Token) -> bool {
        if !t.is_identifier() {
            let message = format!(
                "#{directive} requires a macro name, not '{}'",
                self.quoted(t)
            );
            self.error(t.loc, message);
            return false;
        }
        // `defined` may name a macro: neither GLSL ES version reserves it,
        // and dEQP's conditional_inclusion.define_defined cases expect
        // it to compile. In an #if expression the operator still wins
        // (see `next_expanded`), so the macro applies only outside one.
        let name = self.text(t);
        if self.macros.get(&t.sym).is_some_and(|m| m.predefined) {
            let message = format!("#{directive} of the predefined macro '{}'", self.quoted(t));
            self.error(t.loc, message);
            return false;
        }
        if directive == "define" {
            // §3.4: "All macro names prefixed with "GL_" ... are also
            // reserved."
            if name.starts_with("GL_") {
                let message = format!("macro name '{}' is reserved (GL_ prefix)", self.quoted(t));
                self.error(t.loc, message);
                return false;
            }
            // §3.4: names containing "__" are reserved "for future use as
            // predefined macro names"; dEQP's
            // preprocessor.basic.identifier_with_double_underscore must
            // compile, so this warns.
            if name.contains("__") {
                let message = format!(
                    "macro name '{}' is reserved (contains '__')",
                    self.quoted(t)
                );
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
            let mut list: Vec<Symbol> = Vec::new();
            let mut seen = BTreeSet::new();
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
                        if !seen.insert(t.sym) {
                            let message = format!("duplicate macro parameter '{}'", self.quoted(t));
                            self.error(t.loc, message);
                            return;
                        }
                        list.push(t.sym);
                        expect_param = false;
                    }
                    (TokenKind::Punct(Punct::Comma), false) => expect_param = true,
                    _ => {
                        let message =
                            format!("unexpected '{}' in macro parameter list", self.quoted(t));
                        self.error(t.loc, message);
                        return;
                    }
                }
            }
            params = Some(list);
            rest = &rest[i..];
        }
        let slots: Rc<[Option<u32>]> = match &params {
            Some(list) => {
                let index: BTreeMap<Symbol, u32> = list
                    .iter()
                    .enumerate()
                    .map(|(i, p)| (*p, i as u32))
                    .collect();
                rest.iter()
                    .map(|b| {
                        b.is_identifier()
                            .then(|| index.get(&b.sym).copied())
                            .flatten()
                    })
                    .collect()
            }
            None => Rc::from([]),
        };
        let new = Macro {
            params,
            body: rest.into(),
            slots,
            predefined: false,
            dynamic: None,
        };
        if let Some(old) = self.macros.get(&name_tok.sym) {
            if !old.same_definition(&new) {
                let message = format!("macro '{}' redefined differently", self.quoted(name_tok));
                self.error(name_tok.loc, message);
                return;
            }
        }
        self.macros.insert(name_tok.sym, new);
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
            let message = format!("unexpected '{}' after #undef", self.quoted(extra));
            self.error(extra.loc, message);
            return;
        }
        self.macros.remove(&name_tok.sym);
    }

    /// `#extension name : behavior`, not macro expanded (§3.4). Of the
    /// named extensions only [`SUPPORTED_EXTENSIONS`] are supported.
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
                let message = format!("invalid extension name '{}'", self.quoted(name));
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
                    self.quoted(colon)
                );
                self.error(colon.loc, message);
                return;
            }
            [_, colon] => {
                self.error(colon.loc, "#extension requires a behavior");
                return;
            }
            [_, _, behavior] => {
                let message = format!("invalid #extension behavior '{}'", self.quoted(behavior));
                self.error(behavior.loc, message);
                return;
            }
            [_, _, _, extra, ..] => {
                let message = format!("unexpected '{}' after #extension", self.quoted(extra));
                self.error(extra.loc, message);
                return;
            }
        };
        let b = match self.text(behavior) {
            "require" => ExtensionBehavior::Require,
            "enable" => ExtensionBehavior::Enable,
            "warn" => ExtensionBehavior::Warn,
            "disable" => ExtensionBehavior::Disable,
            _ => {
                let message = format!("invalid #extension behavior '{}'", self.quoted(behavior));
                self.error(behavior.loc, message);
                return;
            }
        };
        if self.seen_text {
            self.error(
                loc,
                "#extension must come before any non-preprocessor tokens",
            );
            return;
        }
        let is_all = self.text(name) == "all";
        let supported = supported_extensions(self.version).contains(&self.text(name));
        if is_all {
            if matches!(b, ExtensionBehavior::Require | ExtensionBehavior::Enable) {
                let message = format!("#extension all : {} is not allowed", self.text(behavior));
                self.error(behavior.loc, message);
                return;
            }
        } else if supported {
        } else if b == ExtensionBehavior::Require {
            let message = format!("extension '{}' is not supported", self.quoted(name));
            self.error(name.loc, message);
            return;
        } else {
            let message = format!("extension '{}' is not supported", self.quoted(name));
            self.diags.warning(name.loc, message);
        }
        self.extensions.push(ExtensionDirective {
            name: name.sym,
            behavior: b,
            loc,
        });
    }

    /// `#version 100` or `#version 300 es`, first in the compilation unit
    /// and not macro expanded (§3.4).
    ///
    /// GLSL ES 3.00 asks for the directive on the first line; like Mesa
    /// and ANGLE, this accepts it after comments and white space in both
    /// versions, so the rule is 1.00's, and no conforming shader is refused.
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
            .then(|| parse_integer(self.text(v)))
            .flatten();
        let supported = match self.max {
            Version::V100 => "only 100",
            Version::V300 => "only 100 and 300 es",
        };
        let (version, rest) = match value {
            None => {
                let message = format!("invalid version number '{}'", self.quoted(v));
                self.error(v.loc, message);
                return;
            }
            Some(100) => (Version::V100, &args[1..]),
            Some(300) => {
                if self.max < Version::V300 {
                    self.error(
                        v.loc,
                        "GLSL ES 3.00 shaders need an OpenGL ES 3.0 context (this one accepts only version 100)",
                    );
                    return;
                }
                match args.get(1) {
                    Some(es) if es.is_identifier() && self.text(es) == "es" => {}
                    _ => {
                        self.error(v.loc, "#version 300 requires 'es' (#version 300 es)");
                        return;
                    }
                }
                (Version::V300, &args[2..])
            }
            Some(n) => {
                let message = format!("GLSL ES version {n} is not supported ({supported})");
                self.error(v.loc, message);
                return;
            }
        };
        if let Some(extra) = rest.first() {
            let written = match version {
                Version::V100 => "100",
                Version::V300 => "300 es",
            };
            let message = format!(
                "unexpected '{}' after #version {written}",
                self.quoted(extra)
            );
            self.error(extra.loc, message);
            return;
        }
        if version == Version::V300 {
            self.enter_version_300(loc);
        }
    }

    /// Switches the unit to GLSL ES 3.00: `__VERSION__` is 300, the
    /// 1.00 extensions' macros are gone (no extension is supported), and
    /// the lines after the directive may continue with `\` (3.00 §3.1).
    fn enter_version_300(&mut self, loc: SourceLoc) {
        self.version = Version::V300;
        let v300 = number(&mut self.symbols, "300", loc);
        let name = self.symbols.intern("__VERSION__");
        if let Some(m) = self.macros.get_mut(&name) {
            m.body = Rc::from([v300]);
        }
        for ext in SUPPORTED_EXTENSIONS {
            let name = self.symbols.intern(ext);
            self.macros.remove(&name);
        }
        self.lexer.reader_mut().enable_line_continuation();
    }

    /// `#line line [source-string-number]`, after macro replacement (§3.4).
    fn directive_line(&mut self, loc: SourceLoc, args: &[Token]) {
        let errors = self.diags.error_count();
        let tokens = self.expand_list(args.to_vec(), false);
        if self.diags.error_count() != errors || self.aborted {
            return;
        }
        let mut parser = ExprParser::new(&tokens, &self.symbols, loc);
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

    fn is_disabled(&self, name: Symbol) -> bool {
        self.contexts.iter().any(|c| c.macro_name == Some(name))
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
            if in_if && self.text(&t) == "defined" {
                return Some(self.defined(t));
            }
            if !self.macros.contains_key(&t.sym) {
                return Some(t);
            }
            if self.is_disabled(t.sym) {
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
            Some(t) if t.is_identifier() => value = Some(self.macros.contains_key(&t.sym)),
            Some(t) if t.is_punct(Punct::LeftParen) => {
                if let Some(id) = self.next_raw().filter(|t| t.is_identifier()) {
                    if self
                        .next_raw()
                        .is_some_and(|t| t.is_punct(Punct::RightParen))
                    {
                        value = Some(self.macros.contains_key(&id.sym));
                    }
                }
            }
            _ => {}
        }
        let v = value.unwrap_or_else(|| {
            self.error(
                op.loc,
                "'defined' requires an identifier or '( identifier )'",
            );
            false
        });
        number(&mut self.symbols, if v { "1" } else { "0" }, op.loc)
    }

    /// Adds `n` to the tokens produced so far. The sum saturates: on the
    /// 32-bit guest `usize` is 32 bits, and a wrapped total would pass the
    /// check (Task 2 review).
    fn count_expanded(&mut self, n: usize, loc: SourceLoc) -> bool {
        self.expanded_tokens = self.expanded_tokens.saturating_add(n);
        if self.expanded_tokens > MAX_EXPANDED_TOKENS {
            self.limit(
                loc,
                format!("macro expansion produced more than {MAX_EXPANDED_TOKENS} tokens"),
            );
            return false;
        }
        true
    }

    /// Charges a replacement of `n` tokens against the depth and token
    /// limits. It must be called before the replacement is built, so the
    /// budget bounds the memory replacement allocates.
    fn charge(&mut self, n: usize, loc: SourceLoc) -> bool {
        self.enter(loc) && self.count_expanded(n, loc)
    }

    /// Pushes a replacement that [`charge`](Self::charge) has accepted.
    fn push_replacement(&mut self, name: Symbol, mut tokens: Vec<Token>) {
        tokens.reverse();
        self.contexts.push(Context {
            tokens,
            macro_name: Some(name),
            barrier: false,
        });
    }

    /// Replaces the macro `t` names. Returns `t` itself when it is not an
    /// invocation (a function-like macro's name without `(`) and the token
    /// a dynamic macro produces; otherwise pushes the replacement.
    fn replace(&mut self, t: Token, in_if: bool) -> Option<Token> {
        let m = self.macros.get(&t.sym).unwrap();
        let dynamic = match m.dynamic {
            Some(Dynamic::Line) => Some(t.loc.line),
            Some(Dynamic::File) => Some(t.loc.string),
            None => None,
        };
        let (arity, n) = (m.params.as_ref().map(Vec::len), m.body.len());
        if let Some(n) = dynamic {
            return Some(number(&mut self.symbols, &n.to_string(), t.loc));
        }
        let Some(arity) = arity else {
            if !self.charge(n, t.loc) {
                return None;
            }
            let mut body = self.macros[&t.sym].body.to_vec();
            for (i, b) in body.iter_mut().enumerate() {
                b.loc = t.loc;
                if i == 0 {
                    b.leading_space = t.leading_space;
                }
            }
            self.push_replacement(t.sym, body);
            return None;
        };

        // A function-like macro is invoked only when '(' follows. Nothing
        // is copied before that is known: a name alone costs nothing
        // (Task 2 review).
        match self.next_raw() {
            Some(open) if open.is_punct(Punct::LeftParen) => {}
            Some(other) => {
                self.unread(other);
                return Some(t);
            }
            None => return Some(t),
        }
        // Shared handles, so a directive met while the arguments are read
        // cannot change the definition being substituted.
        let m = &self.macros[&t.sym];
        let (body, slots) = (Rc::clone(&m.body), Rc::clone(&m.slots));
        let mut args: Vec<Vec<Token>> = vec![Vec::new()];
        let mut nesting = 0usize;
        let close = loop {
            let Some(a) = self.next_raw() else {
                if !self.aborted {
                    let message = format!("unterminated invocation of macro '{}'", self.quoted(&t));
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
        let arity_ok = if arity == 0 {
            args.len() == 1 && args[0].is_empty()
        } else {
            args.len() == arity
        };
        if !arity_ok {
            let message = format!(
                "macro '{}' takes {} argument(s), {} given",
                self.quoted(&t),
                arity,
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
        // Charge the substituted length before building it: a parameter
        // used many times multiplies its argument (Task 1 review). Every
        // body token costs at least one, an empty argument included, so
        // the budget bounds the work as well as the memory (Task 2
        // review).
        let len = slots.iter().fold(0usize, |n, slot| {
            n.saturating_add(slot.map_or(1, |i| expanded[i as usize].len().max(1)))
        });
        if !self.charge(len, t.loc) {
            return None;
        }
        let mut out = Vec::with_capacity(len);
        for (b, slot) in body.iter().zip(slots.iter()) {
            match *slot {
                Some(i) => {
                    let start = out.len();
                    out.extend(expanded[i as usize].iter().cloned());
                    if let Some(first) = out.get_mut(start) {
                        first.leading_space = b.leading_space;
                    }
                }
                None => {
                    // A replacement-list token is placed where the
                    // invocation ends, so a __LINE__ in it reports that
                    // line (dEQP predefined_macros.line_2).
                    let mut b = *b;
                    b.loc = close.loc;
                    out.push(b);
                }
            }
        }
        if let Some(first) = out.first_mut() {
            first.leading_space = t.leading_space;
        }
        self.push_replacement(t.sym, out);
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
