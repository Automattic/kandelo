//! The semantic checker: GLSL ES 1.00.17 Chapters 4–8 over a parsed
//! [`TranslationUnit`].
//!
//! The checker walks the unit once, in order, as the scoping rules of
//! §4.2 require: a name is visible from the end of its declaration (after
//! its initializer, §4.2.2), a structure from the end of its specifier,
//! and a function from the end of its prototype. It fills the tree's
//! semantic slots in place (each expression's [`TypeId`], each
//! identifier's [`VarId`], each call's [`Target`]) and builds the symbol
//! tables in [`Checked`]: the typed tree plus those tables are the checked
//! IR the linker (Task 4) and the GLSL ES 3.00 emitter (slice 4b) read.
//!
//! This module holds declarations, scopes and the statement walk.
//! Expressions and calls are in `crate::expr`, constant folding in
//! [`crate::fold`], and the jump rules, the sampler-array index limit
//! (Appendix A §5) and the whole-unit rules (no recursion) in
//! `crate::rules`.
//!
//! Errors do not stop the walk: an expression whose checking failed has
//! the error type ([`Type::ERROR`]), which matches anything, so each
//! mistake is reported once. The diagnostics cap
//! ([`crate::log::MAX_DIAGNOSTICS`]) ends the walk early.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::ast::*;
use crate::fold::{MAX_CONSTANT_COMPONENTS, Value, Values};
use crate::log::{Diagnostics, Quoted};
use crate::pp::{
    ExtensionBehavior, ExtensionDirective, Pragma, PragmaKind, STANDARD_DERIVATIVES,
    extension_behavior,
};
use crate::scope::{
    BUILTIN_SCOPE, Entry, Function, GLOBAL_SCOPE, Param, Scopes, Storage, Variable,
};
use crate::source::SourceLoc;
use crate::storage::{BlockLayout, UniformBlock};
use crate::symbol::{Symbol, Symbols};
use crate::types::{Base, Field, PrecisionClass, Sampler, StructDef, Type, TypeTable};
use crate::{Stage, Version};

/// The implementation limits the built-in constants report (§7.4). They
/// equal the values `kandelo-gl` reports through `glGetIntegerv` (plan,
/// "Limits").
pub const MAX_VERTEX_ATTRIBS: i32 = 16;
/// Two below WebGL 2's guaranteed 256 (ES 3.0 Table 6.32): every emitted
/// vertex shader also declares the driver's depth uniform (ruling F11,
/// `emit::DEPTH_UNIFORM`) and its flip uniform (slice 5 ruling G9,
/// `emit::FLIP_UNIFORM`), one vector each, and must still fit. It equals
/// `kgpu_stream::limits::MAX_VERTEX_UNIFORM_VECTORS`.
pub const MAX_VERTEX_UNIFORM_VECTORS: i32 = 254;
pub const MAX_VARYING_VECTORS: i32 = 15;
pub const MAX_VERTEX_TEXTURE_IMAGE_UNITS: i32 = 16;
pub const MAX_COMBINED_TEXTURE_IMAGE_UNITS: i32 = 32;
pub const MAX_TEXTURE_IMAGE_UNITS: i32 = 16;
/// Two below WebGL 2's guaranteed 224 (ES 3.0 Table 6.33): every emitted
/// fragment shader that writes a color also declares the driver's blend
/// uniform (ruling F12, `emit::BLEND_UNIFORM`), and every one its flip
/// uniform (slice 5 ruling G9, `emit::FLIP_UNIFORM`), one vector each,
/// and must still fit. It equals `kgpu_stream::limits::MAX_FRAGMENT_UNIFORM_VECTORS`.
/// The driver's depth uniform, which a fragment shader using
/// `gl_DepthRange` declares, counts within it as a whole vector
/// (`link`).
pub const MAX_FRAGMENT_UNIFORM_VECTORS: i32 = 222;
pub const MAX_DRAW_BUFFERS: i32 = 1;

/// GLSL ES 3.00's built-in constants (GLSL ES 3.00.6 §7.3) where they
/// differ from 1.00's: an OpenGL ES 3.0 context reports exactly ES 3.0's
/// minimums (ES 3.0.6 Table 6.32, 6.33), which WebGL 2 guarantees too.
/// The uniform vectors are ES 3.0's minimums themselves: the renderer
/// must offer the driver's reserved vectors beyond them, and each stage's
/// swizzle uniform (`emit::SWIZZLE_UNIFORMS`), which only shaders an ES
/// 3.0 context compiles declare.
pub const MAX_VERTEX_UNIFORM_VECTORS_300: i32 = 256;
pub const MAX_FRAGMENT_UNIFORM_VECTORS_300: i32 = 224;
pub const MAX_VERTEX_OUTPUT_VECTORS: i32 = 16;
pub const MAX_FRAGMENT_INPUT_VECTORS: i32 = 15;
pub const MAX_DRAW_BUFFERS_300: i32 = 4;
pub const MAX_VERTEX_UNIFORM_BLOCKS: i32 = 12;
pub const MAX_FRAGMENT_UNIFORM_BLOCKS: i32 = 12;
pub const MAX_COMBINED_UNIFORM_BLOCKS: i32 = 24;
/// In bytes.
pub const MAX_UNIFORM_BLOCK_SIZE: i32 = 16384;
pub const MIN_PROGRAM_TEXEL_OFFSET: i32 = -8;
pub const MAX_PROGRAM_TEXEL_OFFSET: i32 = 7;
/// `GL_MAX_TEXTURE_LOD_BIAS` (OpenGL ES 3.0.6 Table 6.30): the smallest
/// limit the WebGL 2 engines report (2026-12: 15 on Chromium and WebKit
/// on macOS, 16 on Firefox, 14 on WebKit in the iOS Simulator), above ES
/// 3.0's minimum of 2. ES 3.0 clamps a lookup's bias to it (§3.8.10), and
/// a renderer's own limit may be larger, so the emitter clamps each bias
/// argument to it (`emit`) and the reported value is the bias that
/// applies; a smaller limit would clamp sooner, so the executor requires
/// this one of the renderer (`kgpu_stream::limits::MAX_TEXTURE_LOD_BIAS`,
/// which a kandelo-gl test ties to this value). Programs rely on more
/// than the minimum: dEQP's mipmap cases bias by 4.
pub const MAX_TEXTURE_LOD_BIAS: f32 = 14.0;
/// Transform feedback's limits (OpenGL ES 3.0.6 Table 6.36), which the
/// linker checks a program's captured varyings against: ES 3.0's minimums,
/// which an OpenGL ES 3.0 context reports and WebGL 2 guarantees too. They
/// equal `kgpu_stream::limits`' (a kandelo-gl test ties them).
pub const MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS: i32 = 64;
pub const MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS: i32 = 4;
pub const MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS: i32 = 4;

/// The checked IR of one shader, beside its typed tree.
#[derive(Clone, Debug)]
pub struct Checked {
    pub types: TypeTable,
    /// Every variable: the built-ins first, then the unit's declarations
    /// in order. [`VarId`] indexes it.
    pub variables: Vec<Variable>,
    /// Every user function signature. [`Target::Function`] indexes it.
    pub functions: Vec<Function>,
    /// `#pragma STDGL invariant(all)` was given (§4.6.1).
    pub invariant_all: bool,
    /// The built-in function overloads the unit calls
    /// ([`crate::builtins::BUILTINS`] indices).
    pub builtins_used: BTreeSet<u32>,
    /// GLSL ES 3.00's uniform blocks, in declaration order.
    pub blocks: Vec<UniformBlock>,
    /// The language version the unit's `#version` line chose.
    pub version: Version,
}

