//! One shader's emission: its header, declarations, functions and
//! statements. Expressions are in [`super::expr`].

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;
use core::fmt::Write;

use super::Attributes;
use super::names::LongNames;
use crate::ast::*;
use crate::{Stage, Version};
use crate::check::Checked;
use crate::fold::Value;
use crate::scope::{Storage, Variable};
use crate::types::{Base, Dim, StructId, Type};

/// How the fragment shader's output is written.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FragOut {
    None,
    /// `gl_FragColor` is the variable `_gFragColor`, written to the output
    /// `_gFragOut` by the wrapper `main`.
    Color,
    /// `gl_FragData` is the temporary `_gFragData`, copied to the output
    /// `_gFragOut` by the wrapper `main`.
    Data,
    /// GLSL ES 3.00's own outputs: each is a plain variable, copied by
    /// the wrapper `main` to `_gOut<location>`, the output declared at
    /// its location.
    Outputs,
}

/// A forwarder function: what WebGL 2 refuses as an operand of `,` or a
/// result of `?:` (void, an array, a structure holding one) as a call.
/// Each is written once per shader, before the first function using it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Forward {
    /// `lowp int _gw<n>(<f's parameters>)`: calls the void user function
    /// `f` and returns 0.
    Void(u32),
    /// `lowp int _ga<n>(out T d, T v)`: stores `v` in `d` and returns 0.
    Assign(Type, Option<Precision>),
    /// `T _gq<n>(lowp int d, T v)`: returns `v`, after its caller has
    /// evaluated `d`.
    Seq(Type, Option<Precision>),
}

pub(super) struct Emitter<'a> {
    pub(super) stage: Stage,
    pub(super) unit: &'a TranslationUnit,
    pub(super) c: &'a Checked,
    pub(super) long: &'a LongNames,
    pub(super) attributes: &'a Attributes,
    /// Names of variables that are not `_k` + their name, by increasing
    /// variable.
    var_names: Vec<(VarId, String)>,
    /// Each structure's emitted name.
    struct_names: Vec<String>,
    /// Structures defined by an earlier, identical one (global anonymous
    /// structures with the same fields), which share its definition.
    struct_shared: Vec<bool>,
    /// The functions `main` reaches.
    reachable: Vec<bool>,
    frag: FragOut,
    /// Temporaries made so far (`_gt<n>`, `_gp<n>`).
    temps: u32,
    /// Helper functions made so far (`_gh<n>`).
    pub(super) helpers: u32,
    /// The most deeply nested structure defined so far, and its depth.
    deepest: Option<(u32, StructId)>,
    /// Forwarders made so far, numbered by position (`_gw<n>`, `_ga<n>`,
    /// `_gq<n>`).
    pub(super) forwarders: Vec<Forward>,
    /// Declarations the statement being emitted needs before it: the
    /// temporaries its expressions use.
    pub(super) pre: String,
    /// Helper functions the function being emitted calls, and the
    /// structures it defines, written before it.
    pub(super) helper_text: String,
    indent: usize,
    /// Whether the text names the built-in `gl_DepthRangeParameters` as a
    /// type or builds a value of it (`_gsgl_DepthRangeParameters`), so the
    /// header must define it.
    depth_struct: Cell<bool>,
    /// Whether the stage applies texture swizzle (an OpenGL ES 3.0
    /// context compiled it; see the module documentation of [`super`]).
    pub(super) swizzle: bool,
    /// The index of each sampler-holding uniform's first sampler element
    /// ([`sampler_roots`]).
    sampler_bases: BTreeMap<VarId, u64>,
    /// The `_gSwz` overloads the text calls, by [`SWZ_TYPES`] bit.
    pub(super) swizzles: u8,
}

/// The result types of the `_gSwz` overloads: what a lookup returns, the
/// type its swizzle selects among, and the 0 and 1 of that type. A shadow
/// lookup's float is `(r, 0, 0, 1)` swizzled, of which only the first
/// component is returned (OpenGL ES 3.0.6 §3.9.2.1).
pub(super) const SWZ_TYPES: [(&str, &str, &str, &str); 4] = [
    ("vec4", "float", "0.0", "1.0"),
    ("ivec4", "int", "0", "1"),
    ("uvec4", "uint", "0u", "1u"),
    ("float", "float", "0.0", "1.0"),
];

/// The uniforms of a stage whose types hold samplers and that the stage
/// uses (and so declares), in declaration order: the stage's sampler
/// elements are indexed through them in turn, each uniform's in its
/// type's leaf order. The linker counts the same elements against the
/// stage's texture image units, so there are at most 16.
pub(super) fn sampler_roots(c: &Checked) -> impl Iterator<Item = (VarId, &Variable)> + '_ {
    c.variables.iter().enumerate().filter_map(move |(i, v)| {
        let root = v.global && !v.builtin && v.used && v.storage == Storage::Uniform && c.types.contains_sampler(v.ty);
        root.then_some((VarId(i as u32), v))
    })
}

/// `gl_DepthRangeParameters` (GLSL ES 1.00 §7.5) as the emitter defines
/// it, filled from the driver's depth uniform (ruling F11).
pub(super) const DEPTH_STRUCT: &str = "_gsgl_DepthRangeParameters";

/// The most deeply nested structure a shader's emitted text defines.
pub(crate) struct Nesting {
    pub(crate) depth: u32,
    /// The structure's source name, if it has one.
    pub(crate) name: Option<String>,
    pub(crate) loc: crate::source::SourceLoc,
}

/// The built-in outputs a program's transform feedback captures, which
/// the vertex wrapper copies into hidden outputs before it changes them
/// (`super::XFB_POSITION`, `super::XFB_POINT_SIZE`).
#[derive(Clone, Copy, Default)]
pub(super) struct Capture {
    pub(super) position: bool,
    pub(super) point_size: bool,
}

