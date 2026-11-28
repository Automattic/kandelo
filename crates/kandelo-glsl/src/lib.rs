//! kandelo-glsl: the GLSL ES 1.00 front end of Kandelo's GL driver.
//!
//! `kandelo-gl` decides compile status, link status, info logs and program
//! reflection itself, from this model, without asking the device (plan
//! docs/plans/2026-11-28-rust-gpu-slice4a-plan.md). The authority is the
//! OpenGL ES Shading Language 1.00.17 specification.
//!
//! The front end runs in phases (§3.3). This crate implements them one
//! slice task at a time; [`Phase::IMPLEMENTED`] names the last one that
//! exists, and [`check_shader`] runs every implemented phase:
//!
//! 1. [`preprocess`]: source strings to preprocessing tokens, directives,
//!    macro expansion (§3.1–§3.5). Tokens carry interned spellings
//!    ([`Symbols`]) and own no heap memory.
//! 2. [`parse`]: the tokens to an [`ast::TranslationUnit`] by the grammar
//!    of Chapter 9, after the lexical rules of [`lex`] (keywords and
//!    reserved words of §3.7, identifiers, constants). Nesting is bounded
//!    by [`MAX_NESTING`].
//!
//! The crate is `no_std` + `alloc` so it builds for the Kandelo guest
//! target inside `libkandelo_gl.a`; native `cargo test` runs it over dEQP's
//! shader corpus (`tests/deqp_corpus.rs`).
#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod ast;
pub mod lex;
pub mod log;
pub mod parse;
pub mod pp;
pub mod source;
pub mod symbol;

pub use log::{Diagnostic, Diagnostics, Severity};
pub use parse::{MAX_NESTING, parse};
pub use pp::token::{Punct, Token, TokenKind};
pub use pp::{
    ExtensionBehavior, ExtensionDirective, MAX_CONDITIONAL_NESTING, MAX_EXPANDED_TOKENS,
    MAX_MACRO_EXPANSION_DEPTH, Pragma, PragmaKind, Preprocessed, preprocess,
};
pub use source::SourceLoc;
pub use symbol::{Symbol, Symbols};

/// The shader stage a compilation unit belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Vertex,
    Fragment,
}

/// The front end's phases, in the order they run. A later slice task adds
/// the code for each; [`Phase::IMPLEMENTED`] is the last one present.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Phase {
    Preprocess,
    Parse,
    Semantic,
    Link,
}

impl Phase {
    /// The last phase [`check_shader`] runs.
    pub const IMPLEMENTED: Phase = Phase::Parse;

    pub fn name(self) -> &'static str {
        match self {
            Phase::Preprocess => "preprocess",
            Phase::Parse => "parse",
            Phase::Semantic => "semantic",
            Phase::Link => "link",
        }
    }
}

/// What the implemented phases decided about one shader.
#[derive(Debug)]
pub struct ShaderCheck {
    /// The phase that reported an error, if any did.
    pub failed: Option<Phase>,
    pub diagnostics: Diagnostics,
}

/// Runs every implemented phase over one shader's source strings, stopping
/// at the first phase that reports an error.
pub fn check_shader(stage: Stage, sources: &[&str]) -> ShaderCheck {
    let mut diagnostics = Diagnostics::new();
    let failed = match preprocess(stage, sources, &mut diagnostics) {
        None => Some(Phase::Preprocess),
        Some(pp) => match parse(stage, pp.tokens, pp.symbols, &mut diagnostics) {
            None => Some(Phase::Parse),
            Some(_) => None,
        },
    };
    ShaderCheck {
        failed,
        diagnostics,
    }
}