impl Checked {
    /// Whether uniform block `index` is active (OpenGL ES 3.0.6 §2.12.6):
    /// a `shared` or `std140` block always is, even when no member is
    /// used, since its layout is fixed whatever the shader reads; a
    /// `packed` one only when the shader uses a member.
    pub fn block_active(&self, index: usize) -> bool {
        self.blocks[index].packing != crate::storage::Packing::Packed
            || self
                .variables
                .iter()
                .any(|x| x.used && x.block == Some(index as u32))
    }
}

/// The loop index of a `for` loop of the form Appendix A §4 describes,
/// while its body is checked.
pub(crate) struct LoopIndex {
    pub(crate) var: VarId,
    /// The body assigns it or passes it as an out or inout argument.
    pub(crate) modified: bool,
    /// Where the body indexes a sampler array with an expression that
    /// uses it: errors if the body modifies it.
    pub(crate) sampler_indexes: Vec<SourceLoc>,
}

/// What a built-in special variable is to the invariance rules.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Special {
    Output,
    Input,
    /// `gl_FrontFacing`, which may not be declared invariant (§4.6.4).
    FrontFacing,
}

pub(crate) struct Checker<'a> {
    pub(crate) stage: Stage,
    pub(crate) version: Version,
    pub(crate) symbols: &'a mut Symbols,
    pub(crate) diags: &'a mut Diagnostics,
    pub(crate) types: TypeTable,
    pub(crate) vars: Vec<Variable>,
    pub(crate) funcs: Vec<Function>,
    /// The user function overloads of each name, by parameter types
    /// (§6.1: signatures differ in parameter types only).
    pub(crate) func_names: BTreeMap<Symbol, BTreeMap<Vec<Type>, u32>>,
    /// Components constant folding has created ([`crate::fold`]).
    pub(crate) fold_spent: usize,
    /// The folding budget ran out, and that was reported.
    pub(crate) fold_exhausted: bool,
    pub(crate) scopes: Scopes,
    /// The function whose body is being checked.
    pub(crate) current_fn: Option<u32>,
    /// Loops enclosing the statement being checked.
    pub(crate) loops: u32,
    /// The loop indices (Appendix A §4) of the enclosing `for` loops
    /// whose bodies are being checked.
    pub(crate) loop_indices: Vec<LoopIndex>,
    pub(crate) builtins_used: BTreeSet<u32>,
    /// The first static write of each built-in variable written.
    pub(crate) builtin_writes: Vec<(VarId, SourceLoc)>,
    specials: Vec<(VarId, Special)>,
    main: Symbol,
    /// `GL_OES_standard_derivatives` is enabled (plan ruling F4):
    /// `Some(true)` when its behavior is `warn`, so each use warns.
    pub(crate) derivatives: Option<bool>,
    /// The `switch` statements enclosing the statement being checked.
    pub(crate) switches: u32,
    /// GLSL ES 3.00: the uniform blocks so far.
    pub(crate) blocks: Vec<UniformBlock>,
    /// GLSL ES 3.00: the block layout `layout(...) uniform;` set last.
    pub(crate) block_default: BlockLayout,
    /// GLSL ES 3.00: the locations fragment outputs take.
    pub(crate) output_locations: BTreeSet<u32>,
    /// GLSL ES 3.00: the fragment outputs declared without a location.
    unlocated_outputs: Vec<Name>,
    /// GLSL ES 3.00: every fragment output declared.
    outputs: u32,
}

/// Checks `unit`, whose preprocessing gave `pragmas` and the extension
/// `directives`. Returns `None` when an error was reported.
pub fn check(
    unit: &mut TranslationUnit,
    pragmas: &[Pragma],
    directives: &[ExtensionDirective],
    diags: &mut Diagnostics,
) -> Option<Checked> {
    let errors = diags.error_count();
    let TranslationUnit {
        stage,
        version,
        decls,
        symbols,
    } = unit;
    let main = symbols.intern("main");
    let derivatives = match extension_behavior(directives, symbols, STANDARD_DERIVATIVES) {
        ExtensionBehavior::Disable => None,
        ExtensionBehavior::Warn => Some(true),
        ExtensionBehavior::Enable | ExtensionBehavior::Require => Some(false),
    };
    let mut c = Checker {
        stage: *stage,
        version: *version,
        symbols,
        diags,
        types: TypeTable::new(),
        vars: Vec::new(),
        funcs: Vec::new(),
        func_names: BTreeMap::new(),
        fold_spent: 0,
        fold_exhausted: false,
        scopes: Scopes::new(),
        current_fn: None,
        loops: 0,
        loop_indices: Vec::new(),
        builtins_used: BTreeSet::new(),
        builtin_writes: Vec::new(),
        specials: Vec::new(),
        main,
        derivatives,
        switches: 0,
        blocks: Vec::new(),
        block_default: BlockLayout::default(),
        output_locations: BTreeSet::new(),
        unlocated_outputs: Vec::new(),
        outputs: 0,
    };
    c.declare_builtins();
    let mut end = SourceLoc::default();
    for d in decls.iter_mut() {
        if c.diags.full() {
            break;
        }
        match d {
            ExternalDeclaration::Function(f) => {
                end = f.prototype.loc;
                c.function_definition(f);
            }
            ExternalDeclaration::Declaration(d) => {
                end = d.loc;
                c.declaration(d);
            }
        }
    }
    let invariant_all = c.apply_pragmas(pragmas);
    c.finish(end);
    if c.diags.error_count() != errors {
        return None;
    }
    Some(Checked {
        types: c.types,
        variables: c.vars,
        functions: c.funcs,
        invariant_all,
        builtins_used: c.builtins_used,
        blocks: c.blocks,
        version: c.version,
    })
}

