//! The GLSL ES 3.00 emitter: a linked GLSL ES 1.00 program as the
//! GLSL ES 3.00 that WebGL 2 compiles (slice 4b plan, Task 1 and rulings
//! F1–F4; GLSL ES 3.00.6; WebGL 2.0 §5).
//!
//! [`crate::link()`] runs it over the checked IR of both shaders when the
//! link succeeds, and keeps the result in the [`LinkedProgram`];
//! [`emit`] returns it. The emitter writes from the typed tree, so the
//! text is fully macro-expanded and carries no directive but
//! `#version 300 es`, first. What it changes, and why:
//!
//! - **Names.** Every user identifier is `_k` + its name (variables,
//!   functions, structure fields), so no GLSL ES 3.00 keyword or built-in
//!   function (`layout`, `uint`, `texture`, ...) can collide with one.
//!   Names the emitter makes start with `_g`, which no renamed name does:
//!   structures are `_gs` + their name, so neither a variable nor a
//!   function can hide one. A global anonymous structure is `_gs0x` + a
//!   hash of its canonical field list, and identical ones share one
//!   definition, so a uniform of such a type has one type name in both
//!   stages (GLSL ES 3.00.6 §4.3.5 matches structures by name); a local
//!   one is `_gs<id>`. A name too long for WebGL's 1024-character
//!   limit becomes `_l<n>`, numbered over both shaders so the two
//!   stages agree (`names`). `main` stays `main`.
//! - **Scopes.** GLSL ES 3.00 puts a function's parameters and its body
//!   in one scope, where GLSL ES 1.00 nests the body; a local of the
//!   body's outer block that hides a parameter is renamed `_gn<id>`.
//! - **Storage.** `attribute` becomes `layout(location=N) in`, with the
//!   location the linker assigned. `varying` becomes `out` in the vertex
//!   shader and `in` in the fragment shader. Attributes sharing a
//!   location (ruling F3) become one `highp vec4` input per location,
//!   `_ga<N>`, and each name reads a view of it (`_ga3.xy`, or a matrix
//!   built from its columns). Declarations nothing uses are left out
//!   (inputs, uniforms and fragment varyings), and so are functions
//!   `main` does not reach.
//! - **Fragment outputs.** `gl_FragColor` becomes a variable
//!   `_gFragColor`, and `gl_FragData` a temporary array `_gFragData[1]`,
//!   which GLSL ES 3.00 may index dynamically and an output array may
//!   not. The user's `main` becomes `_kmain`, and a new `main` calls it
//!   and then writes `layout(location=0) out highp vec4 _gFragOut` as
//!   `clamp(color, _gFlip.z, _gFlip.w) * _gBlendSrc` ([`BLEND_UNIFORM`],
//!   ruling F12). The driver sets `_gBlendSrc` to a constant source RGB
//!   factor WebGL refuses against its destination factor, and blends
//!   with `ONE`; otherwise it holds 1s. GL clamps the color before
//!   blending into a fixed-point color buffer (§4.1.8), where the clamp
//!   changes nothing stored, and not into a floating-point one
//!   (`GL_EXT_color_buffer_half_float` §3.8.2), so the bounds are the
//!   draw target's ([`FLIP_UNIFORM`]'s `.zw`). A shader that writes no
//!   color declares no output, as before.
//! - **Depth range** (ruling F11). Every vertex shader declares the
//!   driver's `uniform highp vec4 _gDepth` ([`DEPTH_UNIFORM`]); the user's
//!   `main` becomes `_kmain`, and a new `main` calls it and then
//!   multiplies `gl_Position.z` by `_gDepth.w` (-1 when GLES's near is
//!   past its far, which WebGL refuses, so the driver sends the range
//!   ordered). `gl_DepthRange` (§7.5) is `_gDepth`'s components in either
//!   stage: a field is `_gDepth.x`, `.y` or `.z`, and the whole value is
//!   `_gsgl_DepthRangeParameters(...)` of a structure the emitter defines
//!   when the text names it, which also stands for the type. WebGL's own
//!   `gl_DepthRange`, which holds the ordered range, is never read.
//! - **Point size.** A vertex shader that writes `gl_PointSize` clamps it,
//!   after the user's `main`, to the range the driver reports
//!   ([`POINT_SIZE_RANGE`], GLES 2.0.25 §3.3); the renderer would clamp
//!   only to its own.
//! - **Constants.** The initializers of `const` and global variables are
//!   written as the values the front end folded, so GLSL ES 3.00's
//!   narrower constant expressions (no sequence operator) never matter.
//!   Floats a decimal cannot carry unchanged are `intBitsToFloat` of their
//!   bits (`stage::float_literal`). The built-in constants a shader uses
//!   are declared as `const mediump int _gMax<...> = N;` (§7.4), so they
//!   keep the precision they give the expressions they are in.
//! - **Texture functions** take their GLSL ES 3.00 names: `texture2D` and
//!   `textureCube` → `texture`, `*Proj` → `textureProj`, `*Lod` →
//!   `textureLod`, `*ProjLod` → `textureProjLod`.
//! - **Precision.** Every declaration states its resolved precision; the
//!   shader's own default precision statements are kept, for the
//!   expressions whose precision comes from them (§4.5.2). A temporary
//!   or helper parameter takes the precision of what it stands for: a
//!   stored value its l-value's, an argument its parameter's, a result its
//!   function's, a sampler array its declaration's. Where the IR keeps no
//!   precision, the emitter writes highp, which only raises it (a
//!   qualifier sets a minimum, §4.5.2): index temporaries (an index's
//!   precision comes from its operands), the value of a compound store
//!   (the operation's precision depends on it), the value of a sequence
//!   or selection the forwarders carry, and a built-in function's
//!   arguments and result in an F1 helper. The fragment output and the
//!   F3 shared inputs are highp too; see below.
//! - **Invariance** is written on vertex outputs only (GLSL ES 3.00.6
//!   §4.6.1 refuses `invariant` on inputs); the fragment side's matched
//!   declaration has no meaning there.
//! - **Sampler arrays** (ruling F1). GLSL ES 3.00 indexes a sampler array
//!   only with a constant; GLSL ES 1.00 also allows a loop index. A call
//!   whose argument is such a sampler (or a structure holding one) calls
//!   a helper, `_gh<n>`, that selects among the constant indices: index
//!   0 or below takes element 0, `1` element 1, and so on, the last taking
//!   any larger index. Each helper resolves one argument and passes the
//!   others through as parameters, so no argument's text is repeated.
//! - **Dynamic indices** (ruling F2) are clamped: `a[clamp(i, 0, n-1)]`.
//!   A store through one is guarded so an out-of-range index writes
//!   nothing: the indices and the value are evaluated once, in order,
//!   into temporaries (`_gt<n>`, declared before the statement), and the
//!   store happens only in range. An `out` or `inout` argument through a
//!   dynamic index evaluates every argument into a temporary (`_gp<n>`)
//!   and stores the results back after the call, guarded alike.
//! - **Operators WebGL 2 refuses** (WebGL 2.0, "Disallowed variants of
//!   GLSL ES 3.00 operators"): no operand of `,` and no result of `?:`
//!   is void, an array or a structure containing an array. GLSL ES 1.00
//!   allows them, and so do the rewrites above, so each goes through a
//!   forwarder function written before its first user: a void call
//!   there calls `_gw<n>`, which calls it and returns 0; an array value
//!   of a sequence is `_gq<n>(<earlier operands, 0>, <last>)`, which
//!   returns its second argument; a structure-with-array selection
//!   stores the chosen branch in a temporary (`_ga<n>`, which assigns
//!   and returns 0) and yields it through `_gq<n>`, so only that branch
//!   is evaluated; and a guarded call copies such arguments with `_ga<n>`,
//!   except an `in` array argument that no later argument can change,
//!   which is passed in place. Arguments are evaluated in order (GLSL ES
//!   3.00.6 §6.1.1), so evaluation order is the source's. An array
//!   operand whose value is discarded and that has no effect is left
//!   out. Local structures are defined at global scope under their
//!   unique names, so forwarders can name them. The oracle checks the
//!   rule on glslang's syntax tree of every emitted shader.
//!
//! **Boundaries** WebGL sets that GLSL ES 1.00 does not:
//!
//! - **Identifiers** longer than 1,024 characters are refused, so names
//!   that long are renamed (`names`). A **uniform path** longer than
//!   1,024 characters (WebGL 2.0, "Maximum Uniform and Attribute Location
//!   Lengths"), as deeply nested structure uniforms give, has no WebGL
//!   location: `getUniformLocation` refuses it. The driver gets the path
//!   in [`Emitted::uniforms`] all the same, and must treat it as a
//!   location with nothing to upload.
//! - **Structures nested more than 4 levels deep** ("Maximum Nesting of
//!   Structures in GLSL Shaders", WebGL 1.0, kept by WebGL 2) are refused
//!   by WebGL's compiler. The emitter reports the deepest structure each
//!   shader defines, and [`crate::link()`] fails the program with an error
//!   naming it (`MAX_STRUCT_NESTING`), so the model never accepts a
//!   program the backend refuses. A structure only a function `main`
//!   does not reach declares is not emitted and does not count.
//! - **Active names.** The linker counts a uniform or attribute active by
//!   static use (OpenGL ES 2.0.25 §2.10.4 allows it). One that only a
//!   function `main` does not reach uses, or a field of a used structure
//!   uniform that no stage reads, is inactive in the emitted program, and
//!   WebGL gives it a null uniform location or attribute location -1.
//!   The driver must treat those as locations with nothing to upload,
//!   keeping their values in its model; `tests/emit_oracle.rs` lists the
//!   cases it finds.
//!
//! The emitter is a pure function of the IR, and bounded by it. It
//! allocates the two output strings and the maps; per shader, its tables
//! (each structure's name, the functions `main` reaches, the variables it
//! renames, the long-name index, the forwarders written); and, while it
//! writes, scratch text for the statement being emitted (its temporaries'
//! declarations, its expressions, paths and arguments), the helpers and
//! forwarders written before the function, and the select chains. All of
//! it is linear in the input, apart from the select chains, which repeat a
//! call of parameter names once per element: at most 16, since each array
//! holds active samplers the linker counted against the 16 units of a
//! stage. Forwarders number at most one per void function and two per
//! array or structure type. Every walk over a structure is iterative;
//! expressions and statements recurse as deep as the parser's nesting
//! bound.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::reflect::gl;
use crate::{CompiledShader, LinkedProgram, Stage};

