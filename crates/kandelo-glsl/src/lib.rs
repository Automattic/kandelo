//! kandelo-glsl: the GLSL ES 1.00 front end of Kandelo's GL driver.
//!
//! `kandelo-gl` decides compile status, link status, info logs and program
//! reflection itself, from this model, without asking the device (plan
//! docs/plans/2026-11-28-rust-gpu-slice4a-plan.md). The authority is the
//! OpenGL ES Shading Language 1.00.17 specification.
//!
//! The front end runs in phases (§3.3). [`check_shader`] and [`compile`]
//! run the first three over one shader; [`link`] runs the last over a
//! program:
//!
//! 1. [`preprocess`]: source strings to preprocessing tokens, directives,
//!    macro expansion (§3.1–§3.5). Tokens carry interned spellings
//!    ([`Symbols`]) and own no heap memory.
//! 2. [`parse`]: the tokens to an [`ast::TranslationUnit`] by the grammar
//!    of Chapter 9, after the lexical rules of [`lex`] (keywords and
//!    reserved words of §3.7, identifiers, constants). Nesting is bounded
//!    by [`MAX_NESTING`].
//! 3. [`check`](check::check): the semantic rules of Chapters 4–8 (the
//!    whole language, with Appendix A's limit only on indexing sampler
//!    arrays), which fill the tree's types and name resolutions and
//!    build the symbol tables ([`check::Checked`]). [`compile`] returns
//!    the status, the info log and this checked IR as a
//!    [`CompiledShader`].
//! 4. [`link`]: a vertex and a fragment shader to a [`LinkedProgram`]:
//!    the link status and log, and the reflection `glGetActive*` and
//!    `glGet*Location` answer from ([`reflect`]), with uniforms and
//!    varyings packed by Appendix A §7 ([`pack`]). A program that links
//!    is also emitted as the GLSL ES 3.00 that WebGL 2 compiles
//!    ([`emit`]), with the map from the driver's attribute and uniform
//!    locations to the emitted names.
//!
//! The crate is `no_std` + `alloc` so it builds for the Kandelo guest
//! target inside `libkandelo_gl.a`; native `cargo test` runs it over dEQP's
//! shader corpus (`tests/deqp_corpus.rs`).
#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod ast;
pub mod builtins;
pub mod check;
pub mod emit;
mod expr;
pub mod fold;
mod fold_builtin;
pub mod layout;
pub mod lex;
pub mod link;
pub mod log;
pub mod pack;
pub mod parse;
pub mod pp;
pub mod reflect;
mod rules;
pub mod scope;
pub mod source;
pub mod storage;
pub mod symbol;
pub mod types;

pub use emit::{
    BLEND_UNIFORM, DEPTH_UNIFORM, Emitted, FLIP_UNIFORM, POINT_SIZE_RANGE, SWIZZLE_IDENTITY,
    SWIZZLE_UNIFORMS, SWIZZLE_VECTORS, emit, pack_swizzles, swizzle_code,
};
pub use link::{
    Feedback, FeedbackVarying, FragOutput, LinkInput, LinkedProgram, LinkedVarying, SpecialUses,
    link,
};
pub use log::{Diagnostic, Diagnostics, Severity};
pub use parse::{MAX_NESTING, parse};
pub use pp::token::{Punct, Token, TokenKind};
pub use pp::{
    ExtensionBehavior, ExtensionDirective, MAX_CONDITIONAL_NESTING, MAX_EXPANDED_TOKENS,
    MAX_MACRO_EXPANSION_DEPTH, Pragma, PragmaKind, Preprocessed, preprocess,
};
pub use reflect::{ActiveAttrib, ActiveBlock, ActiveUniform, AttribAlias, BlockPlace};
pub use source::SourceLoc;
pub use symbol::{Symbol, Symbols};

/// A GLSL ES language version (`#version`, §3.4). A shader without a
/// `#version` line is GLSL ES 1.00; `#version 300 es` makes it 3.00, which
/// only an OpenGL ES 3.0 context compiles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Version {
    V100,
    V300,
}

impl Version {
    /// `__VERSION__`.
    pub fn number(self) -> u32 {
        match self {
            Version::V100 => 100,
            Version::V300 => 300,
        }
    }
}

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
    /// The last phase that exists: [`check_shader`] runs every phase
    /// before it, and [`link`] runs this one.
    pub const IMPLEMENTED: Phase = Phase::Link;

    pub fn name(self) -> &'static str {
        match self {
            Phase::Preprocess => "preprocess",
            Phase::Parse => "parse",
            Phase::Semantic => "semantic",
            Phase::Link => "link",
        }
    }
}

/// What the per-shader phases decided about one shader.
#[derive(Debug)]
pub struct ShaderCheck {
    /// The phase that reported an error, if any did.
    pub failed: Option<Phase>,
    pub diagnostics: Diagnostics,
}