/// Emits one shader, and reports its most deeply nested structure and
/// whether it declares its swizzle uniform. `context` is the newest
/// version the context that compiled it accepts; `capture` applies to a
/// vertex shader only.
pub(super) fn emit(
    stage: Stage,
    context: Version,
    unit: &TranslationUnit,
    c: &Checked,
    long: &LongNames,
    attributes: &Attributes,
    capture: Capture,
) -> (String, Option<Nesting>, bool) {
    let mut e = Emitter {
        stage,
        unit,
        c,
        long,
        attributes,
        var_names: Vec::new(),
        struct_names: Vec::new(),
        struct_shared: Vec::new(),
        reachable: Vec::new(),
        frag: FragOut::None,
        temps: 0,
        helpers: 0,
        deepest: None,
        forwarders: Vec::new(),
        pre: String::new(),
        helper_text: String::new(),
        indent: 0,
        depth_struct: Cell::new(false),
        swizzle: context == Version::V300,
        sampler_bases: BTreeMap::new(),
        swizzles: 0,
    };
    e.plan();
    let mut out = String::from("#version 300 es\n");
    e.header(&mut out);
    let header_end = out.len();
    for d in &unit.decls {
        match d {
            ExternalDeclaration::Function(f) => e.function(f, &mut out),
            ExternalDeclaration::Declaration(d) => e.global(d, &mut out),
        }
    }
    let color = match e.frag {
        FragOut::None | FragOut::Outputs => None,
        FragOut::Color => Some("_gFragColor"),
        FragOut::Data => Some("_gFragData[0]"),
    };
    if e.frag == FragOut::Outputs {
        e.output_main(&mut out);
    }
    if let Some(color) = color {
        // Ruling F12: the driver folds a constant source RGB factor WebGL
        // refuses into _gBlendSrc and blends with ONE (else it holds 1s).
        // GL clamps the color to [0, 1] before blending into a fixed-point
        // color buffer (§4.1.8) and not into a floating-point one
        // (GL_EXT_color_buffer_half_float §3.8.2, §4.1.6), so the bounds
        // are the draw target's, in _gFlip.zw: clamp, then scale, is the
        // source term GL blends.
        let _ = write!(
            out,
            "void main() {{\n  _kmain();\n  _gFragOut = clamp({color}, {f}.z, {f}.w) * {};\n}}\n",
            super::BLEND_UNIFORM,
            f = super::FLIP_UNIFORM,
        );
    }
    if stage == Stage::Vertex {
        // Ruling F11: with GLES's near past far, the driver sends WebGL the
        // range ordered and _gDepth.w = -1. Negating clip z maps z_c/w_c
        // to window z (f - n)/2 * z + (n + f)/2 with GLES's n and f
        // (§2.12.1); clipping (§2.12) is symmetric in z.
        // Transform feedback captures what the shader wrote (OpenGL ES
        // 3.0.6 §2.15.2), so a captured built-in is copied before the flips
        // and the clamp below change it.
        if capture.position {
            let _ = write!(out, "out highp vec4 {};\n", super::XFB_POSITION);
        }
        if capture.point_size {
            let _ = write!(out, "out highp float {};\n", super::XFB_POINT_SIZE);
        }
        out.push_str("void main() {\n  _kmain();\n");
        if capture.position {
            let _ = write!(out, "  {} = gl_Position;\n", super::XFB_POSITION);
        }
        if capture.point_size {
            let _ = write!(out, "  {} = gl_PointSize;\n", super::XFB_POINT_SIZE);
        }
        let _ = write!(out, "  gl_Position.z *= {}.w;\n", super::DEPTH_UNIFORM);
        // Slice 5 ruling G9: a window surface is drawn y-flipped, as its
        // DRM buffer is stored top row first (`FLIP_UNIFORM`).
        let _ = write!(out, "  gl_Position.y *= {}.x;\n", super::FLIP_UNIFORM);
        // GLES 2.0.25 §3.3: the point size is clamped to the range the
        // driver reports, which the renderer's own may exceed.
        if e.uses_builtin("gl_PointSize") {
            let [lo, hi] = super::POINT_SIZE_RANGE;
            let _ = write!(out, "  gl_PointSize = clamp(gl_PointSize, {lo:?}, {hi:?});\n");
        }
        out.push_str("}\n");
    }
    if e.swizzles != 0 {
        let text = e.swizzle_header();
        out.insert_str(header_end, &text);
    }
    if e.depth_struct.get() {
        out.insert_str(
            header_end,
            &format!(
                "struct {DEPTH_STRUCT} {{\n  highp float near;\n  highp float far;\n  highp float diff;\n}};\n"
            ),
        );
    }
    let nesting = e.deepest.map(|(depth, id)| {
        let def = c.types.get_struct(id);
        Nesting {
            depth,
            name: def.name.map(|n| String::from(&unit.symbols[n])),
            loc: def.loc,
        }
    });
    (out, nesting, e.swizzles != 0)
}

/// The FNV-1a hash of `s`, 64 bits.
fn hash64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub(super) fn precision_text(p: Precision) -> &'static str {
    match p {
        Precision::Low => "lowp",
        Precision::Medium => "mediump",
        Precision::High => "highp",
    }
}