mod expr;
mod names;
mod stage;

use names::LongNames;

/// The driver's depth uniform (ruling F11): `uniform highp vec4 _gDepth`,
/// declared by every vertex shader and by a fragment shader that uses
/// `gl_DepthRange`. Its components are GLES's depth range near, far and
/// diff (`far - near`, GLSL ES 1.00 §7.5), as set, and the sign the vertex
/// shader multiplies `gl_Position.z` by: 1, or -1 when near is past far
/// and the driver sends WebGL the range ordered. No user name collides:
/// those are all `_k` + their name. WebGL's own `gl_DepthRange` is never
/// read.
pub const DEPTH_UNIFORM: &str = "_gDepth";

/// The driver's blend uniform (ruling F12): `uniform highp vec4
/// _gBlendSrc`, declared by every fragment shader that writes a color,
/// whose output is `clamp(color, _gFlip.z, _gFlip.w) * _gBlendSrc`. Its RGB is the
/// source RGB blend factor where that factor is of the constant-color or
/// constant-alpha family and the destination RGB factor of the other,
/// which WebGL refuses together (WebGL 1.0 §6.13); the driver then sends
/// WebGL `ONE` for the source factor. Otherwise, and always for alpha, 1.
pub const BLEND_UNIFORM: &str = "_gBlendSrc";