impl Checker<'_> {
    // ---- Diagnostics ----------------------------------------------------

    pub(crate) fn error(&mut self, loc: SourceLoc, message: impl Into<String>) {
        self.diags.error(loc, message);
    }

    /// A name, quoted and capped for a message.
    pub(crate) fn quote(&self, sym: Symbol) -> String {
        format!("'{}'", Quoted(&self.symbols[sym]))
    }

    pub(crate) fn type_name(&self, ty: Type) -> String {
        format!("'{}'", self.types.name(ty, self.symbols))
    }

    // ---- Built-ins (Chapter 7) ------------------------------------------

    fn builtin_var(
        &mut self,
        name: &str,
        ty: Type,
        precision: Option<Precision>,
        storage: Storage,
        read_only: bool,
    ) -> VarId {
        let sym = self.symbols.intern(name);
        let mut v = Variable::new(sym, ty, storage, SourceLoc::default());
        v.precision = precision;
        v.read_only = read_only;
        v.builtin = true;
        v.global = true;
        let id = VarId(self.vars.len() as u32);
        self.vars.push(v);
        let declared = self
            .scopes
            .declare_in(BUILTIN_SCOPE, sym, Entry::Variable(id));
        debug_assert!(declared.is_ok());
        id
    }

    fn declare_builtins(&mut self) {
        use Precision::*;
        use PrecisionClass as P;
        // §4.5.3: the predeclared default precisions.
        if self.stage == Stage::Vertex {
            self.scopes.set_builtin_precision(P::Float, High);
            self.scopes.set_builtin_precision(P::Int, High);
        } else {
            self.scopes.set_builtin_precision(P::Int, Medium);
        }
        self.scopes
            .set_builtin_precision(P::Sampler(Sampler::S2D), Low);
        self.scopes
            .set_builtin_precision(P::Sampler(Sampler::CUBE), Low);
        if self.version == Version::V300 {
            self.declare_builtins_300();
            self.declare_depth_range();
            return;
        }
        // GL_OES_EGL_image_external's changes to §4.5.3.
        self.scopes
            .set_builtin_precision(P::Sampler(Sampler::EXTERNAL), Low);

        let vec4 = Type::basic(BasicType::VEC4);
        // §7.1, §7.2.
        let specials: &[(&str, Type, Option<Precision>, bool, Special)] = match self.stage {
            Stage::Vertex => &[
                ("gl_Position", vec4, Some(High), false, Special::Output),
                (
                    "gl_PointSize",
                    Type::FLOAT,
                    Some(Medium),
                    false,
                    Special::Output,
                ),
            ],
            Stage::Fragment => &[
                ("gl_FragCoord", vec4, Some(Medium), true, Special::Input),
                (
                    "gl_FrontFacing",
                    Type::BOOL,
                    None,
                    true,
                    Special::FrontFacing,
                ),
                ("gl_FragColor", vec4, Some(Medium), false, Special::Output),
                (
                    "gl_FragData",
                    Type {
                        base: vec4.base,
                        array: Some(MAX_DRAW_BUFFERS as u32),
                    },
                    Some(Medium),
                    false,
                    Special::Output,
                ),
                (
                    "gl_PointCoord",
                    Type::basic(BasicType::VEC2),
                    Some(Medium),
                    true,
                    Special::Input,
                ),
            ],
        };
        for (name, ty, p, ro, kind) in specials {
            let id = self.builtin_var(name, *ty, *p, Storage::Special, *ro);
            self.specials.push((id, *kind));
        }
        // §7.4.
        for (name, value) in [
            ("gl_MaxVertexAttribs", MAX_VERTEX_ATTRIBS),
            ("gl_MaxVertexUniformVectors", MAX_VERTEX_UNIFORM_VECTORS),
            ("gl_MaxVaryingVectors", MAX_VARYING_VECTORS),
            (
                "gl_MaxVertexTextureImageUnits",
                MAX_VERTEX_TEXTURE_IMAGE_UNITS,
            ),
            (
                "gl_MaxCombinedTextureImageUnits",
                MAX_COMBINED_TEXTURE_IMAGE_UNITS,
            ),
            ("gl_MaxTextureImageUnits", MAX_TEXTURE_IMAGE_UNITS),
            ("gl_MaxFragmentUniformVectors", MAX_FRAGMENT_UNIFORM_VECTORS),
            ("gl_MaxDrawBuffers", MAX_DRAW_BUFFERS),
        ] {
            let id = self.builtin_var(name, Type::INT, Some(Medium), Storage::Const, true);
            self.vars[id.0 as usize].value = Some(Values::from([Value::Int(value)]));
        }
        self.declare_depth_range();
    }

    /// GLSL ES 3.00's built-in variables (§7.1, §7.2) and constants
    /// (§7.3). The default precisions are 1.00's (§4.5.3).
    fn declare_builtins_300(&mut self) {
        use Precision::*;
        let vec4 = Type::basic(BasicType::VEC4);
        let specials: &[(&str, Type, Option<Precision>, bool, Special)] = match self.stage {
            Stage::Vertex => &[
                ("gl_VertexID", Type::INT, Some(High), true, Special::Input),
                ("gl_InstanceID", Type::INT, Some(High), true, Special::Input),
                ("gl_Position", vec4, Some(High), false, Special::Output),
                (
                    "gl_PointSize",
                    Type::FLOAT,
                    Some(High),
                    false,
                    Special::Output,
                ),
            ],
            Stage::Fragment => &[
                ("gl_FragCoord", vec4, Some(Medium), true, Special::Input),
                (
                    "gl_FrontFacing",
                    Type::BOOL,
                    None,
                    true,
                    Special::FrontFacing,
                ),
                (
                    "gl_FragDepth",
                    Type::FLOAT,
                    Some(High),
                    false,
                    Special::Output,
                ),
                (
                    "gl_PointCoord",
                    Type::basic(BasicType::VEC2),
                    Some(Medium),
                    true,
                    Special::Input,
                ),
            ],
        };
        for (name, ty, p, ro, kind) in specials {
            let id = self.builtin_var(name, *ty, *p, Storage::Special, *ro);
            self.specials.push((id, *kind));
        }
        for (name, value) in [
            ("gl_MaxVertexAttribs", MAX_VERTEX_ATTRIBS),
            ("gl_MaxVertexUniformVectors", MAX_VERTEX_UNIFORM_VECTORS_300),
            ("gl_MaxVertexOutputVectors", MAX_VERTEX_OUTPUT_VECTORS),
            ("gl_MaxFragmentInputVectors", MAX_FRAGMENT_INPUT_VECTORS),
            (
                "gl_MaxVertexTextureImageUnits",
                MAX_VERTEX_TEXTURE_IMAGE_UNITS,
            ),
            (
                "gl_MaxCombinedTextureImageUnits",
                MAX_COMBINED_TEXTURE_IMAGE_UNITS,
            ),
            ("gl_MaxTextureImageUnits", MAX_TEXTURE_IMAGE_UNITS),
            (
                "gl_MaxFragmentUniformVectors",
                MAX_FRAGMENT_UNIFORM_VECTORS_300,
            ),
            ("gl_MaxDrawBuffers", MAX_DRAW_BUFFERS_300),
            ("gl_MinProgramTexelOffset", MIN_PROGRAM_TEXEL_OFFSET),
            ("gl_MaxProgramTexelOffset", MAX_PROGRAM_TEXEL_OFFSET),
        ] {
            let id = self.builtin_var(name, Type::INT, Some(Medium), Storage::Const, true);
            self.vars[id.0 as usize].value = Some(Values::from([Value::Int(value)]));
        }
    }

    /// §7.5 (3.00 §7.4): the depth range uniform and its structure, highp
    /// in both stages (this implementation supports highp fragment
    /// precision, §4.5.4).
    fn declare_depth_range(&mut self) {
        use Precision::*;
        let fields = ["near", "far", "diff"]
            .iter()
            .map(|n| Field {
                name: self.symbols.intern(n),
                ty: Type::FLOAT,
                precision: Some(High),
            })
            .collect();
        let name = self.symbols.intern("gl_DepthRangeParameters");
        let sid = self.types.add_struct(StructDef {
            name: Some(name),
            fields,
            loc: SourceLoc::default(),
        });
        let declared = self
            .scopes
            .declare_in(BUILTIN_SCOPE, name, Entry::Struct(sid));
        debug_assert!(declared.is_ok());
        self.builtin_var(
            "gl_DepthRange",
            Type::of(Base::Struct(sid)),
            None,
            Storage::Uniform,
            true,
        );
    }

    // ---- Types ----------------------------------------------------------

    /// The type a specifier names. `context` names where a structure
    /// definition would be, when one is not allowed there.
    pub(crate) fn specified_type(
        &mut self,
        spec: &mut TypeSpecifier,
        context: Option<&str>,
    ) -> Type {
        let loc = spec.loc;
        match &mut spec.kind {
            TypeKind::Basic(b) => Type::basic(*b),
            TypeKind::Named(name) => match self.scopes.lookup(name.sym) {
                Some((Entry::Struct(id), _)) => Type::of(Base::Struct(id)),
                Some(_) => {
                    // A block name names no type (§4.3.7).
                    let message = format!("{} is not a type", self.quote(name.sym));
                    self.error(name.loc, message);
                    Type::ERROR
                }
                None => {
                    let message = format!("undeclared type {}", self.quote(name.sym));
                    self.error(name.loc, message);
                    Type::ERROR
                }
            },
            TypeKind::Struct(s) => {
                if let Some(context) = context {
                    let message =
                        format!("a structure cannot be defined in {context} (§4.1.8, §6.1.1)");
                    self.error(loc, message);
                    return Type::ERROR;
                }
                self.struct_specifier(s)
            }
        }
    }

    /// Declares a structure (§4.1.8) and returns its type.
    fn struct_specifier(&mut self, s: &mut StructSpecifier) -> Type {
        let mut fields: Vec<Field> = Vec::new();
        let mut names = BTreeSet::new();
        for field in &mut s.fields {
            let ty = self.specified_type(&mut field.ty, Some("another structure"));
            let spec_array = self.spec_array(&mut field.ty);
            if ty.base == Base::Void {
                self.error(field.ty.loc, "a structure field cannot be void");
            }
            let precision = self.precision_of(ty, field.ty.precision, field.ty.loc);
            for d in &mut field.declarators {
                let Some(ty) = self.with_arrays(ty, spec_array, d.array_size.as_mut(), d.name.loc)
                else {
                    continue;
                };
                if !names.insert(d.name.sym) {
                    let message = format!(
                        "field {} is declared twice in one structure (§4.1.8)",
                        self.quote(d.name.sym)
                    );
                    self.error(d.name.loc, message);
                    continue;
                }
                fields.push(Field {
                    name: d.name.sym,
                    ty,
                    precision,
                });
            }
        }
        let id = self.types.add_struct(StructDef {
            name: s.name.map(|n| n.sym),
            fields,
            loc: s.loc,
        });
        s.id = Some(id);
        // The name is visible from the end of the specifier (§4.2.2).
        if let Some(name) = s.name {
            self.declare_name(name, Entry::Struct(id));
        }
        Type::of(Base::Struct(id))
    }

    /// Declares `name` in the innermost scope, reporting a redeclaration
    /// (§4.2.7). Returns whether it was declared.
    pub(crate) fn declare_name(&mut self, name: Name, entry: Entry) -> bool {
        match self.scopes.declare(name.sym, entry) {
            Ok(()) => true,
            Err(old) => {
                let what = match old {
                    Entry::Variable(_) => "a variable",
                    Entry::Struct(_) => "a structure",
                    Entry::Functions => "a function",
                    Entry::Block(_) => "a uniform block",
                };
                let message = format!(
                    "redefinition of {}: it is already {what} in this scope (§4.2.7)",
                    self.quote(name.sym)
                );
                self.error(name.loc, message);
                false
            }
        }
    }

    /// The precision of a declaration of type `ty` (§4.5.2, §4.5.3): the
    /// explicit qualifier, or the default in scope. A qualifier on a type
    /// without precision, or a float declaration in a fragment shader with
    /// no default float precision, is an error.
    pub(crate) fn precision_of(
        &mut self,
        ty: Type,
        explicit: Option<Precision>,
        loc: SourceLoc,
    ) -> Option<Precision> {
        if ty.is_error() {
            return explicit;
        }
        let Some(class) = ty.precision_class() else {
            if explicit.is_some() {
                let message = format!(
                    "a precision qualifier applies only to float, int and sampler types, not {} \
                     (§4.5.2)",
                    self.type_name(ty)
                );
                self.error(loc, message);
            }
            return None;
        };
        if explicit.is_some() {
            return explicit;
        }
        match self.scopes.default_precision(class) {
            Some(p) => Some(p),
            None if class == PrecisionClass::Float => {
                self.error(
                    loc,
                    "no precision specified, and the fragment language has no default float \
                     precision (§4.5.3)",
                );
                None
            }
            None => {
                let message = format!(
                    "no precision specified for {}, and it has no default precision (§4.5.3)",
                    self.type_name(ty.element())
                );
                self.error(loc, message);
                None
            }
        }
    }

    /// GLSL ES 3.00: the array size a type specifier gives (`float[2]`),
    /// `Some(None)` for `[]`, whose size an initializer gives.
    pub(crate) fn spec_array(&mut self, spec: &mut TypeSpecifier) -> Option<Option<u32>> {
        match &mut spec.array_size {
            None => None,
            Some(ArraySize::Sized(e)) => Some(Some(self.array_size(e))),
            Some(ArraySize::Unsized(_)) => Some(None),
        }
    }

    /// `base` made an array by its type specifier's size (`spec`) or a
    /// declarator's, which must not both be given (GLSL ES 3.00 has no
    /// arrays of arrays, §4.1.9) and must be sized. `None` after an error.
    pub(crate) fn with_arrays(
        &mut self,
        base: Type,
        spec: Option<Option<u32>>,
        declarator: Option<&mut ArraySize>,
        loc: SourceLoc,
    ) -> Option<Type> {
        let size = match (spec, declarator) {
            (Some(_), Some(_)) => {
                self.error(loc, "an array of arrays is not allowed (§4.1.9)");
                return None;
            }
            (Some(Some(n)), None) => n,
            (Some(None), None) => {
                self.error(
                    loc,
                    "an array declared without a size needs an initializer (§4.1.9)",
                );
                return None;
            }
            (None, Some(size)) => self.sized_array(size),
            (None, None) => return Some(base),
        };
        Some(base.array_of(size))
    }

    /// An array size that must be given: `[ ]` is an error.
    pub(crate) fn sized_array(&mut self, size: &mut ArraySize) -> u32 {
        match size {
            ArraySize::Sized(e) => self.array_size(e),
            ArraySize::Unsized(loc) => {
                let loc = *loc;
                self.error(
                    loc,
                    "an array declared without a size needs an initializer (§4.1.9)",
                );
                1
            }
        }
    }

    /// An array size: an integral constant expression greater than zero
    /// (§4.1.9). An invalid size reports an error and counts as 1.
    pub(crate) fn array_size(&mut self, e: &mut Expr) -> u32 {
        let ty = self.expr(e);
        if ty.is_error() {
            return 1;
        }
        let integral = ty == Type::INT || (self.version == Version::V300 && ty == Type::UINT);
        if !integral {
            let message = format!(
                "an array size must be an integral constant expression, not {} (§4.1.9)",
                self.type_name(ty)
            );
            self.error(e.loc, message);
            return 1;
        }
        match self.constant(e).as_deref() {
            Some([v])
                if v.as_integer()
                    .is_some_and(|n| n > 0 && n <= i64::from(i32::MAX)) =>
            {
                v.as_integer().unwrap() as u32
            }
            Some(_) => {
                self.error(e.loc, "an array size must be greater than zero (§4.1.9)");
                1
            }
            None => {
                self.error(
                    e.loc,
                    "an array size must be an integral constant expression (§4.1.9)",
                );
                1
            }
        }
    }

    // ---- Declarations ---------------------------------------------------

    /// A declaration at global scope or, from a statement, in a function.
    pub(crate) fn declaration(&mut self, d: &mut Declaration) {
        let global = self.scopes.depth() == GLOBAL_SCOPE;
        match &mut d.kind {
            DeclarationKind::Precision {
                precision,
                ty,
                ty_loc,
            } => {
                let class = match ty {
                    TypeKind::Basic(BasicType::FLOAT) => Some(PrecisionClass::Float),
                    TypeKind::Basic(BasicType::INT) => Some(PrecisionClass::Int),
                    TypeKind::Basic(BasicType::Sampler(s)) => Some(PrecisionClass::Sampler(*s)),
                    _ => None,
                };
                match class {
                    Some(class) => self.scopes.set_default_precision(class, *precision),
                    None if self.version == Version::V300 => self.error(
                        *ty_loc,
                        "a default precision statement takes float, int or a sampler type \
                         (§4.5.3)",
                    ),
                    None => self.error(
                        *ty_loc,
                        "a default precision statement takes float, int, sampler2D, samplerCube \
                         or, with GL_OES_EGL_image_external, samplerExternalOES (§4.5.3)",
                    ),
                }
            }
            DeclarationKind::Prototype(p) => {
                if !global {
                    self.error(
                        p.loc,
                        "a function can be declared only at global scope (§4.2.6)",
                    );
                    return;
                }
                p.func = self.function_prototype(p, false);
            }
            DeclarationKind::Variables(v) => match &mut v.head {
                DeclarationHead::Invariant(loc) => {
                    let loc = *loc;
                    self.invariant_redeclaration(loc, &v.declarators, global)
                }
                DeclarationHead::Type(t) => {
                    let loc = d.loc;
                    self.variables(t, &mut v.declarators, global, loc)
                }
            },
            DeclarationKind::Block(b) => {
                let loc = d.loc;
                self.interface_block(b, global, loc);
            }
            DeclarationKind::Default(q) => self.default_layout(q, global),
        }
    }

    /// `invariant a, b;` (§4.6.1).
    fn invariant_redeclaration(&mut self, loc: SourceLoc, names: &[Declarator], global: bool) {
        if !global {
            self.error(loc, "'invariant' can be used only at global scope (§4.6.1)");
            return;
        }
        for d in names {
            let name = d.name;
            let Some((Entry::Variable(id), _)) = self.scopes.lookup(name.sym) else {
                let message = format!(
                    "'invariant' names {}, which is not a declared variable (§4.6.1)",
                    self.quote(name.sym)
                );
                self.error(name.loc, message);
                continue;
            };
            let v = &self.vars[id.0 as usize];
            let special = self
                .specials
                .iter()
                .find(|(s, _)| *s == id)
                .map(|(_, k)| *k);
            let allowed = match special {
                Some(Special::FrontFacing) => {
                    self.error(
                        name.loc,
                        "gl_FrontFacing cannot be declared invariant (§4.6.4)",
                    );
                    continue;
                }
                Some(Special::Input) if self.version == Version::V300 => false,
                Some(_) => true,
                None => match self.version {
                    Version::V100 => v.storage == Storage::Varying,
                    // §4.6.1: outputs only.
                    Version::V300 => {
                        (v.storage == Storage::Varying && self.stage == Stage::Vertex)
                            || v.storage == Storage::Output
                    }
                },
            };
            if !allowed {
                let can = match self.version {
                    Version::V100 => "only varyings and built-in special variables can",
                    Version::V300 => "only outputs can",
                };
                let message = format!(
                    "{} cannot be declared invariant: {can} (§4.6.1)",
                    self.quote(name.sym)
                );
                self.error(name.loc, message);
                continue;
            }
            if v.used {
                let message = format!(
                    "{} must be declared invariant before it is used (§4.6.1)",
                    self.quote(name.sym)
                );
                self.error(name.loc, message);
                continue;
            }
            self.vars[id.0 as usize].invariant = true;
        }
    }

    /// `fully_specified_type declarator, ... ;`.
    fn variables(
        &mut self,
        t: &mut FullySpecifiedType,
        declarators: &mut [Declarator],
        global: bool,
        loc: SourceLoc,
    ) {
        if self.version == Version::V300 {
            self.variables_300(t, declarators, global);
            return;
        }
        let errors = self.diags.error_count();
        let base_ty = self.specified_type(&mut t.ty, None);
        let qualifier = t.qualifier.as_ref().map(|q| (q.kind, q.loc));
        let storage = match qualifier.map(|q| q.0) {
            None => Storage::Temporary,
            Some(Some(StorageQualifier::Const)) => Storage::Const,
            Some(Some(StorageQualifier::Attribute)) => Storage::Attribute,
            Some(Some(StorageQualifier::Varying | StorageQualifier::InvariantVarying)) => {
                Storage::Varying
            }
            Some(Some(StorageQualifier::Uniform)) => Storage::Uniform,
            // GLSL ES 1.00 has no `in` and `out` qualifiers.
            Some(None | Some(StorageQualifier::In | StorageQualifier::Out)) => unreachable!(),
        };
        let invariant = qualifier.is_some_and(|q| q.0 == Some(StorageQualifier::InvariantVarying));
        let qloc = qualifier.map_or(loc, |q| q.1);

        // Qualifiers by scope and stage (§4.3).
        if !global && !matches!(storage, Storage::Temporary | Storage::Const) {
            let what = match storage {
                Storage::Attribute => "an attribute (§4.3.3)",
                Storage::Uniform => "a uniform (§4.3.4)",
                _ => "a varying (§4.3.5)",
            };
            self.error(
                qloc,
                format!("a local variable can only be const; {what} must be global"),
            );
            return;
        }
        if storage == Storage::Attribute && self.stage != Stage::Vertex {
            self.error(
                qloc,
                "attributes can be declared only in a vertex shader (§4.3.3)",
            );
            return;
        }
        let ty = base_ty;
        if declarators.is_empty() {
            // `struct S { ... };` or `float;`: a type, no variable.
            return;
        }
        if !ty.is_error() {
            if let Some(message) = self.storage_type_error(storage, ty) {
                self.error(t.ty.loc, message);
                return;
            }
        }
        let precision = self.precision_of(ty, t.ty.precision, t.ty.loc);
        if self.diags.error_count() != errors {
            return;
        }

        for d in declarators.iter_mut() {
            let ty = match &mut d.array_size {
                Some(size) => {
                    let n = self.sized_array(size);
                    ty.array_of(n)
                }
                None => ty,
            };
            if ty.is_array() {
                let refused = match storage {
                    Storage::Attribute => Some("an attribute cannot be an array (§4.3.3)"),
                    Storage::Const => Some("a const variable cannot be an array (§4.3.2)"),
                    _ => None,
                };
                if let Some(message) = refused {
                    self.error(d.name.loc, message);
                    continue;
                }
            }
            if storage == Storage::Const && self.types.contains_array(ty) && !ty.is_array() {
                self.error(
                    d.name.loc,
                    "a structure containing an array cannot be const (§4.3.2)",
                );
                continue;
            }
            let mut value = None;
            let mut folded = None;
            match &mut d.initializer {
                Some(init) => {
                    if let Some(message) = match storage {
                        Storage::Attribute => Some("an attribute cannot have an initializer"),
                        Storage::Uniform => Some("a uniform cannot have an initializer"),
                        Storage::Varying => Some("a varying cannot have an initializer"),
                        _ => None,
                    } {
                        self.error(init.loc, format!("{message} (§4.3)"));
                        continue;
                    }
                    folded = self.initializer(ty, true, init, storage, global).1;
                    if storage == Storage::Const {
                        value = folded.clone();
                    }
                }
                None if storage == Storage::Const => {
                    let message = format!(
                        "const variable {} must be initialized (§4.3.2)",
                        self.quote(d.name.sym)
                    );
                    self.error(d.name.loc, message);
                    continue;
                }
                None => {}
            }
            let mut v = Variable::new(d.name.sym, ty, storage, d.name.loc);
            v.precision = precision;
            v.global = global;
            v.invariant = invariant;
            v.value = value;
            v.read_only = match storage {
                Storage::Const | Storage::Attribute | Storage::Uniform => true,
                Storage::Varying => self.stage == Stage::Fragment,
                _ => false,
            };
            let id = VarId(self.vars.len() as u32);
            if self.declare_name(d.name, Entry::Variable(id)) {
                self.vars.push(v);
                d.var = id;
                d.value = folded;
            }
        }
    }

    /// A GLSL ES 3.00 `fully_specified_type declarator, ... ;`.
    fn variables_300(
        &mut self,
        t: &mut FullySpecifiedType,
        declarators: &mut [Declarator],
        global: bool,
    ) {
        let errors = self.diags.error_count();
        let base_ty = self.specified_type(&mut t.ty, None);
        let spec_array = self.spec_array(&mut t.ty);
        let Some(q) = self.qualifiers_300(t.qualifier.as_ref(), global) else {
            return;
        };
        if declarators.is_empty() {
            // `struct S { ... };` or `float;`: a type, no variable. An
            // array type without a size has nothing to take one from.
            if spec_array == Some(None) {
                self.error(
                    t.ty.loc,
                    "an array declared without a size needs a name and an initializer (§4.1.9)",
                );
            }
            return;
        }
        if base_ty.base == Base::Void {
            self.error(t.ty.loc, "a variable cannot be void");
            return;
        }
        let precision = self.precision_of(base_ty, t.ty.precision, t.ty.loc);
        if self.diags.error_count() != errors {
            return;
        }
        for d in declarators.iter_mut() {
            let errors = self.diags.error_count();
            let no_size = matches!(spec_array, Some(None))
                || matches!(d.array_size, Some(ArraySize::Unsized(_)));
            let mut ty = if no_size {
                if spec_array.is_some() && d.array_size.is_some() {
                    self.error(d.name.loc, "an array of arrays is not allowed (§4.1.9)");
                    continue;
                }
                base_ty
            } else {
                match self.with_arrays(base_ty, spec_array, d.array_size.as_mut(), d.name.loc) {
                    Some(ty) => ty,
                    None => continue,
                }
            };
            let mut value = None;
            let mut folded = None;
            match &mut d.initializer {
                Some(init) => {
                    if !matches!(q.storage, Storage::Temporary | Storage::Const) {
                        self.error(
                            init.loc,
                            "only const and unqualified variables can have an initializer (§4.3)",
                        );
                        continue;
                    }
                    let (init_ty, v) = self.initializer(ty, !no_size, init, q.storage, global);
                    if init_ty.is_error() {
                        continue;
                    }
                    ty = init_ty;
                    folded = v;
                    if q.storage == Storage::Const {
                        value = folded.clone();
                    }
                }
                None if no_size => {
                    self.error(
                        d.name.loc,
                        "an array declared without a size needs an initializer (§4.1.9)",
                    );
                    continue;
                }
                None if q.storage == Storage::Const => {
                    let message = format!(
                        "const variable {} must be initialized (§4.3.2)",
                        self.quote(d.name.sym)
                    );
                    self.error(d.name.loc, message);
                    continue;
                }
                None => {}
            }
            if let Some(message) = self.storage_type_error_300(&q, ty) {
                self.error(t.ty.loc, message);
                continue;
            }
            if q.storage == Storage::Output {
                self.outputs += 1;
                match q.location {
                    Some(_) => self.fragment_output_location(d.name, ty, q.location),
                    None => self.unlocated_outputs.push(d.name),
                }
            }
            if self.diags.error_count() != errors {
                continue;
            }
            let mut v = Variable::new(d.name.sym, ty, q.storage, d.name.loc);
            v.precision = precision;
            v.global = global;
            v.invariant = q.invariant;
            v.interpolation = q.interpolation;
            v.centroid = q.centroid;
            v.location = q.location;
            v.value = value;
            v.read_only = match q.storage {
                Storage::Const | Storage::Attribute | Storage::Uniform => true,
                Storage::Varying => self.stage == Stage::Fragment,
                _ => false,
            };
            let id = VarId(self.vars.len() as u32);
            if self.declare_name(d.name, Entry::Variable(id)) {
                self.vars.push(v);
                d.var = id;
                d.value = folded;
            }
        }
    }

    /// GLSL ES 3.00 §4.3.8.2: with more than one fragment output, each
    /// needs a location; one alone takes location 0.
    fn fragment_output_rule(&mut self) {
        if self.outputs > 1 {
            for name in core::mem::take(&mut self.unlocated_outputs) {
                let message = format!(
                    "fragment output {} needs a layout(location = n): a shader with more than \
                     one output must give every output a location (§4.3.8.2)",
                    self.quote(name.sym)
                );
                self.error(name.loc, message);
            }
        }
    }

    /// Why a variable of `storage` cannot have type `ty`, if it cannot.
    fn storage_type_error(&self, storage: Storage, ty: Type) -> Option<String> {
        if ty.base == Base::Void {
            return Some(String::from("a variable cannot be void"));
        }
        let float_like = matches!(
            ty.base,
            Base::Scalar(crate::types::Scalar::Float)
                | Base::Vector(crate::types::Scalar::Float, _)
                | Base::Matrix(..)
        );
        let name = self.type_name(ty);
        match storage {
            Storage::Attribute if !float_like => Some(format!(
                "an attribute can only be float, vec2, vec3, vec4, mat2, mat3 or mat4, not \
                 {name} (§4.3.3)"
            )),
            Storage::Varying if !float_like => Some(format!(
                "a varying can only be float, vec2, vec3, vec4, mat2, mat3 or mat4, or an array \
                 of them, not {name} (§4.3.5)"
            )),
            Storage::Uniform => None,
            _ if self.types.contains_sampler(ty) => Some(format!(
                "{name} contains a sampler, so it can only be a uniform or a function parameter \
                 (§4.1.7)"
            )),
            _ => None,
        }
    }

    /// Checks a variable's initializer against its type; an array declared
    /// without a size (`sized` false) takes the initializer's. Returns the
    /// variable's type and the constant value of a const or global
    /// variable's initializer, which must be a constant expression.
    fn initializer(
        &mut self,
        mut ty: Type,
        sized: bool,
        init: &mut Expr,
        storage: Storage,
        global: bool,
    ) -> (Type, Option<Values>) {
        let init_ty = self.expr(init);
        if init_ty.is_error() || ty.is_error() {
            return (Type::ERROR, None);
        }
        if !sized && init_ty.is_array() && init_ty.element() == ty.element() {
            ty = init_ty;
        }
        if init_ty != ty || !sized && !ty.is_array() {
            let message = format!(
                "cannot initialize a variable of type {} with a value of type {} (no implicit \
                 conversions, §5.8)",
                self.type_name(ty),
                self.type_name(init_ty)
            );
            self.error(init.loc, message);
            return (Type::ERROR, None);
        }
        if storage == Storage::Const || global {
            let components = self.types.components(ty);
            if components > MAX_CONSTANT_COMPONENTS {
                let message = format!(
                    "a constant of type {} has {components} components, more than the limit of \
                     {MAX_CONSTANT_COMPONENTS} (implementation limit)",
                    self.type_name(ty)
                );
                self.error(init.loc, message);
                return (ty, None);
            }
            let value = self.constant(init);
            if value.is_none() {
                let message = if storage == Storage::Const {
                    "a const variable's initializer must be a constant expression (§4.3.2)"
                } else {
                    "a global variable's initializer must be a constant expression (§4.3)"
                };
                self.error(init.loc, message);
            }
            return (ty, value);
        }
        (ty, None)
    }

    // ---- Functions ------------------------------------------------------

    /// Declares the function a prototype names (§6.1, §4.2.7). Returns its
    /// index, or `None` if the declaration was refused.
    fn function_prototype(&mut self, p: &mut FunctionPrototype, defining: bool) -> Option<u32> {
        let errors = self.diags.error_count();
        // The return type (§6.1, §6.1.1).
        if let Some(q) = &p.return_type.qualifier {
            let q = q.loc;
            self.error(
                q,
                "a function's return type can take only a precision qualifier (§6.1.1)",
            );
        }
        let ret = self.specified_type(&mut p.return_type.ty, Some("a function's return type"));
        let ret_array = self.spec_array(&mut p.return_type.ty);
        let ret_loc = p.return_type.ty.loc;
        let ret = self
            .with_arrays(ret, ret_array, None, ret_loc)
            .unwrap_or(Type::ERROR);
        // GLSL ES 3.00 returns arrays (§6.1); 1.00 does not.
        if self.version == Version::V100 && self.types.contains_array(ret) {
            self.error(
                p.return_type.ty.loc,
                "a function cannot return an array or a structure containing one (§6.1)",
            );
        } else if self.types.contains_sampler(ret) {
            self.error(
                p.return_type.ty.loc,
                "a function cannot return a sampler (§4.1.7)",
            );
        }
        let ret_precision =
            self.precision_of(ret, p.return_type.ty.precision, p.return_type.ty.loc);

        // The parameters (§6.1.1). `f(void)` has none.
        let void_list = p.params.len() == 1
            && matches!(p.params[0].ty.kind, TypeKind::Basic(BasicType::Void))
            && p.params[0].name.is_none()
            && p.params[0].array_size.is_none()
            && p.params[0].qualifier.is_none()
            && p.params[0].direction.is_none();
        let mut params = Vec::new();
        if !void_list {
            for param in &mut p.params {
                if let Some(param) = self.parameter(param) {
                    params.push(param);
                }
            }
        }
        if self.diags.error_count() != errors {
            return None;
        }

        let name = p.name;
        // main (§6.1): `void main()` and no other signature.
        if name.sym == self.main && (ret != Type::VOID || !params.is_empty()) {
            self.error(
                p.loc,
                "main must be declared 'void main()' and cannot be overloaded (§6.1)",
            );
            return None;
        }
        let types: Vec<Type> = params.iter().map(|q| q.ty).collect();
        if self.redeclares_builtin(name, &types) {
            return None;
        }
        match self.scopes.in_current(name.sym) {
            Some(Entry::Functions) => {}
            Some(_) => {
                self.declare_name(name, Entry::Functions);
                return None;
            }
            None => {
                self.declare_name(name, Entry::Functions);
            }
        }
        let overloads = self.func_names.entry(name.sym).or_default();
        let existing = overloads.get(&types).copied();
        let Some(index) = existing else {
            let index = self.funcs.len() as u32;
            overloads.insert(types, index);
            self.funcs.push(Function {
                name: name.sym,
                params,
                ret,
                ret_precision,
                defined: defining,
                prototyped: !defining,
                calls: Vec::new(),
                loc: p.loc,
            });
            return Some(index);
        };
        // A second declaration of one signature: at most one prototype and
        // one definition, which agree (§4.2.7, §6.1).
        let f = &self.funcs[index as usize];
        let mismatch = if f.ret != ret {
            Some("return type")
        } else if f
            .params
            .iter()
            .zip(&params)
            .any(|(a, b)| a.direction != b.direction)
        {
            Some("parameter qualifiers (in, out, inout)")
        } else if f
            .params
            .iter()
            .zip(&params)
            .any(|(a, b)| a.is_const != b.is_const)
        {
            Some("parameter const qualifiers")
        } else {
            None
        };
        // GLSL ES 1.00 (§4.2.7) allows one prototype per function; 3.00
        // (§6.1) lets a function be declared any number of times.
        let repeated = if defining {
            f.defined
        } else {
            f.prototyped && self.version == Version::V100
        };
        if let Some(what) = mismatch {
            let message = format!(
                "{} is declared again with different {what} (§6.1)",
                self.quote(name.sym)
            );
            self.error(name.loc, message);
            return None;
        }
        if repeated {
            let message = if defining {
                format!("redefinition of function {} (§4.2.7)", self.quote(name.sym))
            } else {
                format!(
                    "function {} is already declared by a prototype (§4.2.7)",
                    self.quote(name.sym)
                )
            };
            self.error(name.loc, message);
            return None;
        }
        let f = &mut self.funcs[index as usize];
        if defining {
            f.defined = true;
            // The definition's parameter names are the ones in scope.
            f.params = params;
            f.loc = p.loc;
        } else {
            f.prototyped = true;
        }
        Some(index)
    }

    /// One parameter declaration (§6.1, §6.1.1).
    fn parameter(&mut self, p: &mut Parameter) -> Option<Param> {
        let errors = self.diags.error_count();
        let is_const = match &p.qualifier {
            None => false,
            Some(Qualifier {
                kind: Some(StorageQualifier::Const),
                ..
            }) => true,
            Some(q) => {
                let loc = q.loc;
                self.error(
                    loc,
                    "a function parameter can take only the const storage qualifier (§4.3)",
                );
                false
            }
        };
        let direction = p.direction.unwrap_or(ParameterDirection::In);
        if is_const && direction != ParameterDirection::In {
            self.error(p.loc, "a const parameter cannot be out or inout (§6.1.1)");
        }
        let ty = self.specified_type(&mut p.ty, Some("a parameter declaration"));
        if ty.base == Base::Void {
            self.error(p.ty.loc, "a parameter cannot be void (§6.1)");
        }
        let spec_array = self.spec_array(&mut p.ty);
        let ty = self
            .with_arrays(ty, spec_array, p.array_size.as_mut(), p.loc)
            .unwrap_or(Type::ERROR);
        if direction != ParameterDirection::In && self.types.contains_sampler(ty) {
            self.error(
                p.loc,
                "a sampler cannot be an out or inout parameter (§4.1.7)",
            );
        }
        let precision = self.precision_of(ty, p.ty.precision, p.ty.loc);
        if self.diags.error_count() != errors {
            return None;
        }
        Some(Param {
            ty,
            precision,
            direction,
            is_const,
            name: p.name.map(|n| n.sym),
        })
    }

    fn function_definition(&mut self, f: &mut FunctionDefinition) {
        let index = self.function_prototype(&mut f.prototype, true);
        f.prototype.func = index;
        // The parameters' scope (§4.2.2).
        self.scopes.push();
        if let Some(index) = index {
            let params = self.funcs[index as usize].params.clone();
            for (param, decl) in params.iter().zip(&mut f.prototype.params) {
                let (Some(sym), Some(name)) = (param.name, decl.name) else {
                    continue;
                };
                let storage = if param.is_const {
                    Storage::Const
                } else {
                    Storage::Parameter(param.direction)
                };
                let mut v = Variable::new(sym, param.ty, storage, name.loc);
                v.precision = param.precision;
                v.read_only = param.is_const;
                let id = VarId(self.vars.len() as u32);
                if self.declare_name(name, Entry::Variable(id)) {
                    self.vars.push(v);
                    decl.var = id;
                }
            }
        }
        self.current_fn = index;
        // "A function body has a scope nested inside the function's
        // definition" (§4.2.2), so a local may hide a parameter (dEQP
        // scoping.valid.local_variable_hides_function_parameter).
        self.scopes.push();
        self.block_contents(&mut f.body);
        self.scopes.pop();
        self.current_fn = None;
        self.scopes.pop();
    }

    // ---- Statements -----------------------------------------------------

    /// A block's statements in the current scope.
    pub(crate) fn block_contents(&mut self, b: &mut Block) {
        for s in &mut b.stmts {
            if self.diags.full() {
                return;
            }
            self.statement(s);
        }
    }

    /// A statement that is its own scope: an `if` branch or a `do` body
    /// (`statement_with_scope`). A compound statement there opens no
    /// further scope.
    fn scoped(&mut self, s: &mut Stmt) {
        self.scopes.push();
        self.unscoped(s);
        self.scopes.pop();
    }

    /// A statement in the current scope: a `for` or `while` body shares
    /// the scope of the loop's init statement and condition, as dEQP's
    /// scoping cases (redeclare_for_init_statement_variable and the like)
    /// and glslang read §4.2.2 and §6.3.
    fn unscoped(&mut self, s: &mut Stmt) {
        match &mut s.kind {
            StmtKind::Compound(b) => self.block_contents(b),
            _ => self.statement(s),
        }
    }

    pub(crate) fn statement(&mut self, s: &mut Stmt) {
        match &mut s.kind {
            StmtKind::Compound(b) => {
                if b.new_scope {
                    self.scopes.push();
                    self.block_contents(b);
                    self.scopes.pop();
                } else {
                    self.block_contents(b);
                }
            }
            StmtKind::Declaration(d) => self.declaration(d),
            StmtKind::Expr(e) => {
                self.expr(e);
            }
            StmtKind::Empty => {}
            StmtKind::If {
                branches,
                else_branch,
            } => {
                for b in branches {
                    self.condition_expr(&mut b.condition, "an if");
                    self.scoped(&mut b.body);
                }
                if let Some(e) = else_branch {
                    self.scoped(e);
                }
            }
            StmtKind::While { condition, body } => {
                self.scopes.push();
                self.condition(condition, "a while loop");
                self.loops += 1;
                self.unscoped(body);
                self.loops -= 1;
                self.scopes.pop();
            }
            StmtKind::DoWhile { body, condition } => {
                self.loops += 1;
                self.scoped(body);
                self.loops -= 1;
                self.condition_expr(condition, "a do-while loop");
            }
            StmtKind::For {
                init,
                condition,
                step,
                body,
            } => {
                self.scopes.push();
                self.statement(init);
                if let Some(c) = condition {
                    self.condition(c, "a for loop");
                }
                if let Some(e) = step {
                    self.expr(e);
                }
                // GLSL ES 3.00 indexes sampler arrays only with constant
                // expressions, so loop indices matter only in 1.00.
                let index = match self.version {
                    Version::V100 => self.loop_index(init, condition.as_deref(), step.as_deref()),
                    Version::V300 => None,
                };
                if let Some(var) = index {
                    self.loop_indices.push(LoopIndex {
                        var,
                        modified: false,
                        sampler_indexes: Vec::new(),
                    });
                }
                self.loops += 1;
                self.unscoped(body);
                self.loops -= 1;
                if index.is_some() {
                    self.end_loop_index();
                }
                self.scopes.pop();
            }
            StmtKind::Continue | StmtKind::Break | StmtKind::Discard => {
                self.jump(s);
            }
            StmtKind::Switch { selector, body } => self.switch(selector, body),
            StmtKind::Case(_) | StmtKind::Default => {
                self.error(
                    s.loc,
                    "a case or default label can appear only directly in a switch statement \
                     (§6.2)",
                );
            }
            StmtKind::Return(value) => {
                if let Some(e) = value {
                    self.expr(e);
                }
                self.jump(s);
            }
        }
    }

    /// A loop's condition: a boolean expression, or a declaration of an
    /// initialized boolean variable (§6.3).
    fn condition(&mut self, c: &mut Condition, what: &str) {
        match c {
            Condition::Expr(e) => self.condition_expr(e, what),
            Condition::Declaration {
                ty,
                name,
                initializer,
                var,
            } => {
                let mut declarators = [Declarator {
                    name: *name,
                    var: VarId::NONE,
                    value: None,
                    array_size: None,
                    initializer: Some(alloc::boxed::Box::new(core::mem::replace(
                        initializer,
                        Expr {
                            kind: ExprKind::BoolConstant(false),
                            loc: name.loc,
                            depth: 0,
                            ty: TypeId::NONE,
                        },
                    ))),
                }];
                let loc = ty.ty.loc;
                self.variables(ty, &mut declarators, false, loc);
                let [d] = declarators;
                *var = d.var;
                *initializer = *d.initializer.unwrap();
                let declared = matches!(
                    self.scopes.in_current(name.sym),
                    Some(Entry::Variable(id)) if self.vars[id.0 as usize].loc == name.loc
                );
                if declared {
                    let Some(Entry::Variable(id)) = self.scopes.in_current(name.sym) else {
                        unreachable!()
                    };
                    let vty = self.vars[id.0 as usize].ty;
                    if vty != Type::BOOL && !vty.is_error() {
                        let message = format!(
                            "the condition of {what} must be a boolean, not {} (§6.3)",
                            self.type_name(vty)
                        );
                        self.error(name.loc, message);
                    }
                }
            }
        }
    }

    // ---- Pragmas and the end of the unit --------------------------------

    /// `#pragma STDGL invariant(all)` (§4.6.1): every output is invariant.
    /// After the first declaration the set is undefined; this
    /// implementation still makes every output invariant, and warns.
    fn apply_pragmas(&mut self, pragmas: &[Pragma]) -> bool {
        let mut all = false;
        for p in pragmas {
            if p.kind == PragmaKind::InvariantAll {
                all = true;
                if p.token_index != 0 {
                    self.diags.warning(
                        p.loc,
                        "'#pragma STDGL invariant(all)' after declarations leaves the set of \
                         invariant outputs undefined (§4.6.1); all outputs are made invariant",
                    );
                }
            }
        }
        if all {
            let vertex = self.stage == Stage::Vertex;
            for (id, kind) in self.specials.clone() {
                if kind == Special::Output {
                    self.vars[id.0 as usize].invariant = true;
                }
            }
            if vertex {
                for v in &mut self.vars {
                    if v.storage == Storage::Varying {
                        v.invariant = true;
                    }
                }
            }
        }
        all
    }

    fn finish(&mut self, end: SourceLoc) {
        let main_defined = self
            .func_names
            .get(&self.main)
            .is_some_and(|fs| fs.values().any(|&i| self.funcs[i as usize].defined));
        if !main_defined && !self.diags.full() {
            self.error(end, "the shader does not define 'void main()' (§6.1)");
        }
        if self.version == Version::V300 {
            self.fragment_output_rule();
        }
        self.finish_rules();
    }
}

#[cfg(test)]
#[path = "check_tests.rs"]
mod tests;