impl Emitter<'_> {
    // ---- Planning ---------------------------------------------------------

    fn sym(&self, s: crate::symbol::Symbol) -> &str {
        &self.unit.symbols[s]
    }

    pub(super) fn var(&self, id: VarId) -> &Variable {
        &self.c.variables[id.0 as usize]
    }

    /// Names, reachability and the fragment output mode.
    fn plan(&mut self) {
        // Structures declared at global scope: in a global declaration's
        // type (a function's parameters and return type cannot define
        // one).
        let mut global_structs = alloc::vec![false; self.c.types.structs.len()];
        for d in &self.unit.decls {
            if let ExternalDeclaration::Declaration(Declaration {
                kind: DeclarationKind::Variables(v),
                ..
            }) = d
            {
                if let DeclarationHead::Type(t) = &v.head {
                    if let TypeKind::Struct(s) = &t.ty.kind {
                        if let Some(id) = s.id {
                            global_structs[id.0 as usize] = true;
                        }
                    }
                }
            }
        }
        // Each name in use, with the field list of the anonymous
        // structure it names.
        let mut used: BTreeMap<String, Option<String>> = BTreeMap::new();
        for (i, def) in self.c.types.structs.iter().enumerate() {
            let global = global_structs[i];
            let mut name = String::new();
            let mut shared = false;
            let mut fields = None;
            match def.name {
                // The one built-in structure, gl_DepthRangeParameters,
                // which the emitter defines when used (`DEPTH_STRUCT`).
                Some(n) if self.sym(n).starts_with("gl_") => {
                    name.push_str("_gs");
                    name.push_str(self.sym(n));
                }
                Some(n) if global => self.long.structure(&mut name, self.sym(n)),
                None if global => {
                    // A global anonymous structure is named by a hash of
                    // its canonical field list (each field's emitted name,
                    // type, array size and precision), so a uniform of that
                    // type in both stages has one type whatever else either
                    // declares. Identical ones in a stage share the first's
                    // definition; a different list with the same hash (no
                    // known case) takes a suffix, in declaration order.
                    let mut signature = String::new();
                    for f in &def.fields {
                        self.long.user(&mut signature, self.sym(f.name));
                        signature.push(' ');
                        self.type_name(f.ty, &mut signature);
                        let _ = write!(signature, " {}", f.ty.array.unwrap_or(0));
                        if let Some(p) = f.precision {
                            signature.push(' ');
                            signature.push_str(precision_text(p));
                        }
                        signature.push(';');
                    }
                    let _ = write!(name, "_gs0x{:016x}", hash64(&signature));
                    let base = name.clone();
                    let mut k = 1;
                    loop {
                        match used.get(&name) {
                            None => break,
                            Some(Some(other)) if *other == signature => {
                                shared = true;
                                break;
                            }
                            Some(_) => {
                                name = format!("{base}_{k}");
                                k += 1;
                            }
                        }
                    }
                    fields = Some(signature);
                }
                _ => {
                    let _ = write!(name, "_gs{i}");
                }
            }
            if !shared {
                used.insert(name.clone(), fields);
            }
            self.struct_names.push(name);
            self.struct_shared.push(shared);
        }

        let mut next = 0u64;
        for (id, v) in sampler_roots(self.c) {
            self.sampler_bases.insert(id, next);
            next = next.saturating_add(self.c.types.samplers(v.ty));
        }

        // Functions main reaches (§6.1: the static call graph).
        let funcs = &self.c.functions;
        self.reachable = alloc::vec![false; funcs.len()];
        let mut stack: Vec<usize> = funcs
            .iter()
            .enumerate()
            .filter(|(_, f)| self.sym(f.name) == "main" && f.defined)
            .map(|(i, _)| i)
            .collect();
        while let Some(i) = stack.pop() {
            if core::mem::replace(&mut self.reachable[i], true) {
                continue;
            }
            stack.extend(funcs[i].calls.iter().map(|&c| c as usize));
        }

        // A local of a function body's outer block that hides a parameter.
        for d in &self.unit.decls {
            let ExternalDeclaration::Function(f) = d else {
                continue;
            };
            let params: BTreeSet<_> = f
                .prototype
                .params
                .iter()
                .filter_map(|p| p.name)
                .map(|n| n.sym)
                .collect();
            for s in &f.body.stmts {
                let StmtKind::Declaration(d) = &s.kind else {
                    continue;
                };
                let DeclarationKind::Variables(v) = &d.kind else {
                    continue;
                };
                for d in &v.declarators {
                    if d.var != VarId::NONE && params.contains(&d.name.sym) {
                        self.var_names.push((d.var, format!("_gn{}", d.var.0)));
                    }
                }
            }
        }

        if self.stage == Stage::Fragment {
            let builtin = |n: &str| {
                self.c
                    .variables
                    .iter()
                    .find(|v| v.builtin && self.sym(v.name) == n)
            };
            let data = builtin("gl_FragData");
            let color = builtin("gl_FragColor");
            self.frag = if self.outputs().next().is_some() {
                FragOut::Outputs
            } else if data.is_some_and(|v| v.written) {
                FragOut::Data
            } else if color.is_some_and(|v| v.used) {
                FragOut::Color
            } else if data.is_some_and(|v| v.used) {
                FragOut::Data
            } else {
                FragOut::None
            };
        }
    }

    /// What the shader declares before its own text: the built-in
    /// constants it uses, as `const` declarations with their precision
    /// (mediump, §7.4), and the stage's inputs and outputs.
    fn header(&mut self, out: &mut String) {
        for v in self.c.variables.iter() {
            if !(v.builtin && v.storage == Storage::Const && v.used) {
                continue;
            }
            let (Some([x]), Some(rest)) =
                (v.value.as_deref(), self.sym(v.name).strip_prefix("gl_"))
            else {
                continue;
            };
            let mut decl = String::new();
            self.declaration(v.ty, v.precision, &format!("_g{rest}"), &mut decl);
            let mut value = String::new();
            literal(*x, &mut value);
            let _ = writeln!(out, "const {decl} = {value};");
        }
        match self.stage {
            Stage::Vertex => {
                // The driver's depth uniform (ruling F11): read by the
                // wrapper main, and by gl_DepthRange.
                let _ = writeln!(out, "uniform highp vec4 {};", super::DEPTH_UNIFORM);
                let _ = writeln!(out, "uniform highp vec4 {};", super::FLIP_UNIFORM);
                for v in self.c.variables.iter().filter(|v| v.builtin && v.invariant) {
                    let _ = writeln!(out, "invariant {};", self.sym(v.name));
                }
                for l in self.attributes.aliased() {
                    let _ = writeln!(out, "layout(location={l}) in highp vec4 _ga{l};");
                }
            }
            Stage::Fragment => {
                if self.uses_depth_range() {
                    let _ = writeln!(out, "uniform highp vec4 {};", super::DEPTH_UNIFORM);
                }
                // Declared whatever the shader reads: the reported limit
                // leaves its vector out, and an unread one is inactive.
                let _ = writeln!(out, "uniform highp vec4 {};", super::FLIP_UNIFORM);
                let color_used = self
                    .c
                    .variables
                    .iter()
                    .any(|v| v.builtin && v.used && self.sym(v.name) == "gl_FragColor");
                let blended = match self.frag {
                    FragOut::None => false,
                    FragOut::Outputs => self.outputs().any(|v| is_float(v.ty)),
                    FragOut::Color | FragOut::Data => true,
                };
                if blended {
                    // The driver's blend uniform (ruling F12), read by the
                    // wrapper main for each float output.
                    let _ = writeln!(out, "uniform highp vec4 {};", super::BLEND_UNIFORM);
                }
                match self.frag {
                    FragOut::None => {}
                    FragOut::Outputs => {
                        // Each user output, at its location: a single
                        // output without one takes location 0
                        // (§4.3.8.2).
                        let outputs: Vec<&Variable> = self.outputs().collect();
                        for v in outputs {
                            let at = v.location.unwrap_or(0);
                            let mut decl = String::new();
                            self.declaration(v.ty, v.precision, &format!("_gOut{at}"), &mut decl);
                            let invariant = if v.invariant { "invariant " } else { "" };
                            let _ = writeln!(out, "{invariant}layout(location={at}) out {decl};");
                        }
                    }
                    FragOut::Color => {
                        out.push_str("highp vec4 _gFragColor;\n");
                        out.push_str("layout(location=0) out highp vec4 _gFragOut;\n");
                    }
                    FragOut::Data => {
                        out.push_str("highp vec4 _gFragData[1];\n");
                        out.push_str("layout(location=0) out highp vec4 _gFragOut;\n");
                        if color_used {
                            // Read, never written: a plain variable.
                            out.push_str("highp vec4 _gFragColor;\n");
                        }
                    }
                }
            }
        }
    }

    /// The fragment shader's own outputs (GLSL ES 3.00 `out`).
    fn outputs(&self) -> impl Iterator<Item = &Variable> + '_ {
        self.c
            .variables
            .iter()
            .filter(|v| !v.builtin && v.storage == Storage::Output)
    }

    /// The wrapper `main` of a fragment shader with GLSL ES 3.00 outputs:
    /// the user's `main`, then each output's value copied to the output
    /// declared at its location. A float output is the color GL blends
    /// into its own draw buffer, so it is clamped to [0, 1] where bit L of
    /// `_gFlip.z` says draw buffer L is fixed-point (OpenGL ES 3.0.6
    /// §4.1.7) and left alone for a floating-point one, then scaled by the
    /// driver's blend factor, as `gl_FragColor` is; GL neither clamps nor
    /// blends an integer one (§4.1.7, §4.1.8), which is copied unchanged.
    /// The mask is a small integer held exactly in a float.
    fn output_main(&self, out: &mut String) {
        out.push_str("void main() {\n  _kmain();\n");
        for v in self.outputs() {
            let at = v.location.unwrap_or(0);
            let mut name = String::new();
            self.long.user(&mut name, self.sym(v.name));
            let element = v.ty.element();
            let float = is_float(element);
            let swizzle = match element.base {
                Base::Vector(_, 2) => ".xy",
                Base::Vector(_, 3) => ".xyz",
                Base::Vector(_, _) => "",
                _ => ".x",
            };
            let indices: Vec<Option<u32>> = match v.ty.array {
                Some(n) => (0..n).map(Some).collect(),
                None => alloc::vec![None],
            };
            for i in indices {
                let index = i.map(|i| format!("[{i}]")).unwrap_or_default();
                if float {
                    let value = format!("{name}{index}");
                    let scale = (1u32 << (at + i.unwrap_or(0)).min(31)) as f32;
                    let _ = writeln!(
                        out,
                        "  _gOut{at}{index} = (mod(floor({f}.z / {scale:?}), 2.0) != 0.0 ? clamp({value}, 0.0, 1.0) \
                         : {value}) * {}{swizzle};",
                        super::BLEND_UNIFORM,
                        f = super::FLIP_UNIFORM,
                    );
                } else {
                    let _ = writeln!(out, "  _gOut{at}{index} = {name}{index};");
                }
            }
        }
        out.push_str("}\n");
    }

    // ---- Names and types --------------------------------------------------

    /// The name a variable is declared with.
    pub(super) fn var_name(&self, id: VarId, out: &mut String) {
        if let Ok(i) = self.var_names.binary_search_by_key(&id, |(v, _)| *v) {
            out.push_str(&self.var_names[i].1);
            return;
        }
        let v = self.var(id);
        let name = self.sym(v.name);
        if v.builtin {
            out.push_str(match name {
                "gl_FragColor" => "_gFragColor",
                "gl_FragData" => "_gFragData",
                other => other,
            });
        } else {
            self.long.user(out, name);
        }
    }

    /// A structure field's name.
    pub(super) fn field_name(&self, sym: crate::symbol::Symbol, out: &mut String) {
        self.long.user(out, self.sym(sym));
    }

    /// The name of field `sym` of structure `id`: renamed, except in the
    /// built-in `gl_DepthRangeParameters` (§7.5), whose fields keep their
    /// names in `DEPTH_STRUCT`.
    pub(super) fn member_name(&self, id: StructId, sym: crate::symbol::Symbol, out: &mut String) {
        if self.struct_names[id.0 as usize] == DEPTH_STRUCT {
            out.push_str(self.sym(sym));
        } else {
            self.field_name(sym, out);
        }
    }

    /// A function's name.
    pub(super) fn function_name(&self, sym: crate::symbol::Symbol, out: &mut String) {
        match self.sym(sym) {
            // A wrapper main follows: the fragment output, clamped and
            // folded (ruling F12), or the vertex depth negation (F11).
            "main" if self.frag != FragOut::None || self.stage == Stage::Vertex => out.push_str("_kmain"),
            "main" => out.push_str("main"),
            name => self.long.user(out, name),
        }
    }

    /// A type's name without precision or array size.
    pub(super) fn type_name(&self, ty: Type, out: &mut String) {
        match ty.base {
            Base::Void => out.push_str("void"),
            Base::Error => out.push_str("<error>"),
            // WebGL 2 has no external textures: the driver makes every
            // external texture a 2D texture of one RGBA plane
            // (kandelo-gl `gles::texture::exec_target`), sampled as a
            // sampler2D, which is all GL_OES_EGL_image_external's
            // sampling of an RGB image is.
            Base::Sampler(s) if s.dim == Dim::External => out.push_str("sampler2D"),
            Base::Scalar(_) | Base::Vector(..) | Base::Matrix(..) | Base::Sampler(_) => {
                out.push_str(&ty.base.basic_name().expect("a basic type"));
            }
            Base::Struct(id) => {
                let name = &self.struct_names[id.0 as usize];
                if name == DEPTH_STRUCT {
                    self.depth_struct.set(true);
                }
                out.push_str(name);
            }
        }
    }

    /// A type as a constructor or a GLSL ES 3.00 return type names it:
    /// an array's size follows its element type (`float[3]`).
    pub(super) fn array_type_name(&self, ty: Type, out: &mut String) {
        self.type_name(ty, out);
        if let Some(n) = ty.array {
            let _ = write!(out, "[{n}]");
        }
    }

    /// Whether this shader statically uses the built-in `name`.
    fn uses_builtin(&self, name: &str) -> bool {
        self.c.variables.iter().any(|v| v.builtin && v.used && self.sym(v.name) == name)
    }

    /// Whether this shader uses `gl_DepthRange` (§7.5).
    fn uses_depth_range(&self) -> bool {
        self.c.variables.iter().any(|v| v.builtin && v.used && self.sym(v.name) == "gl_DepthRange")
    }

    /// Whether `id` is the built-in `gl_DepthRange`.
    pub(super) fn is_depth_range(&self, id: VarId) -> bool {
        let v = self.var(id);
        v.builtin && self.sym(v.name) == "gl_DepthRange"
    }

    /// `gl_DepthRange` as a value: the emitter's structure built from the
    /// driver's depth uniform (ruling F11).
    pub(super) fn depth_range_value(&self, out: &mut String) {
        self.depth_struct.set(true);
        let u = super::DEPTH_UNIFORM;
        let _ = write!(out, "{DEPTH_STRUCT}({u}.x, {u}.y, {u}.z)");
    }

    /// `<precision> <type> <name>[<size>]`. A type without precision
    /// takes none.
    pub(super) fn declaration(
        &self,
        ty: Type,
        precision: Option<Precision>,
        name: &str,
        out: &mut String,
    ) {
        if let (Some(p), Some(_)) = (precision, ty.precision_class()) {
            out.push_str(precision_text(p));
            out.push(' ');
        }
        self.type_name(ty, out);
        out.push(' ');
        out.push_str(name);
        if let Some(n) = ty.array {
            let _ = write!(out, "[{n}]");
        }
    }

    /// A temporary of type `ty` declared before the statement, with the
    /// precision of what it stands for, or highp where that precision is
    /// not knowable (`None`; see the module documentation).
    pub(super) fn temp(&mut self, prefix: &str, ty: Type, precision: Option<Precision>) -> String {
        let name = format!("{prefix}{}", self.temps);
        self.temps += 1;
        let mut decl = String::new();
        let precision = precision.unwrap_or(Precision::High);
        self.declaration(ty, Some(precision), &name, &mut decl);
        self.pre.push_str(&decl);
        self.pre.push_str(";\n");
        name
    }

    // ---- Constants --------------------------------------------------------

    /// A folded value of type `ty` as GLSL ES 3.00 text: literals and
    /// constructors, structures and arrays walked with an explicit stack.
    pub(super) fn value(&self, ty: Type, values: &[Value], out: &mut String) {
        /// An aggregate being written: a structure and its next field, or
        /// an array's element type, its length and its next element.
        enum Frame {
            Struct(StructId, usize),
            Array(Type, u32, u32),
        }
        let mut it = values.iter().copied();
        let mut stack: Vec<Frame> = Vec::new();
        let mut next = Some(ty);
        loop {
            if let Some(t) = next.take() {
                match (t.base, t.array) {
                    (_, Some(n)) => {
                        self.array_type_name(t, out);
                        out.push('(');
                        stack.push(Frame::Array(t.element(), n, 0));
                    }
                    (Base::Struct(id), None) => {
                        out.push_str(&self.struct_names[id.0 as usize]);
                        out.push('(');
                        stack.push(Frame::Struct(id, 0));
                    }
                    _ => {
                        let n = t.components().unwrap_or(1);
                        if n > 1 {
                            self.type_name(t, out);
                            out.push('(');
                        }
                        for i in 0..n {
                            if i > 0 {
                                out.push_str(", ");
                            }
                            match it.next() {
                                Some(v) => literal(v, out),
                                None => out.push('0'),
                            }
                        }
                        if n > 1 {
                            out.push(')');
                        }
                    }
                }
            }
            let Some(top) = stack.last_mut() else {
                break;
            };
            let (first, more) = match top {
                Frame::Struct(id, i) => {
                    let fields = &self.c.types.get_struct(*id).fields;
                    let more = *i < fields.len();
                    if more {
                        next = Some(fields[*i].ty);
                    }
                    (*i == 0, more)
                }
                Frame::Array(element, n, i) => {
                    let more = *i < *n;
                    if more {
                        next = Some(*element);
                    }
                    (*i == 0, more)
                }
            };
            if more {
                if !first {
                    out.push_str(", ");
                }
                match top {
                    Frame::Struct(_, i) => *i += 1,
                    Frame::Array(_, _, i) => *i += 1,
                }
            } else {
                out.push(')');
                stack.pop();
            }
        }
    }

    // ---- Global declarations ----------------------------------------------

    fn line(&self, out: &mut String) {
        for _ in 0..self.indent {
            out.push_str("  ");
        }
    }

    /// Writes the pending declarations before a statement.
    fn flush_pre(&mut self, out: &mut String) {
        if self.pre.is_empty() {
            return;
        }
        let pre = core::mem::take(&mut self.pre);
        for l in pre.lines() {
            self.line(out);
            out.push_str(l);
            out.push('\n');
        }
    }

    /// `struct <name> { <fields> };` for a structure a declaration defines.
    fn struct_definition(&mut self, ty: &TypeSpecifier, out: &mut String) {
        let TypeKind::Struct(s) = &ty.kind else {
            return;
        };
        let Some(id) = s.id else {
            return;
        };
        if self.struct_shared[id.0 as usize] {
            return;
        }
        let depth = self.c.types.facts(id).nesting;
        if self.deepest.is_none_or(|(d, _)| depth > d) {
            self.deepest = Some((depth, id));
        }
        let _ = writeln!(out, "struct {} {{", self.struct_names[id.0 as usize]);
        for f in &self.c.types.get_struct(id).fields {
            let mut name = String::new();
            self.field_name(f.name, &mut name);
            out.push_str("  ");
            self.declaration(f.ty, f.precision, &name, out);
            out.push_str(";\n");
        }
        out.push_str("};\n");
    }

    fn global(&mut self, d: &Declaration, out: &mut String) {
        match &d.kind {
            DeclarationKind::Precision { precision, ty, .. } => {
                if let TypeKind::Basic(b) = ty {
                    let mut name = String::new();
                    self.type_name(Type::basic(*b), &mut name);
                    let _ = writeln!(out, "precision {} {name};", precision_text(*precision));
                }
            }
            DeclarationKind::Prototype(p) => {
                if p.func.is_some_and(|f| self.reachable[f as usize]) {
                    self.prototype(p, out);
                    out.push_str(";\n");
                }
            }
            DeclarationKind::Variables(v) => {
                let DeclarationHead::Type(t) = &v.head else {
                    // `invariant v;`: written on the declaration itself.
                    return;
                };
                self.struct_definition(&t.ty, out);
                for d in &v.declarators {
                    if d.var != VarId::NONE {
                        self.global_variable(d, out);
                    }
                }
            }
            DeclarationKind::Block(b) => self.uniform_block(b, out),
            // Every block is declared with its own layout.
            DeclarationKind::Default(_) => {}
        }
    }

    /// An active uniform block, declared `std140` (see [`crate::layout`]),
    /// each member with its matrix order.
    fn uniform_block(&self, b: &InterfaceBlock, out: &mut String) {
        let Some(index) = self.c.blocks.iter().position(|x| x.name == b.name.sym) else {
            return;
        };
        if !self.c.block_active(index) {
            return;
        }
        let block = &self.c.blocks[index];
        out.push_str("layout(std140) uniform ");
        self.long.user(out, self.sym(block.name));
        out.push_str(" {\n");
        for m in &block.members {
            out.push_str(if m.row_major {
                "  layout(row_major) "
            } else {
                "  "
            });
            let mut name = String::new();
            self.field_name(m.name, &mut name);
            self.declaration(m.ty, m.precision, &name, out);
            out.push_str(";\n");
        }
        out.push('}');
        if let Some(instance) = block.instance {
            out.push(' ');
            self.long.user(out, self.sym(instance));
            if let Some(n) = block.array {
                let _ = write!(out, "[{n}]");
            }
        }
        out.push_str(";\n");
    }

    /// One global variable, in its own declaration.
    fn global_variable(&mut self, d: &Declarator, out: &mut String) {
        let v = self.var(d.var);
        let mut name = String::new();
        self.var_name(d.var, &mut name);
        let mut decl = String::new();
        self.declaration(v.ty, v.precision, &name, &mut decl);
        match v.storage {
            Storage::Attribute => {
                if !v.used {
                    return;
                }
                match self.attributes.get(self.sym(v.name)) {
                    Some((_, true)) => {}
                    Some((at, false)) => {
                        let _ = writeln!(out, "layout(location={at}) in {decl};");
                    }
                    None => {
                        // The linker reports every attribute a shader uses
                        // as active, with a location. Should one have none,
                        // the driver assigns it, and the map lacks it.
                        debug_assert!(false, "a used attribute the linker did not place");
                        let _ = writeln!(out, "in {decl};");
                    }
                }
            }
            Storage::Varying => {
                // GLSL ES 3.00's qualifier order: invariance, then
                // interpolation, then storage (§4.7).
                let mut q = String::new();
                if v.interpolation == Some(Interpolation::Flat) {
                    q.push_str("flat ");
                }
                if v.centroid {
                    q.push_str("centroid ");
                }
                match self.stage {
                    Stage::Vertex if v.invariant => {
                        let _ = writeln!(out, "invariant {q}out {decl};");
                    }
                    Stage::Vertex => {
                        let _ = writeln!(out, "{q}out {decl};");
                    }
                    Stage::Fragment if v.used => {
                        let _ = writeln!(out, "{q}in {decl};");
                    }
                    Stage::Fragment => {}
                }
            }
            Storage::Uniform => {
                if v.used {
                    let _ = writeln!(out, "uniform {decl};");
                }
            }
            Storage::Const => {
                let mut value = String::new();
                if let Some(x) = &v.value {
                    self.value(v.ty, x, &mut value);
                }
                let _ = writeln!(out, "const {decl} = {value};");
            }
            _ => {
                out.push_str(&decl);
                if let Some(x) = &d.value {
                    out.push_str(" = ");
                    self.value(v.ty, x, out);
                }
                out.push_str(";\n");
            }
        }
    }

    // ---- Functions --------------------------------------------------------

    /// `<return type> <name>(<parameters>)`.
    fn prototype(&self, p: &FunctionPrototype, out: &mut String) {
        let Some(index) = p.func else {
            return;
        };
        let f = &self.c.functions[index as usize];
        let mut name = String::new();
        self.function_name(f.name, &mut name);
        if let (Some(prec), Some(_)) = (f.ret_precision, f.ret.precision_class()) {
            out.push_str(precision_text(prec));
            out.push(' ');
        }
        self.array_type_name(f.ret, out);
        let _ = write!(out, " {name}(");
        for (i, param) in f.params.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            if param.is_const {
                out.push_str("const ");
            }
            match param.direction {
                ParameterDirection::In => {}
                ParameterDirection::Out => out.push_str("out "),
                ParameterDirection::InOut => out.push_str("inout "),
            }
            let mut pname = String::new();
            if let Some(n) = p.params.get(i).and_then(|q| q.name) {
                self.long.user(&mut pname, self.sym(n.sym));
            }
            if pname.is_empty() {
                // An unnamed parameter of a prototype.
                let mut t = String::new();
                self.declaration(param.ty, param.precision, "", &mut t);
                out.push_str(t.trim_end());
            } else {
                self.declaration(param.ty, param.precision, &pname, out);
            }
            // The index of its first sampler element, which its lookups
            // and calls index from (`sampler_index`).
            if self.swizzle && self.c.types.contains_sampler(param.ty) {
                out.push_str(", highp int");
                if let Some(var) = p.params.get(i).map(|q| q.var).filter(|&v| v != VarId::NONE) {
                    let _ = write!(out, " _gk{}", var.0);
                }
            }
        }
        out.push(')');
    }

    /// The swizzle uniform and the `_gSwz` overloads the text calls, for
    /// the header. `_gSwzCode(k)` is the code of the sampler element of
    /// index `k` (`super::pack_swizzles`); each `_gSwz(v, k)` selects
    /// every component of its result from `v`'s four, 0 and 1. The code's
    /// selectors are 0 to 5; the array has 8 entries so that any 3 bits
    /// select one.
    fn swizzle_header(&self) -> String {
        let u = super::SWIZZLE_UNIFORMS[(self.stage == Stage::Fragment) as usize];
        let n = super::SWIZZLE_VECTORS;
        let mut t = String::new();
        let _ = writeln!(t, "uniform highp uvec4 {u}[{n}];");
        let _ = writeln!(
            t,
            "highp uint _gSwzCode(highp int k) {{\n  return {u}[k >> 3][(k >> 1) & 3] >> uint((k & 1) * 16);\n}}"
        );
        for (bit, (ret, scalar, zero, one)) in SWZ_TYPES.iter().enumerate() {
            if self.swizzles & (1 << bit) == 0 {
                continue;
            }
            let _ = write!(t, "highp {ret} _gSwz(highp {ret} v, highp int k) {{\n  highp uint c = _gSwzCode(k);\n");
            if *ret == "float" {
                let _ = write!(
                    t,
                    "  highp float e[8] = float[8](v, {zero}, {zero}, {one}, {zero}, {one}, {zero}, {zero});\n  \
                     return e[c & 7u];\n}}\n"
                );
            } else {
                let _ = write!(
                    t,
                    "  highp {scalar} e[8] = {scalar}[8](v.x, v.y, v.z, v.w, {zero}, {one}, {zero}, {zero});\n  \
                     return {ret}(e[c & 7u], e[(c >> 3) & 7u], e[(c >> 6) & 7u], e[(c >> 9) & 7u]);\n}}\n"
                );
            }
        }
        t
    }

    /// The index expression of the sampler element `e` names (a sampler
    /// argument of a lookup or a call): the first index of its root
    /// uniform, or its root parameter's hidden index (`_gk<id>`), plus its
    /// offset within the root. A dynamic index (a GLSL ES 1.00 loop index,
    /// Appendix A §5) is clamped as the selection helpers resolve it, so
    /// the code read is the element's that is sampled.
    pub(super) fn sampler_index(&mut self, e: &Expr) -> String {
        let mut chain = Vec::new();
        let mut x = e;
        let root = loop {
            match &x.kind {
                ExprKind::Index(base, ..) | ExprKind::Field(base, _) => {
                    chain.push(x);
                    x = base;
                }
                ExprKind::Identifier(_, id) => break *id,
                _ => {
                    debug_assert!(false, "a sampler expression that is no path");
                    return String::from("0");
                }
            }
        };
        let mut constant = 0u64;
        let mut terms: Vec<String> = Vec::new();
        match self.sampler_bases.get(&root) {
            Some(&base) => constant = base,
            None => {
                debug_assert!(
                    root != VarId::NONE && !self.var(root).global,
                    "a sampler rooted at neither a uniform nor a parameter"
                );
                terms.push(format!("_gk{}", root.0));
            }
        }
        for x in chain.into_iter().rev() {
            match &x.kind {
                ExprKind::Index(base, index, kind) => {
                    let ty = self.c.types.get(base.ty);
                    let stride = self.c.types.samplers(ty.element());
                    match kind {
                        IndexKind::Constant(v) => {
                            constant = constant.saturating_add((*v).max(0) as u64 * stride);
                        }
                        _ => {
                            let n = ty.array.unwrap_or(1);
                            let mut t = String::new();
                            self.expr(index, &mut t);
                            let mut term = format!("clamp({t}, 0, {})", n.saturating_sub(1));
                            if stride != 1 {
                                let _ = write!(term, " * {stride}");
                            }
                            terms.push(term);
                        }
                    }
                }
                ExprKind::Field(base, name) => {
                    if let Base::Struct(id) = self.c.types.get(base.ty).base {
                        constant = constant.saturating_add(self.c.types.sampler_offset(id, name.sym).unwrap_or(0));
                    }
                }
                _ => unreachable!(),
            }
        }
        if constant != 0 || terms.is_empty() {
            terms.push(format!("{constant}"));
        }
        terms.join(" + ")
    }

    fn function(&mut self, f: &FunctionDefinition, out: &mut String) {
        if !f.prototype.func.is_some_and(|i| self.reachable[i as usize]) {
            return;
        }
        let mut text = String::new();
        self.prototype(&f.prototype, &mut text);
        text.push(' ');
        self.indent = 0;
        self.block(&f.body, &mut text);
        text.push('\n');
        out.push_str(&core::mem::take(&mut self.helper_text));
        out.push_str(&text);
    }

    // ---- Statements -------------------------------------------------------

    /// `{ <statements> }`, the brace on the current line.
    fn block(&mut self, b: &Block, out: &mut String) {
        out.push_str("{\n");
        self.indent += 1;
        for s in &b.stmts {
            self.statement(s, out);
        }
        self.indent -= 1;
        self.line(out);
        out.push('}');
    }

    /// A statement that is a branch or a loop body, as a block.
    fn body(&mut self, s: &Stmt, out: &mut String) {
        match &s.kind {
            StmtKind::Compound(b) => self.block(b, out),
            _ => {
                out.push_str("{\n");
                self.indent += 1;
                self.statement(s, out);
                self.indent -= 1;
                self.line(out);
                out.push('}');
            }
        }
    }

    pub(super) fn expr_text(&mut self, e: &Expr) -> String {
        let mut t = String::new();
        self.expr(e, &mut t);
        t
    }

    /// A local declaration's text, ending in `;`, with any structure it
    /// defines added to the pending declarations.
    fn local_declaration(&mut self, d: &Declaration) -> String {
        let mut text = String::new();
        match &d.kind {
            DeclarationKind::Precision { precision, ty, .. } => {
                if let TypeKind::Basic(b) = ty {
                    text.push_str("precision ");
                    text.push_str(precision_text(*precision));
                    text.push(' ');
                    self.type_name(Type::basic(*b), &mut text);
                }
                text.push(';');
            }
            DeclarationKind::Prototype(_) | DeclarationKind::Block(_) | DeclarationKind::Default(_) => {
                text.push(';')
            }
            DeclarationKind::Variables(v) => {
                let DeclarationHead::Type(t) = &v.head else {
                    text.push(';');
                    return text;
                };
                // A local structure is defined at global scope, before the
                // function, under its unique name (`_gs<id>`), so the
                // forwarders and helpers written there can name it.
                let mut def = String::new();
                self.struct_definition(&t.ty, &mut def);
                self.helper_text.push_str(&def);
                let vars: Vec<&Declarator> = v
                    .declarators
                    .iter()
                    .filter(|d| d.var != VarId::NONE)
                    .collect();
                let Some(first) = vars.first() else {
                    // `struct S { ... };`: the definition alone.
                    return text;
                };
                let first = self.var(first.var);
                let (ty, precision, is_const) = (
                    first.ty.element(),
                    first.precision,
                    first.storage == Storage::Const,
                );
                if is_const {
                    text.push_str("const ");
                }
                if let (Some(p), Some(_)) = (precision, ty.precision_class()) {
                    text.push_str(precision_text(p));
                    text.push(' ');
                }
                self.type_name(ty, &mut text);
                for (i, d) in vars.iter().enumerate() {
                    text.push_str(if i == 0 { " " } else { ", " });
                    self.var_name(d.var, &mut text);
                    let v = self.var(d.var);
                    if let Some(n) = v.ty.array {
                        let _ = write!(text, "[{n}]");
                    }
                    if is_const {
                        if let Some(x) = &v.value {
                            text.push_str(" = ");
                            let x = x.clone();
                            self.value(v.ty, &x, &mut text);
                        }
                    } else if let Some(init) = &d.initializer {
                        text.push_str(" = ");
                        self.expr(init, &mut text);
                    }
                }
                text.push(';');
            }
        }
        text
    }

    /// A loop condition: an expression or an initialized declaration.
    fn condition(&mut self, c: &Condition) -> String {
        match c {
            Condition::Expr(e) => self.expr_text(e),
            Condition::Declaration {
                initializer, var, ..
            } => {
                let mut t = String::new();
                if *var != VarId::NONE {
                    let v = self.var(*var);
                    let mut name = String::new();
                    self.var_name(*var, &mut name);
                    self.declaration(v.ty, v.precision, &name, &mut t);
                }
                t.push_str(" = ");
                self.expr(initializer, &mut t);
                t
            }
        }
    }

    fn statement(&mut self, s: &Stmt, out: &mut String) {
        match &s.kind {
            StmtKind::Compound(b) => {
                self.line(out);
                self.block(b, out);
                out.push('\n');
            }
            StmtKind::Declaration(d) => {
                let text = self.local_declaration(d);
                self.flush_pre(out);
                if !text.is_empty() {
                    self.line(out);
                    out.push_str(&text);
                    out.push('\n');
                }
            }
            StmtKind::Expr(e) => {
                let text = self.expr_text(e);
                self.flush_pre(out);
                self.line(out);
                out.push_str(&text);
                out.push_str(";\n");
            }
            StmtKind::Empty => {
                self.line(out);
                out.push_str(";\n");
            }
            StmtKind::If {
                branches,
                else_branch,
            } => {
                let conditions: Vec<String> = branches
                    .iter()
                    .map(|b| self.expr_text(&b.condition))
                    .collect();
                self.flush_pre(out);
                self.line(out);
                for (i, (b, c)) in branches.iter().zip(&conditions).enumerate() {
                    if i > 0 {
                        out.push_str(" else ");
                    }
                    let _ = write!(out, "if ({c}) ");
                    self.body(&b.body, out);
                }
                if let Some(e) = else_branch {
                    out.push_str(" else ");
                    self.body(e, out);
                }
                out.push('\n');
            }
            StmtKind::While { condition, body } => {
                let c = self.condition(condition);
                self.flush_pre(out);
                self.line(out);
                let _ = write!(out, "while ({c}) ");
                self.body(body, out);
                out.push('\n');
            }
            StmtKind::DoWhile { body, condition } => {
                let c = self.expr_text(condition);
                self.flush_pre(out);
                self.line(out);
                out.push_str("do ");
                self.body(body, out);
                let _ = writeln!(out, " while ({c});");
            }
            StmtKind::For {
                init,
                condition,
                step,
                body,
            } => {
                let init = match &init.kind {
                    StmtKind::Declaration(d) => {
                        let mut t = self.local_declaration(d);
                        if t.is_empty() {
                            t.push(';');
                        }
                        t
                    }
                    StmtKind::Expr(e) => {
                        let mut t = self.expr_text(e);
                        t.push(';');
                        t
                    }
                    _ => String::from(";"),
                };
                let c = condition
                    .as_ref()
                    .map(|c| self.condition(c))
                    .unwrap_or_default();
                let st = step.as_ref().map(|e| self.expr_text(e)).unwrap_or_default();
                self.flush_pre(out);
                self.line(out);
                let _ = write!(out, "for ({init} {c}; {st}) ");
                self.body(body, out);
                out.push('\n');
            }
            StmtKind::Continue => {
                self.line(out);
                out.push_str("continue;\n");
            }
            StmtKind::Break => {
                self.line(out);
                out.push_str("break;\n");
            }
            StmtKind::Discard => {
                self.line(out);
                out.push_str("discard;\n");
            }
            StmtKind::Switch { selector, body } => {
                let text = self.expr_text(selector);
                self.flush_pre(out);
                self.line(out);
                let _ = write!(out, "switch ({text}) ");
                self.block(body, out);
                out.push('\n');
            }
            StmtKind::Case(value) => {
                let text = self.expr_text(value);
                self.flush_pre(out);
                self.line(out);
                let _ = writeln!(out, "case {text}:");
            }
            StmtKind::Default => {
                self.line(out);
                out.push_str("default:\n");
            }
            StmtKind::Return(value) => {
                let text = value.as_ref().map(|e| self.expr_text(e));
                self.flush_pre(out);
                self.line(out);
                match text {
                    Some(t) => {
                        let _ = writeln!(out, "return {t};");
                    }
                    None => out.push_str("return;\n"),
                }
            }
        }
    }
}