/// The driver's draw-target uniform (slice 5 ruling G9): `uniform highp
/// vec4 _gFlip`, declared by every vertex and every fragment shader. Its
/// `.xy` are `(1, 0)` while the draw target is stored bottom row first (a
/// pbuffer, a framebuffer object, an EGLImage sibling) and `(-1, H)`
/// while it is a window surface of height H, whose DRM buffer is stored
/// top row first. Its `.zw` bound the fragment color the wrapper writes
/// (Rust GPU slice 6): `(0, 1)` for a fixed-point color buffer, and the
/// whole float range for a floating-point one, which GL does not clamp
/// (`GL_EXT_color_buffer_half_float` §3.8.2). For the flip: the vertex wrapper multiplies `gl_Position.y` by `.x`,
/// `gl_FragCoord.y` reads `.y + .x * y` (H - y flipped, pixel centers at
/// half-integers either way), `dFdy(e)` is `.x * dFdy(e)` (`fwidth` sums
/// magnitudes and is unchanged), and `gl_PointCoord.t` is
/// `0.5 + .x * (t - 0.5)` (§3.3: t's origin is the point's upper left in
/// window space). Culling and `gl_FrontFacing` need no change here: the
/// driver sends the opposite front face, since negating y reverses every
/// primitive's winding. One uniform vector in each stage, which the
/// reported limits leave out (`check::MAX_VERTEX_UNIFORM_VECTORS`,
/// `MAX_FRAGMENT_UNIFORM_VECTORS`).
pub const FLIP_UNIFORM: &str = "_gFlip";