/// Runs the per-shader phases (preprocess, parse, semantic) over one
/// shader's source strings, stopping at the first that reports an error.
/// `max` is the newest version the context accepts, as for [`compile`].
pub fn check_shader(stage: Stage, max: Version, sources: &[&str]) -> ShaderCheck {
    let c = compile(stage, max, sources);
    ShaderCheck {
        failed: c.failed,
        diagnostics: c.diagnostics,
    }
}

/// A compiled shader (`glCompileShader`): its status, its info log and,
/// when it compiled, the checked IR.
#[derive(Debug)]
pub struct CompiledShader {
    pub stage: Stage,
    /// The language version of its `#version` line (1.00 when the
    /// shader did not get that far).
    pub version: Version,
    /// The newest version the compiling context accepts ([`compile`]'s
    /// `max`): [`Version::V300`] for an OpenGL ES 3.0 context, whose
    /// textures have a swizzle the emitter applies (`emit`), whatever
    /// the shader's own version.
    pub context: Version,
    /// The phase that reported an error, if any did.
    pub failed: Option<Phase>,
    pub diagnostics: Diagnostics,
    /// The typed tree, when the shader compiled.
    pub unit: Option<ast::TranslationUnit>,
    /// The symbol tables, when the shader compiled.
    pub checked: Option<check::Checked>,
}

/// Compiles one shader's source strings: preprocess, parse and check.
/// `max` is the newest language version the caller's context accepts:
/// [`Version::V100`] for an OpenGL ES 2.0 context, [`Version::V300`] for
/// 3.0. A shader of a newer version fails to compile.
pub fn compile(stage: Stage, max: Version, sources: &[&str]) -> CompiledShader {
    let mut diagnostics = Diagnostics::new();
    let mut unit = None;
    let mut checked = None;
    let mut version = Version::V100;
    let failed = match preprocess(stage, max, sources, &mut diagnostics) {
        None => Some(Phase::Preprocess),
        Some(pp) => match {
            version = pp.version;
            // GL_OES_EGL_image_external's keyword exists where the shader
            // enables it.
            let external =
                pp::extension_behavior(&pp.extensions, &pp.symbols, pp::EGL_IMAGE_EXTERNAL)
                    != ExtensionBehavior::Disable;
            parse::parse_with(
                stage,
                pp.version,
                pp.tokens,
                pp.symbols,
                external,
                &mut diagnostics,
            )
        } {
            None => Some(Phase::Parse),
            Some(mut tu) => {
                match check::check(&mut tu, &pp.pragmas, &pp.extensions, &mut diagnostics) {
                    None => Some(Phase::Semantic),
                    Some(c) => {
                        unit = Some(tu);
                        checked = Some(c);
                        None
                    }
                }
            }
        },
    };
    CompiledShader {
        stage,
        version,
        context: max,
        failed,
        diagnostics,
        unit,
        checked,
    }
}

// kandelo-gl keeps compiled shaders and linked programs in driver state
// that threads share behind its lock.
const _: () = {
    const fn send<T: Send + Sync>() {}
    send::<CompiledShader>();
    send::<LinkedProgram>();
};

impl CompiledShader {
    /// `GL_COMPILE_STATUS`.
    pub fn ok(&self) -> bool {
        self.failed.is_none()
    }

    /// The info log.
    pub fn log(&self) -> alloc::string::String {
        self.diagnostics.log()
    }

    /// A spelling of the unit.
    pub fn name(&self, sym: Symbol) -> &str {
        match &self.unit {
            Some(u) => &u.symbols[sym],
            None => "",
        }
    }

    fn globals(&self, storage: scope::Storage) -> impl Iterator<Item = &scope::Variable> {
        self.checked
            .iter()
            .flat_map(|c| c.variables.iter())
            .filter(move |v| v.global && v.storage == storage)
    }

    /// The uniforms the shader declares, and the built-in uniforms
    /// (`gl_DepthRange`, §7.5), with their types, precisions and static
    /// use.
    pub fn uniforms(&self) -> impl Iterator<Item = &scope::Variable> {
        self.globals(scope::Storage::Uniform)
    }

    /// The attributes a vertex shader declares (§4.3.3).
    pub fn attributes(&self) -> impl Iterator<Item = &scope::Variable> {
        self.globals(scope::Storage::Attribute)
    }

    /// The varyings the shader declares (§4.3.5).
    pub fn varyings(&self) -> impl Iterator<Item = &scope::Variable> {
        self.globals(scope::Storage::Varying)
    }

    /// The built-in special variables of the shader's stage (§7.1, §7.2).
    pub fn special_variables(&self) -> impl Iterator<Item = &scope::Variable> {
        self.globals(scope::Storage::Special)
    }

    /// Whether the shader statically uses the global variable `name`, a
    /// built-in one included: whether it refers to it anywhere after
    /// preprocessing (§4.3.4, §4.3.5).
    pub fn statically_used(&self, name: &str) -> bool {
        self.checked.iter().any(|c| {
            c.variables
                .iter()
                .any(|v| v.global && v.used && self.name(v.name) == name)
        })
    }
}