/// Whether a fragment output of type `ty` (or its elements) is a float
/// color, which GL clamps and blends, rather than an integer one.
fn is_float(ty: Type) -> bool {
    matches!(
        ty.base,
        Base::Scalar(crate::types::Scalar::Float) | Base::Vector(crate::types::Scalar::Float, _)
    )
}

/// One component as a GLSL ES 3.00 literal. Negative values are
/// parenthesized; floats a decimal literal could not carry unchanged are
/// `intBitsToFloat` of their bits ([`float_literal`]), which GLSL ES 3.00
/// folds as a constant expression (§4.3.3).
pub(super) fn literal(v: Value, out: &mut String) {
    match v {
        Value::Bool(b) => out.push_str(if b { "true" } else { "false" }),
        Value::Int(i) => int_literal(i, out),
        Value::Uint(u) => {
            let _ = write!(out, "{u}u");
        }
        Value::Float(f) => float_literal(f, out),
    }
}

pub(super) fn int_literal(i: i32, out: &mut String) {
    if i == i32::MIN {
        out.push_str("(-2147483647 - 1)");
    } else if i < 0 {
        let _ = write!(out, "(-{})", -i);
    } else {
        let _ = write!(out, "{i}");
    }
}

/// A float as a GLSL ES 3.00 literal: its shortest decimal that reads
/// back to the same value, or `intBitsToFloat(<bits>)`. The bits are
/// written for values a decimal cannot carry (infinities and NaNs) and
/// for those near the ends of the range, where a compiler that parses
/// decimals with range checks, through doubles, or with denormals
/// flushed could refuse or change them: |f| >= 1e38 (`FLT_MAX`'s
/// shortest decimal, 3.4028235e38, is above `FLT_MAX`) and 0 < |f| <
/// 1e-37 (denormals, and `FLT_MIN`). Zero and -0.0 stay decimal.
pub(super) fn float_literal(f: f32, out: &mut String) {
    let a = f.abs();
    if !f.is_finite() || a >= 1e38 || (a != 0.0 && a < 1e-37) {
        out.push_str("intBitsToFloat(");
        int_literal(f.to_bits() as i32, out);
        out.push(')');
    } else if f.is_sign_negative() {
        let _ = write!(out, "(-{:?})", -f);
    } else {
        let _ = write!(out, "{f:?}");
    }
}