/// The point size range the driver reports (`GL_ALIASED_POINT_SIZE_RANGE`,
/// `kgpu_stream::limits::ALIASED_POINT_SIZE_RANGE`, which a kandelo-gl test
/// ties to this): every vertex shader that writes `gl_PointSize` clamps it
/// to this range after the user's `main` (GLES 2.0.25 §3.3). The renderer
/// clamps only to its own range, which may be larger.
pub const POINT_SIZE_RANGE: [f32; 2] = [1.0, 64.0];

/// A linked program as GLSL ES 3.00 for WebGL 2, and how the driver's
/// names and locations map onto it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Emitted {
    pub vertex: String,
    pub fragment: String,
    /// Each vertex input the vertex shader declares: its location and
    /// emitted name, by location. A matrix takes its location and the
    /// following ones.
    pub attributes: Vec<(u32, String)>,
    /// Each uniform location the driver reports (one per array element),
    /// and the path that names it in the emitted program (for
    /// `getUniformLocation`).
    pub uniforms: Vec<(i32, String)>,
}

/// The GLSL ES 3.00 form of a linked program. Empty when the program did
/// not link.
pub fn emit(program: &LinkedProgram) -> Emitted {
    program.emitted.clone()
}

/// The attribute locations the vertex shader declares (ruling F3).
pub(crate) struct Attributes {
    /// Each active attribute's name and location, and whether it shares
    /// one. At most 32 attributes are active (16 locations, bound in
    /// pairs at most when aliased), so a scan is cheap.
    active: Vec<(String, u32, bool)>,
    /// Bit `l` is set for each location an aliased attribute covers
    /// (locations are below `MAX_VERTEX_ATTRIBS`, 16).
    aliased: u32,
}

impl Attributes {
    fn plan(p: &LinkedProgram) -> Self {
        let columns = |ty: u32| match ty {
            gl::FLOAT_MAT2 => 2,
            gl::FLOAT_MAT3 => 3,
            gl::FLOAT_MAT4 => 4,
            _ => 1,
        };
        let bits = |at: u32, n: u32| ((1u64 << n) - 1) << at;
        let shared = p.aliases.iter().fold(0u64, |m, a| m | bits(a.location, 1));
        let mut active = Vec::with_capacity(p.attributes.len());
        let mut aliased = 0u64;
        for a in &p.attributes {
            let Ok(at) = u32::try_from(a.location) else {
                continue;
            };
            let span = bits(at, columns(a.ty));
            let is_aliased = span & shared != 0;
            if is_aliased {
                aliased |= span;
            }
            active.push((a.name.clone(), at, is_aliased));
        }
        Attributes {
            active,
            aliased: aliased as u32,
        }
    }

    /// The location of active attribute `name`, and whether it is a view
    /// of shared inputs.
    pub(crate) fn get(&self, name: &str) -> Option<(u32, bool)> {
        self.active
            .iter()
            .find(|(n, ..)| n == name)
            .map(|&(_, at, aliased)| (at, aliased))
    }

    /// The shared inputs' locations, in order.
    pub(crate) fn aliased(&self) -> impl Iterator<Item = u32> + '_ {
        (0..32).filter(|l| self.aliased & (1 << l) != 0)
    }

    /// Each declared input, by location.
    fn list(&self, long: &LongNames) -> Vec<(u32, String)> {
        let mut out: Vec<(u32, String)> = Vec::new();
        for l in 0..32 {
            if self.aliased & (1 << l) != 0 {
                out.push((l, format!("_ga{l}")));
            }
            for (name, at, aliased) in &self.active {
                if *at == l && !aliased {
                    let mut n = String::new();
                    long.user(&mut n, name);
                    out.push((l, n));
                }
            }
        }
        out
    }
}

/// The deepest structure nesting WebGL accepts ("Maximum Nesting of
/// Structures in GLSL Shaders", WebGL 1.0, which WebGL 2 keeps).
pub(crate) const MAX_STRUCT_NESTING: u32 = 4;

/// Emits a linked program from its two compiled shaders. Also reports a
/// structure either emitted shader defines that is nested deeper than
/// [`MAX_STRUCT_NESTING`], with its stage, so the link can refuse a
/// program WebGL would refuse.
pub(crate) fn program(
    v: &CompiledShader,
    f: &CompiledShader,
    p: &LinkedProgram,
) -> (Emitted, Option<(Stage, stage::Nesting)>) {
    let (Some(vu), Some(vc), Some(fu), Some(fc)) = (&v.unit, &v.checked, &f.unit, &f.checked)
    else {
        debug_assert!(false, "a linked program of shaders that did not compile");
        return (Emitted::default(), None);
    };
    let long = LongNames::new(&[&vu.symbols, &fu.symbols]);
    let attributes = Attributes::plan(p);
    let (vertex, vn) = stage::emit(Stage::Vertex, vu, vc, &long, &attributes);
    let (fragment, fn_) = stage::emit(Stage::Fragment, fu, fc, &long, &attributes);
    let too_deep = [(Stage::Vertex, vn), (Stage::Fragment, fn_)]
        .into_iter()
        .find_map(|(s, n)| n.filter(|n| n.depth > MAX_STRUCT_NESTING).map(|n| (s, n)));
    let emitted = Emitted {
        vertex,
        fragment,
        attributes: attributes.list(&long),
        uniforms: uniform_paths(p, &long),
    };
    (emitted, too_deep)
}

/// Each uniform location and the emitted path naming it: the reflected
/// name with every identifier renamed, one entry per array element.
fn uniform_paths(p: &LinkedProgram, long: &LongNames) -> Vec<(i32, String)> {
    let mut out = Vec::new();
    for u in &p.uniforms {
        if u.location_base < 0 {
            continue;
        }
        let name = match u.name.strip_suffix("[0]") {
            Some(base) if u.is_array => base,
            _ => u.name.as_str(),
        };
        let mut path = String::new();
        let mut word = String::new();
        let flush = |word: &mut String, path: &mut String| {
            if !word.is_empty() {
                long.user(path, word);
                word.clear();
            }
        };
        let mut in_index = false;
        for c in name.chars() {
            match c {
                '[' => {
                    flush(&mut word, &mut path);
                    in_index = true;
                    path.push(c);
                }
                ']' => {
                    in_index = false;
                    path.push(c);
                }
                '.' => {
                    flush(&mut word, &mut path);
                    path.push(c);
                }
                _ if in_index => path.push(c),
                _ => word.push(c),
            }
        }
        flush(&mut word, &mut path);
        if u.is_array {
            for e in 0..u.size {
                out.push((u.location_base + e, format!("{path}[{e}]")));
            }
        } else {
            out.push((u.location_base, path));
        }
    }
    out
}

#[cfg(test)]
mod tests;
