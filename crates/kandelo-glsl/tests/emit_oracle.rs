//! glslang as the validation oracle of the GLSL ES 3.00 emitter (slice
//! 4b plan, Task 1).
//!
//! Every program the staged dEQP corpus expects to build (its `pass` and
//! `build_successful` cases; see `tests/deqp_corpus.rs`) is compiled,
//! linked and emitted by `kandelo_glsl`. Each emitted pair must then
//!
//! - compile with `glslangValidator` as GLSL ES 3.00 (each file names
//!   its stage by its extension, as `-S vert`/`-S frag` would);
//! - link with glslang's linker, both stages in one program (`-l`), which
//!   checks the interface between them;
//! - reflect as the driver's map says (`-q`): every `Emitted::uniforms`
//!   path and `Emitted::attributes` name active, each input at its
//!   location, and every active uniform and input in the map. The map
//!   includes the driver's depth uniform (`DEPTH_UNIFORM`, ruling F11),
//!   blend uniform (`BLEND_UNIFORM`, ruling F12) and flip uniform
//!   (`FLIP_UNIFORM`, slice 5 ruling G9), which every emitted program
//!   reads, and the swizzle uniform (`SWIZZLE_UNIFORMS`) of each stage
//!   an OpenGL ES 3.0 context compiled with texture lookups. The names
//!   the driver counts active by static use but the emitted program
//!   never reads are listed, exactly, in [`INACTIVE`];
//! - keep WebGL 2's identifier rules: no `webgl_` or `_webgl_` prefix,
//!   no identifier longer than 1024 characters;
//! - keep WebGL 2's operator rules (WebGL 2.0, "Disallowed variants of
//!   GLSL ES 3.00 operators"): no sequence operand and no `?:` result of
//!   type void, array, or structure containing an array. glslang accepts
//!   these, so [`webgl_operator_errors`] reads them from glslang's typed
//!   syntax tree (`-i`) of each emitted shader.
//!
//! The corpus calls no texture function, writes no `gl_FragData` and
//! indexes nothing dynamically, so [`TARGETED`] adds programs that
//! exercise each rewrite of the emitter (rulings F1–F4 among them) under
//! the same checks.
//!
//! glslang's resource limits are set to the WebGL 2 minimums. There are
//! no exceptions: any failure is an emitter defect. A missing
//! `glslangValidator` fails the test; it is never skipped, and
//! `oracle_reports_failures` checks that the harness sees glslang's
//! errors at all.

mod shader_library;
mod staged_corpus;

use std::collections::BTreeSet;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use kandelo_glsl::{
    BLEND_UNIFORM, CompiledShader, DEPTH_UNIFORM, Emitted, FLIP_UNIFORM, LinkInput, SWIZZLE_UNIFORMS,
    SWIZZLE_VECTORS, Stage, Version, compile, emit, link,
};
use shader_library::Expect;

/// glslang's configuration: its defaults, with these replaced by the
/// minimums WebGL 2 guarantees (OpenGL ES 3.0 Table 6.32 and 6.33).
const OVERRIDES: &[(&str, i64)] = &[
    ("MaxVertexAttribs", 16),
    ("MaxVertexUniformVectors", 256),
    ("MaxVertexOutputVectors", 16),
    ("MaxFragmentInputVectors", 15),
    ("MaxVertexTextureImageUnits", 16),
    ("MaxCombinedTextureImageUnits", 32),
    ("MaxTextureImageUnits", 16),
    ("MaxFragmentUniformVectors", 224),
    ("MaxDrawBuffers", 4),
];

/// A vertex shader with `decls` and `body`.
macro_rules! vs {
    ($decls:expr, $body:expr) => {
        concat!(
            "attribute vec4 p;\nvarying vec4 o;\n",
            $decls,
            "\nvoid main() {\n",
            $body,
            "\no += p; gl_Position = p;\n}\n"
        )
    };
}

/// A fragment shader with `decls` and `body`.
macro_rules! fs {
    ($decls:expr, $body:expr) => {
        concat!(
            "precision mediump float;\nvarying vec4 o;\n",
            $decls,
            "\nvoid main() {\n",
            $body,
            "\n}\n"
        )
    };
}

const PLAIN_VS: &str = vs!("", "o = vec4(0.0);");
const PLAIN_FS: &str = fs!("", "gl_FragColor = o;");

/// Programs that exercise the emitter's rewrites: (name, vertex,
/// fragment, attribute bindings).
const TARGETED: &[(&str, &str, &str, &[(&str, u32)])] = &[
    (
        "texture functions",
        vs!(
            "uniform sampler2D s;\nuniform samplerCube c;",
            "o = texture2D(s, p.xy) + texture2DLod(s, p.xy, 1.0) + texture2DProj(s, p.xyz) \
             + texture2DProj(s, p) + texture2DProjLod(s, p.xyz, 1.0) + texture2DProjLod(s, p, 1.0) \
             + textureCube(c, p.xyz) + textureCubeLod(c, p.xyz, 1.0);"
        ),
        fs!(
            "uniform sampler2D t;\nuniform samplerCube d;",
            "gl_FragColor = texture2D(t, o.xy) + texture2D(t, o.xy, 0.5) + texture2DProj(t, o.xyz) \
             + texture2DProj(t, o.xyz, 0.5) + texture2DProj(t, o) + texture2DProj(t, o, 0.5) \
             + textureCube(d, o.xyz) + textureCube(d, o.xyz, 0.5);"
        ),
        &[],
    ),
    (
        "gl_FragData through a temporary",
        PLAIN_VS,
        fs!(
            "uniform int i;",
            "gl_FragData[i] = o; if (o.x > 0.5) { gl_FragData[0] += o; return; } \
             gl_FragData[i - 1]++; gl_FragData[0].y = gl_FragData[i].x;"
        ),
        &[],
    ),
    (
        "gl_FragData written, gl_FragColor read",
        PLAIN_VS,
        fs!("", "gl_FragData[0] = o + gl_FragColor * 0.0;"),
        &[],
    ),
    (
        "sampler array by loop index",
        vs!(
            "uniform sampler2D vs[4];",
            "for (int i = 0; i < 4; i++) { o += texture2DLod(vs[i], p.xy, 0.0); }"
        ),
        fs!(
            "uniform sampler2D s[3];\nuniform samplerCube c[2];",
            "vec4 r = vec4(0.0); for (int i = 0; i < 3; i++) { r += texture2D(s[i], o.xy) \
             + texture2D(s[2 - i], o.xy, float(i)); } \
             for (int j = 1; j >= 0; j--) { r += textureCube(c[j], o.xyz); } gl_FragColor = r;"
        ),
        &[],
    ),
    (
        "samplers in structures and parameters",
        PLAIN_VS,
        fs!(
            "struct S { sampler2D s; float f; };\nstruct T { sampler2D ss[2]; vec2 off; };\n\
             uniform S ts[3];\nuniform T tt[2];\nuniform sampler2D arr[2];\n\
             vec4 one(S x) { return texture2D(x.s, o.xy) * x.f; }\n\
             vec4 two(sampler2D a, sampler2D b, out float w) { w = 1.0; return texture2D(a, o.xy) \
             + texture2D(b, o.xy); }\n\
             void three(sampler2D a, inout vec4 acc) { acc += texture2D(a, o.xy); }\n\
             vec4 four(sampler2D a[2], int k) { vec4 r = vec4(0.0); \
             for (int i = 0; i < 2; i++) { r += texture2D(a[i], o.xy); } return r * float(k); }",
            "vec4 r = vec4(0.0); float w; for (int i = 0; i < 3; i++) { r += one(ts[i]) \
             + texture2D(ts[i].s, o.xy) * ts[i].f; } \
             for (int i = 0; i < 2; i++) { for (int j = 0; j < 2; j++) { \
             r += texture2D(tt[i].ss[j], o.xy + tt[i].off); r += two(arr[i], tt[j].ss[i], w) * w; \
             three(tt[1 - i].ss[j], r); } } r += four(arr, 2); gl_FragColor = r;"
        ),
        &[],
    ),
    (
        "dynamic indices clamped, stores guarded",
        vs!(
            "uniform vec4 a[4];\nuniform mat3 m;\nuniform int i;\n\
             void set(out float x, inout vec2 y, float z) { x = z; y += vec2(z); }\n\
             float get(inout float x, float z) { x += z; return x; }",
            "vec4 v = a[i]; float x = v[i] + m[i].y + m[i][i]; float t[5]; vec2 u[2]; \
             t[i] = x; v[i] += 1.0; t[i]++; --t[i]; t[2] = t[i + 1]; mat2 n = mat2(1.0); \
             n[i][i - 1] = 2.0; n[i] = vec2(t[i] = 3.0); set(t[i], u[i], 1.0); \
             x += get(t[i], 2.0) + get(t[0], t[i]); set(t[1], u[0], x); \
             for (int k = 0; k < 2; k++) { u[k].x = t[k]; } \
             o = v + vec4(t[0], u[0], n[0][1]);"
        ),
        fs!(
            "uniform int j;\nuniform vec4 f[2];",
            "vec4 c = f[j]; c[j] = 1.0; float q[2]; q[j] = c.x; \
             gl_FragColor = c + vec4(q[0]) + o;"
        ),
        &[],
    ),
    (
        "aliased attributes",
        "attribute vec2 a;\nattribute vec4 b;\nattribute mat2 m;\nattribute vec3 c;\n\
         attribute float d;\nattribute mat4 e;\nattribute vec4 g;\nvarying vec4 o;\n\
         void main() { o = vec4(a, 0.0, 1.0) + b + vec4(m[1], c.xy) + vec4(d) + e[2] + g; \
         gl_Position = b * e; }\n",
        PLAIN_FS,
        &[
            ("a", 3),
            ("b", 3),
            ("m", 5),
            ("c", 6),
            ("d", 0),
            ("e", 8),
            ("g", 10),
        ],
    ),
    (
        "invariance",
        "#pragma STDGL invariant(all)\nattribute vec4 p;\nvarying vec4 o;\nvarying vec2 w;\n\
         void main() { o = p; w = p.xy; gl_PointSize = 1.0; gl_Position = p; }\n",
        "precision mediump float;\ninvariant varying vec4 o;\ninvariant varying vec2 w;\n\
         invariant gl_FragCoord;\ninvariant gl_PointCoord;\n\
         void main() { gl_FragColor = o + vec4(w, gl_PointCoord) + gl_FragCoord; }\n",
        &[],
    ),
    (
        "constants",
        vs!(
            "const float inf = 1e40;\nconst float nan_ish = 0.0 / 0.0;\nconst float nz = -0.0;\n\
             const int big = 2147483647;\nconst int low = -2147483647 - 1;\n\
             struct K { float a; vec2 b; ivec2 c; bvec2 d; mat2 e; };\n\
             const K k = K(1.5, vec2(-2.0, 3.25e-9), ivec2(-4, 5), bvec2(true, false), mat2(1.0));\n\
             const float seq = (1.0, 2.0);\nfloat g = seq * 2.0;\n\
             const float fmax = 3.4028234e38;\nconst float fmin = -1.1754944e-38;\n\
             const float den = 1.0e-45;\nconst float edge = 1.0e-37;",
            "o = vec4(inf, nz, float(big + low), k.b.x) + vec4(float(gl_MaxVertexAttribs \
             + gl_MaxDrawBuffers + gl_MaxTextureImageUnits + gl_MaxVaryingVectors), g, k.e[1]) \
             + vec4(float(k.c.x), float(k.d.y), nan_ish, 0.0) + vec4(fmax, fmin, den, edge);"
        ),
        PLAIN_FS,
        &[],
    ),
    (
        "anonymous structures across stages",
        vs!(
            "uniform struct { float a; vec3 b; } u0;\n\
             uniform struct { float a; vec3 b; } u;\nuniform struct { vec4 x; } v1, v2;\n\
             struct { float q; } local;",
            "local.q = u.a; o = vec4(u.b, local.q) + v1.x + v2.x + vec4(u0.b, u0.a);"
        ),
        fs!(
            "uniform struct { highp float a; highp vec3 b; } u;",
            "gl_FragColor = o + vec4(u.b, u.a);"
        ),
        &[],
    ),
    (
        "scopes and statements",
        vs!(
            "struct S { float x; };\nfloat f(float x) { float x = 2.0; { float x = 3.0; } return x; }\n\
             float g(S s) { struct S { vec2 y; }; S t = S(vec2(s.x)); return t.y.x; }\n\
             uniform int n;",
            "float acc = 0.0; S s = S(1.0); \
             for (int i = 0, j = 2; i < j; i++) { acc += f(float(i)); } \
             int k = 0; while (bool b = k < 3) { k++; acc += float(b); } \
             float t[3]; do { t[n] = acc; k--; } while (k > 0 && t[n] > 0.0); \
             if (acc > 1.0) acc += g(s); else if (acc < 0.0) acc -= 1.0; else { acc = 0.0; } \
             for (;;) { break; } o = vec4(acc, t[0], 0.0, 0.0);"
        ),
        PLAIN_FS,
        &[],
    ),
    (
        "names GLSL ES 3.00 reserves",
        vs!(
            "uniform float layout;\nvarying float smooth;\nfloat uint(float x) { return x; }\n\
             float texture(float x) { return x; }\nfloat round(float x) { return x; }\n\
             struct centroid { float sample; };\nfloat main_(float x) { return x; }",
            "centroid c = centroid(uint(layout)); smooth = texture(c.sample) + round(main_(1.0));"
        ),
        fs!("varying float smooth;", "gl_FragColor = o + vec4(smooth);"),
        &[],
    ),
    (
        "derivatives",
        PLAIN_VS,
        "#extension GL_OES_standard_derivatives : enable\nprecision mediump float;\n\
         varying vec4 o;\n#ifdef GL_OES_standard_derivatives\n\
         void main() { gl_FragColor = vec4(dFdx(o.x), dFdy(o.xy), fwidth(o.w)); }\n#endif\n",
        &[],
    ),
    (
        "sequence and selection operands WebGL 2 refuses",
        vs!(
            "struct S { float a[2]; float b; };\nuniform S u, w;\nuniform float arr[2];\n\
             uniform bool c;\nuniform int i;\n\
             void f(inout float x) { x += 1.0; }\nvoid g() {}\n\
             float h(S s, float y[2]) { return s.b + y[1]; }\n\
             void set(out float x, float z) { x = z; }\n\
             void take(float y[2], out float x, S s) { x = y[0] + s.b; }\n\
             void sets(out S s, float z) { s.b = z; s.a[0] = z; s.a[1] = z; }\n\
             float seti(out float x, float y[2]) { x = y[1]; return x; }",
            "float k = 0.0; float t[3]; S ss[2]; int n = 0; \
             (f(k), k); k++, f(k); for (int j = 0; j < 2; j++, f(k)) {} \
             c ? f(k) : g(); c ? (k++, g()) : f(k); \
             k += (k, arr)[1]; k += h((k, u), (k, arr)); k += (c ? u : w).b; \
             k += h(c ? u : w, arr); k += (c ? (k, u) : (c ? w : u)).a[i]; \
             (u, k); (arr, k++); (ss[n++], k); (ss[i], u, arr); \
             set(t[i], 1.0); (set(t[i], 2.0), k); for (; k < 9.0; set(t[i], k), k++) {} \
             take(arr, t[i], u); take((k, arr), t[i], c ? u : w); (take(arr, t[i], u), 0); \
             sets(ss[i], k); sets(ss[n++], (k, 3.0)); k += seti(t[i], arr) + seti(t[n], (k, arr)); \
             float r = (k, t[i] = 2.0); \
             o = vec4(k, t[0], ss[0].b + ss[1].a[1], r);"
        ),
        fs!(
            "uniform sampler2D tex[2];\nuniform int j;\n\
             void three(sampler2D a, inout vec4 acc) { acc += texture2D(a, o.xy); }\n\
             void put(sampler2D a, out float x) { x = texture2D(a, o.xy).x; }",
            "vec4 acc = vec4(0.0); float q[2]; float k = 0.0; \
             for (int i = 0; i < 2; i++) { (three(tex[i], acc), k++); put(tex[i], q[j]); \
             (put(tex[i], q[j]), k++); k > 1.0 ? three(tex[i], acc) : put(tex[i], q[j]); } \
             gl_FragColor = acc + vec4(q[0], k, 0.0, 0.0);"
        ),
        &[],
    ),
    (
        "names used only where main does not reach",
        "attribute vec4 p;\nattribute vec4 dead_a;\nuniform float dead_u;\n\
         struct S { float x; vec2 y; };\nuniform S s;\nvarying vec4 o;\n\
         vec4 dead() { return dead_a * dead_u; }\n\
         void main() { o = p * s.x; gl_Position = p; }\n",
        PLAIN_FS,
        &[],
    ),
    (
        "depth range and built-ins",
        vs!(
            "",
            "gl_DepthRangeParameters r = gl_DepthRange; o = vec4(r.near, r.far, \
             gl_DepthRange.diff, 0.0); gl_PointSize = 2.0;"
        ),
        fs!(
            "",
            "gl_FragColor = o + vec4(gl_DepthRange.near, gl_FragCoord.x, gl_PointCoord) \
             * (gl_FrontFacing ? 1.0 : 0.5); if (o.x < 0.0) discard;"
        ),
        &[],
    ),
];

/// The names the driver's map reports that glslang finds inactive in the
/// emitted program, each listed with why: (case, names, why). The driver
/// counts static use as active, which OpenGL ES 2.0.25 §2.10.4 allows;
/// glslang, like WebGL's engines, counts only what the program reads.
/// WebGL's `getUniformLocation` returns null and `getAttribLocation` -1
/// for these names, so the driver (slice 4b Tasks 2 and 3) must treat
/// such a location as one with nothing to upload, its model still
/// keeping the value. Each entry must match the names found exactly.
const INACTIVE: &[(&str, &[&str], &str)] = &[
    (
        "linkage.uniform_struct_use_case_rip",
        &[
            "_kval._kcolor",
            "_kval._kdirection",
            "_kval._klinearAttenuation",
            "_kval._kposition",
        ],
        "fields of a used structure uniform that no stage reads",
    ),
    (
        "linkage.uniform_struct_use_case_rip_sans_highp",
        &[
            "_kval._kcolor",
            "_kval._kdirection",
            "_kval._klinearAttenuation",
            "_kval._kposition",
        ],
        "fields of a used structure uniform that no stage reads",
    ),
    (
        "names used only where main does not reach",
        &["_kdead_a", "_kdead_u", "_ks._ky"],
        "used only in a function main does not reach, which the emitter leaves out, or a \
         field of a used structure that no stage reads",
    ),
];

/// [`INACTIVE`] for the GLES 3 corpus and the GLSL ES 3.00 programs.
const INACTIVE_GLES3: &[(&str, &[&str], &str)] = &[
    (
        "texture swizzle through sampler parameters",
        &["_kw[0]._ka"],
        "a field of a used structure uniform that no stage reads: w[0] is read only through its \
         b and x fields",
    ),
    (
        "an unsigned integer fragment output",
        &["_gBlendSrc"],
        "GL neither clamps nor blends an integer output, so a shader with no float output \
         declares no blend uniform",
    ),
    (
        "linkage.uniform.struct.light_struct_highp",
        &[
            "_kval._kcolor",
            "_kval._kdirection",
            "_kval._klinearAttenuation",
            "_kval._kposition",
        ],
        "fields of a used structure uniform that no stage reads",
    ),
    (
        "linkage.uniform.struct.light_struct_mediump",
        &[
            "_kval._kcolor",
            "_kval._kdirection",
            "_kval._klinearAttenuation",
            "_kval._kposition",
        ],
        "fields of a used structure uniform that no stage reads",
    ),
];

/// Programs of GLSL ES 3.00's own constructs, for what the GLES 3
/// corpus's expected-to-build cases leave out: (name, vertex shader,
/// fragment shader).
const TARGETED_300: &[(&str, &str, &str)] = &[
    (
        "fragment outputs and interpolation qualifiers",
        "#version 300 es\nin highp vec4 p;\nflat out highp ivec2 i;\ncentroid out mediump vec4 c;\n\
         smooth out mediump float s;\nflat centroid out highp uint u;\n\
         void main() { i = ivec2(p.xy); c = p; s = p.z; u = uint(p.w); gl_Position = p; }\n",
        "#version 300 es\nprecision mediump float;\nflat in highp ivec2 i;\ncentroid in vec4 c;\n\
         smooth in float s;\nflat centroid in highp uint u;\n\
         layout(location = 0) out vec4 color;\nlayout(location = 1) out vec2 pair[2];\n\
         layout(location = 3) out highp ivec2 whole;\ninvariant color;\n\
         void main() { color = c * s; whole = i + int(u); pair[0] = c.xy; pair[1] = c.zw; }\n",
    ),
    (
        "one fragment output without a location",
        "#version 300 es\nin highp vec4 p;\nvoid main() { gl_Position = p; }\n",
        "#version 300 es\nprecision mediump float;\nout vec3 rgb;\n\
         void main() { rgb = vec3(0.5); }\n",
    ),
    (
        "an unsigned integer fragment output",
        "#version 300 es\nin highp vec4 p;\nvoid main() { gl_Position = p; }\n",
        "#version 300 es\nout highp uint n;\nvoid main() { n = 3u; }\n",
    ),
    (
        "uniform blocks",
        "#version 300 es\nlayout(std140, row_major) uniform A { mat2x3 m; vec4 v[2]; } a[2];\n\
         uniform B { layout(column_major) mat3 n; float x; };\n\
         layout(packed) uniform Unused { float y; };\nlayout(std140) uniform Kept { float z; };\n\
         in highp vec4 p;\n\
         void main() { gl_Position = p + vec4(a[1].m * vec2(x), 1.0) + a[0].v[1]; }\n",
        "#version 300 es\nprecision mediump float;\n\
         layout(std140, row_major) uniform A { highp mat2x3 m; highp vec4 v[2]; } a[2];\n\
         struct S { mat2 q; float r[2]; };\nuniform C { S s; } c;\nout vec4 o;\n\
         void main() { o = a[1].v[0] + vec4(c.s.q[1], c.s.r[1], 0.0); }\n",
    ),
    (
        "constants of GLSL ES 3.00's types",
        "#version 300 es\nin highp vec4 p;\nconst uint u = 7u;\n\
         const mat2x3 m = mat2x3(1.0, 2.0, 3.0, 4.0, 5.0, 6.0);\n\
         const float f[3] = float[3](1.0, 2.0, 3.0);\nstruct S { int a[2]; uvec2 b; };\n\
         const S s = S(int[2](1, -2), uvec2(3u, 4u));\n\
         void main() { gl_Position = p + vec4(m * vec2(float(u)), f[2]) \
         + vec4(float(s.a[1]), float(s.b.y), 0.0, 0.0); }\n",
        "#version 300 es\nprecision mediump float;\nconst ivec2 v[2] = ivec2[2](ivec2(1), ivec2(2));\n\
         out vec4 o;\nvoid main() { o = vec4(v[1], v[0]); }\n",
    ),
    (
        "texture swizzle of every lookup result type",
        "#version 300 es\nin highp vec4 p;\nuniform sampler2D vt;\nout vec4 q;\n\
         void main() { q = textureLod(vt, p.xy, 0.0); gl_Position = p; }\n",
        "#version 300 es\nprecision mediump float;\nuniform sampler2D s;\nuniform highp isampler2D i;\n\
         uniform highp usampler3D u;\nuniform mediump sampler2DShadow d;\nuniform samplerCube c;\n\
         in vec4 q;\nout vec4 o;\nvoid main() { o = q + texture(s, vec2(0.5)) + vec4(texelFetch(i, ivec2(0), 0)) \
         + vec4(textureGrad(u, vec3(0.0), vec3(0.0), vec3(0.0))) + vec4(texture(d, vec3(0.5))) \
         + vec4(textureProj(d, vec4(0.5))) + textureProjOffset(s, vec3(0.5), ivec2(1)) \
         + texture(c, vec3(1.0)) + vec4(vec2(textureSize(s, 0)), 0.0, 0.0); }\n",
    ),
    (
        "texture swizzle through sampler parameters",
        "#version 300 es\nin highp vec4 p;\nvoid main() { gl_Position = p; }\n",
        "#version 300 es\nprecision mediump float;\n\
         struct S { sampler2D a; float x; sampler2D b[2]; };\n\
         uniform sampler2D s0;\nuniform S u;\nuniform S w[2];\nout vec4 o;\nvec4 one(sampler2D);\n\
         vec4 field(S p) { return texture(p.b[1], vec2(0.5)) + one(p.a); }\n\
         vec4 arr(sampler2D t[2]) { return texture(t[1], vec2(0.5)) + one(t[0]); }\n\
         vec4 one(sampler2D t) { return texture(t, vec2(0.5)); }\n\
         void main() { o = one(s0) + one(u.b[1]) + field(u) + field(w[1]) + arr(w[0].b) \
         + texture(w[1].b[0], vec2(0.5)) + u.x * w[0].x; }\n",
    ),
    (
        "texture swizzle of GLSL ES 1.00 loop-indexed samplers",
        "attribute vec4 p;\nvarying vec4 o;\nvoid main() { o = p; gl_Position = p; }\n",
        "precision mediump float;\nuniform sampler2D s[3];\nvarying vec4 o;\nfloat k;\n\
         vec4 f(sampler2D t) { return texture2D(t, o.xy); }\n\
         void g(sampler2D t) { k = texture2D(t, o.xy).x; }\n\
         void main() { vec4 c = vec4(0.0); float z = (g(s[1]), 1.0); \
         for (int i = 0; i < 3; i++) { c += texture2D(s[i], o.xy) + f(s[i]); } gl_FragColor = c * z; }\n",
    ),
];

/// Files per compile-only glslangValidator run.
const BATCH: usize = 400;

fn glslang() -> String {
    let tool = "glslangValidator";
    match Command::new(tool).arg("--version").output() {
        Ok(out) if out.status.success() => tool.to_string(),
        _ => panic!(
            "{tool} is not on PATH. It comes from flake.nix (pkgs.glslang): run this test \
             through scripts/dev-shell.sh"
        ),
    }
}

fn config(tool: &str, dir: &Path) -> PathBuf {
    let out = Command::new(tool)
        .arg("-c")
        .output()
        .expect("glslangValidator -c");
    assert!(out.status.success(), "glslangValidator -c failed");
    let defaults = String::from_utf8(out.stdout).expect("UTF-8 configuration");
    let mut seen = BTreeSet::new();
    let mut text = String::new();
    for line in defaults.lines() {
        let key = line.split_whitespace().next().unwrap_or("");
        match OVERRIDES.iter().find(|(k, _)| *k == key) {
            Some((k, v)) => {
                seen.insert(*k);
                let _ = writeln!(text, "{k} {v}");
            }
            None => {
                let _ = writeln!(text, "{line}");
            }
        }
    }
    let missing: Vec<_> = OVERRIDES
        .iter()
        .map(|(k, _)| *k)
        .filter(|k| !seen.contains(k))
        .collect();
    assert!(
        missing.is_empty(),
        "glslang's configuration has no {missing:?}"
    );
    let path = dir.join("webgl2.conf");
    std::fs::write(&path, text).unwrap();
    path
}

/// One emitted program.
struct Program {
    case: String,
    vertex: PathBuf,
    fragment: PathBuf,
    /// `Emitted::uniforms` and `Emitted::attributes`.
    uniforms: Vec<(i32, String)>,
    attributes: Vec<(u32, String)>,
    /// The emitted names of `Emitted::blocks`.
    blocks: Vec<String>,
}

/// glslang's output for each file, compiled with `flags` (`-i` adds the
/// typed syntax tree of each file that compiles).
fn glslang_outputs(
    tool: &str,
    conf: &Path,
    dir: &Path,
    files: &[PathBuf],
    flags: &[&str],
) -> Vec<(PathBuf, String)> {
    let mut outputs = Vec::new();
    for batch in files.chunks(BATCH) {
        let out = Command::new(tool)
            .current_dir(dir)
            .args(flags)
            .arg(conf)
            .args(batch)
            .output()
            .expect("run glslangValidator");
        let text = String::from_utf8_lossy(&out.stdout);
        let first = outputs.len();
        let mut current: Option<&PathBuf> = None;
        let mut messages = String::new();
        for line in text.lines() {
            if let Some(f) = batch.iter().find(|f| f.to_str() == Some(line.trim())) {
                if let Some(c) = current {
                    outputs.push((c.clone(), std::mem::take(&mut messages)));
                }
                current = Some(f);
            } else {
                messages.push_str(line);
                messages.push('\n');
            }
        }
        if let Some(c) = current {
            outputs.push((c.clone(), messages));
        }
        let failed = outputs[first..].iter().any(|(_, m)| m.contains("ERROR: "));
        assert!(
            out.status.success() || failed,
            "glslangValidator failed without reporting a file error:\n{text}"
        );
    }
    outputs
}

/// glslang's messages for each file it reports with errors.
fn compile_errors(
    tool: &str,
    conf: &Path,
    dir: &Path,
    files: &[PathBuf],
) -> Vec<(PathBuf, String)> {
    glslang_outputs(tool, conf, dir, files, &[])
        .into_iter()
        .filter(|(_, m)| m.contains("ERROR: "))
        .collect()
}

/// One node of glslang's syntax tree dump: its depth, its text, and its
/// type (the last parenthesized group of the line, if any).
fn ast_node(line: &str) -> Option<(usize, &str, &str)> {
    // `<string>:<line>` then two spaces per level, then the node.
    let (loc, rest) = line.split_once(' ')?;
    if !loc.contains(':') || !loc.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let body = rest.trim_start_matches(' ');
    let depth = rest.len() - body.len();
    let ty = match body.strip_suffix(')') {
        Some(inner) => {
            let mut level = 1;
            let mut start = None;
            for (i, c) in inner.char_indices().rev() {
                match c {
                    ')' => level += 1,
                    '(' => {
                        level -= 1;
                        if level == 0 {
                            start = Some(i);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            start.map_or("", |i| &inner[i + 1..])
        }
        None => "",
    };
    Some((depth, body, ty))
}

/// Whether a glslang type is one WebGL 2 refuses as a sequence operand
/// or a `?:` result: void, an array, or a structure containing an array
/// (glslang writes a structure's fields within its type).
fn webgl_refused_operand(ty: &str) -> bool {
    ty.trim_end().ends_with("void") || ty.contains("-element array of")
}

/// WebGL 2's operator rules (WebGL 2.0, "Disallowed variants of GLSL ES
/// 3.00 operators"): the sequence operands and `?:` results in glslang's
/// syntax tree `ast` of type void, array or structure containing an
/// array.
fn webgl_operator_errors(ast: &str) -> Vec<String> {
    let nodes: Vec<(usize, &str, &str)> = ast.lines().filter_map(ast_node).collect();
    // The children of node `i`: the following nodes one level deeper, up
    // to the next node at its level or above.
    let children = |i: usize| {
        let depth = nodes[i].0;
        let mut child = None;
        let mut out = Vec::new();
        for &(d, b, t) in &nodes[i + 1..] {
            if d <= depth {
                break;
            }
            if child.is_none_or(|c| d <= c) {
                child = Some(d);
                out.push((b, t));
            }
        }
        out
    };
    let mut errors = Vec::new();
    for (i, &(_, body, ty)) in nodes.iter().enumerate() {
        if body.starts_with("Test condition and select") {
            // glslang dumps `if` statements as selections too. The
            // emitter braces every `if` body, so an `if` branch is a
            // block (`Sequence`) or absent, and `?:` has two expression
            // branches.
            let c = children(i);
            let branch = |label: &str| {
                c.iter()
                    .position(|(b, _)| *b == label)
                    .and_then(|k| c.get(k + 1))
                    .map(|(b, _)| *b)
            };
            let expression = |b: Option<&str>| b.is_some_and(|b| !b.starts_with("Sequence"));
            if expression(branch("true case"))
                && expression(branch("false case"))
                && webgl_refused_operand(ty)
            {
                errors.push(format!("'?:' of type{ty}"));
            }
        }
        if body.starts_with("Comma") {
            for (b, t) in children(i) {
                if webgl_refused_operand(t) {
                    let name: String = b.chars().take(48).collect();
                    errors.push(format!("',' operand {name} of type{t}"));
                }
            }
        }
    }
    errors
}

/// glslang's link of one program, with its reflection (`-q`) and the
/// linked syntax tree (`-i`, for the declared input locations): `Err`
/// with the output when it does not link.
fn glslang_link(tool: &str, conf: &Path, p: &Program) -> Result<String, String> {
    let out = Command::new(tool)
        .args(["-l", "-q", "-i", "--reflect-basic-array-suffix"])
        .arg(conf)
        .arg(&p.vertex)
        .arg(&p.fragment)
        .output()
        .expect("run glslangValidator -l");
    // A link writes the syntax tree to stderr and the reflection to
    // stdout.
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    if !out.status.success() || text.contains("ERROR: ") {
        Err(text)
    } else {
        Ok(text)
    }
}

/// glslang's reflection of a linked program: its active uniforms (each
/// array element its own path), its active vertex inputs and the
/// locations the vertex shader declares for its inputs.
#[derive(Default)]
struct Reflection {
    /// Default-block uniforms; uniform block members are not the
    /// driver's to locate.
    uniforms: BTreeSet<String>,
    /// Active uniform blocks, an array's elements each by its own name.
    blocks: BTreeSet<String>,
    inputs: BTreeSet<String>,
    locations: BTreeSet<(String, u32)>,
}

fn reflection(output: &str) -> Reflection {
    let mut r = Reflection::default();
    let mut section = "";
    for line in output.lines() {
        if line.ends_with(" reflection:") {
            section = line;
            continue;
        }
        // `'<name>' (layout( location=<n>) in ...)` in the linker objects.
        if let Some(rest) = line.split_once("'").map(|(_, r)| r) {
            if let Some((name, ty)) = rest.split_once("' (layout( location=") {
                if let Some((at, decl)) = ty.split_once(')') {
                    if decl.starts_with(" in ") {
                        r.locations.insert((name.to_string(), at.parse().unwrap()));
                    }
                }
            }
            continue;
        }
        let Some((name, fields)) = line.split_once(": offset ") else {
            continue;
        };
        match section {
            // A block member has its block's index; a default-block
            // uniform has index -1.
            "Uniform reflection:" if !fields.contains(", index -1,") => {}
            "Uniform block reflection:" => {
                r.blocks.insert(name.to_string());
            }
            "Uniform reflection:" => {
                let size: u32 = fields
                    .split(", ")
                    .find_map(|f| f.strip_prefix("size "))
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(1);
                match name.strip_suffix("[0]") {
                    Some(base) => {
                        for e in 0..size {
                            r.uniforms.insert(format!("{base}[{e}]"));
                        }
                    }
                    None => {
                        r.uniforms.insert(name.to_string());
                    }
                }
            }
            "Pipeline input reflection:" => {
                r.inputs.insert(name.to_string());
            }
            _ => {}
        }
    }
    r
}

/// How the emitted program's reflection departs from the driver's map:
/// a uniform path or vertex input the map names that is not active in
/// the emitted program and not listed in [`INACTIVE`], an active one the
/// map does not name, or an input at another location.
fn reflection_errors(p: &Program, r: &Reflection) -> Vec<String> {
    let mut errors = Vec::new();
    let mut inactive = BTreeSet::new();
    let paths: BTreeSet<&str> = p.uniforms.iter().map(|(_, n)| n.as_str()).collect();
    for (_, path) in &p.uniforms {
        if !r.uniforms.contains(path) {
            inactive.insert(path.as_str());
        }
    }
    for u in &r.uniforms {
        if !u.starts_with("gl_") && !paths.contains(u.as_str()) {
            errors.push(format!("active uniform {u} has no driver location"));
        }
    }
    let names: BTreeSet<&str> = p.attributes.iter().map(|(_, n)| n.as_str()).collect();
    for (location, name) in &p.attributes {
        if !r.locations.contains(&(name.clone(), *location)) {
            errors.push(format!(
                "input {name} is not declared at location {location}"
            ));
        } else if !r.inputs.contains(name) {
            inactive.insert(name.as_str());
        }
    }
    let listed: BTreeSet<&str> = INACTIVE
        .iter()
        .chain(INACTIVE_GLES3)
        .filter(|(case, ..)| *case == p.case)
        .flat_map(|(_, names, _)| names.iter().copied())
        .collect();
    if inactive != listed {
        errors.push(format!(
            "inactive in the emitted program: {inactive:?}; listed in INACTIVE: {listed:?}"
        ));
    }
    for i in &r.inputs {
        if !i.starts_with("gl_") && !names.contains(i.as_str()) {
            errors.push(format!("active input {i} has no driver location"));
        }
    }
    // glslang counts a block active by use, where GL also counts every
    // shared and std140 block (OpenGL ES 3.0.6 §2.12.6), so an emitted
    // block may be missing from its list but not the reverse.
    for b in &r.blocks {
        if !p.blocks.contains(b) {
            errors.push(format!(
                "active uniform block {b} is not in the driver's list"
            ));
        }
    }
    errors
}

/// WebGL 2's identifier rules (WebGL 2.0, "Maximum GLSL Token Size", and
/// the reserved `webgl_` and `_webgl_` prefixes): the offending
/// identifiers of `text`.
fn webgl_identifier_errors(text: &str) -> Vec<String> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| w.starts_with("webgl_") || w.starts_with("_webgl_") || w.len() > 1024)
        .map(|w| w.chars().take(64).collect())
        .collect()
}

/// Compiles, links and emits one program into `dir` as the next of
/// `programs`, or records why it could not.
fn add_program(
    dir: &Path,
    name: &str,
    shaders: &[(Stage, &str)],
    bindings: &[(&str, u32)],
    programs: &mut Vec<Program>,
    failures: &mut String,
) {
    add_program_as(
        Version::V100,
        dir,
        name,
        shaders,
        bindings,
        programs,
        failures,
    );
}

/// [`add_program`] in a context that accepts `max`: an OpenGL ES 3.0
/// context compiles GLSL ES 3.00 as well as 1.00.
fn add_program_as(
    max: Version,
    dir: &Path,
    name: &str,
    shaders: &[(Stage, &str)],
    bindings: &[(&str, u32)],
    programs: &mut Vec<Program>,
    failures: &mut String,
) {
    let compiled: Vec<CompiledShader> = shaders
        .iter()
        .map(|(stage, source)| compile(*stage, max, &[source]))
        .collect();
    for c in compiled.iter().filter(|c| !c.ok()) {
        let _ = writeln!(
            failures,
            "  {name} ({:?}) does not compile:\n{}",
            c.stage,
            c.log()
        );
        return;
    }
    let of = |stage| {
        let mut it = compiled.iter().filter(move |c| c.stage == stage);
        match (it.next(), it.next()) {
            (Some(c), None) => Some(c),
            _ => None,
        }
    };
    let (Some(vertex), Some(fragment)) = (of(Stage::Vertex), of(Stage::Fragment)) else {
        let _ = writeln!(failures, "  {name}: no single vertex and fragment shader");
        return;
    };
    let bindings: Vec<(String, u32)> = bindings.iter().map(|(n, l)| (n.to_string(), *l)).collect();
    let program = link(LinkInput {
        vertex,
        fragment,
        attrib_bindings: &bindings,
        feedback: Default::default(),
    });
    if !program.ok() {
        let _ = writeln!(failures, "  {name} does not link:\n{}", program.log());
        return;
    }
    let e = emit(&program);
    for (what, text) in [("vertex", &e.vertex), ("fragment", &e.fragment)] {
        if !text.starts_with("#version 300 es\n") {
            let _ = writeln!(failures, "  {name} {what}: no '#version 300 es' first");
        }
        let bad = webgl_identifier_errors(text);
        if !bad.is_empty() {
            let _ = writeln!(
                failures,
                "  {name} {what}: identifiers WebGL refuses: {bad:?}"
            );
        }
    }
    let n = programs.len();
    let p = Program {
        case: String::from(name),
        vertex: dir.join(format!("p{n}.vert")),
        fragment: dir.join(format!("p{n}.frag")),
        uniforms: driver_map(&e),
        attributes: e.attributes.clone(),
        blocks: e.blocks.iter().map(|(_, n)| n.clone()).collect(),
    };
    std::fs::write(&p.vertex, &e.vertex).unwrap();
    std::fs::write(&p.fragment, &e.fragment).unwrap();
    programs.push(p);
}

/// The uniforms the driver names in the executor's interface table: the
/// program's own, the driver's depth uniform (ruling F11,
/// [`DEPTH_UNIFORM`]), its blend uniform (ruling F12, [`BLEND_UNIFORM`])
/// and its flip uniform (slice 5 ruling G9, [`FLIP_UNIFORM`]), which
/// every emitted program must read, and the elements of each stage's
/// swizzle uniform ([`SWIZZLE_UNIFORMS`]) where the stage declares one.
/// Their locations are the driver's choice; the reflection check
/// compares only paths.
fn driver_map(e: &Emitted) -> Vec<(i32, String)> {
    let mut map = e.uniforms.clone();
    map.push((-1, String::from(DEPTH_UNIFORM)));
    map.push((-1, String::from(BLEND_UNIFORM)));
    map.push((-1, String::from(FLIP_UNIFORM)));
    for (stage, name) in SWIZZLE_UNIFORMS.iter().enumerate() {
        if !e.swizzle[stage].is_empty() {
            map.extend((0..SWIZZLE_VECTORS).map(|i| (-1, format!("{name}[{i}]"))));
        }
    }
    map
}

/// A program whose names pass WebGL's 1024-character limit: a varying,
/// a uniform, a structure, its field and a function.
fn long_names_program() -> (String, String) {
    let long = |c: char| -> String { std::iter::repeat_n(c, 1100).collect() };
    let (v, u, s, f, g) = (long('v'), long('u'), long('S'), long('f'), long('g'));
    let vs = format!(
        "struct {s} {{ float {f}; }};\nuniform {s} {u};\nvarying vec4 {v};\n\
         float {g}(float x) {{ return x; }}\nattribute vec4 p;\n\
         void main() {{ {v} = p * {g}({u}.{f}); gl_Position = p; }}\n"
    );
    let fs = format!(
        "precision mediump float;\nstruct {s} {{ highp float {f}; }};\nuniform {s} {u};\n\
         varying vec4 {v};\nvoid main() {{ gl_FragColor = {v} * {u}.{f}; }}\n"
    );
    (vs, fs)
}

#[test]
fn oracle_reports_failures() {
    let tool = glslang();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("emit-oracle-control");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let conf = config(&tool, &dir);
    let good = dir.join("good.vert");
    let bad = dir.join("bad.frag");
    let other = dir.join("other.frag");
    std::fs::write(
        &good,
        "#version 300 es\nout highp vec4 v;\nvoid main() { v = vec4(0.0); gl_Position = v; }\n",
    )
    .unwrap();
    std::fs::write(
        &bad,
        "#version 300 es\nvoid main() { gl_FragColor = texture2D(s, vec2(0.0)); }\n",
    )
    .unwrap();
    std::fs::write(
        &other,
        "#version 300 es\nin highp vec3 v;\nout highp vec4 c;\nvoid main() { c = v.xyzz; }\n",
    )
    .unwrap();
    let errors = compile_errors(
        &tool,
        &conf,
        &dir,
        &[good.clone(), bad.clone(), other.clone()],
    );
    assert_eq!(
        errors.iter().map(|(f, _)| f.clone()).collect::<Vec<_>>(),
        [bad.clone()]
    );
    let pair = |fragment: &Path| Program {
        case: String::new(),
        vertex: good.clone(),
        fragment: fragment.to_path_buf(),
        uniforms: Vec::new(),
        attributes: Vec::new(),
        blocks: Vec::new(),
    };
    assert!(
        glslang_link(&tool, &conf, &pair(&other)).is_err(),
        "a type mismatch links"
    );
    assert!(webgl_identifier_errors("webgl_x _webgl_y ok").len() == 2);

    // The reflection check sees a path that is not active, an active
    // uniform with no driver location, and an input at another location.
    let rv = dir.join("refl.vert");
    let rf = dir.join("refl.frag");
    std::fs::write(
        &rv,
        "#version 300 es\nlayout(location=2) in highp vec4 a;\nuniform highp float u;\n\
         uniform highp float v[2];\nvoid main() { gl_Position = a * u * v[1]; }\n",
    )
    .unwrap();
    std::fs::write(
        &rf,
        "#version 300 es\nlayout(location=0) out highp vec4 c;\nvoid main() { c = vec4(1.0); }\n",
    )
    .unwrap();
    let mut p = Program {
        case: String::from("control"),
        vertex: rv,
        fragment: rf,
        uniforms: vec![
            (0, String::from("u")),
            (1, String::from("v[0]")),
            (2, String::from("v[1]")),
        ],
        attributes: vec![(2, String::from("a"))],
        blocks: Vec::new(),
    };
    let r = reflection(&glslang_link(&tool, &conf, &p).expect("the control links"));
    assert_eq!(reflection_errors(&p, &r), Vec::<String>::new());
    p.uniforms = vec![(0, String::from("w")), (1, String::from("v[0]"))];
    p.attributes = vec![(3, String::from("a"))];
    let errors = reflection_errors(&p, &r).join("\n");
    for expected in [
        "active uniform u has no driver location",
        "active uniform v[1] has no driver location",
        "input a is not declared at location 3",
        "inactive in the emitted program: {\"w\"}",
    ] {
        assert!(errors.contains(expected), "{expected:?} not in:\n{errors}");
    }

    // The operator lint sees each shape WebGL 2 refuses, and only those.
    let ops = dir.join("ops.vert");
    std::fs::write(
        &ops,
        "#version 300 es\nstruct S { highp float a[2]; highp float b; };\nuniform S u, w;\n\
         uniform highp float arr[2];\nuniform bool c;\nvoid g() {}\nvoid main() {\n\
         highp float k = 0.0;\n(g(), k);\nk += (k, arr)[1];\nk += (c ? u : w).b;\n\
         c ? g() : g();\nif (c) { g(); } else { g(); }\nk += (k, 1.0) + (c ? k : 1.0);\ngl_Position = vec4(k);\n}\n",
    )
    .unwrap();
    let out = glslang_outputs(&tool, &conf, &dir, std::slice::from_ref(&ops), &["-i"]);
    assert_eq!(out.len(), 1);
    assert!(!out[0].1.contains("ERROR: "), "{}", out[0].1);
    let refused = webgl_operator_errors(&out[0].1);
    assert_eq!(refused.len(), 4, "{refused:?}\n{}", out[0].1);
}

#[test]
fn emitted_corpus_programs_validate_and_link_as_glsl_es_300() {
    let tool = glslang();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("emit-oracle");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let conf = config(&tool, &dir);

    let corpus = staged_corpus::corpus();
    assert_eq!(
        (
            corpus.len(),
            corpus.iter().map(|(_, cases)| cases.len()).sum::<usize>()
        ),
        staged_corpus::Corpus::Gles2.size(),
        "the staged corpus is not the pinned one. Restage: {}",
        staged_corpus::stage_command()
    );

    let mut failures = String::new();
    let mut programs = Vec::new();
    let mut counts = (0, 0);
    for (_, cases) in corpus {
        for case in cases {
            match case.expect {
                Expect::Pass => counts.0 += 1,
                Expect::BuildSuccessful => counts.1 += 1,
                _ => continue,
            }
            let shaders: Vec<(Stage, &str)> = case
                .shaders
                .iter()
                .map(|(st, src)| (*st, src.as_str()))
                .collect();
            add_program(
                &dir,
                &case.name,
                &shaders,
                &[],
                &mut programs,
                &mut failures,
            );
        }
    }
    assert_eq!(counts, (1774, 4), "pass and build_successful cases");
    let corpus_programs = programs.len();
    for (name, vs, fs, bindings) in TARGETED {
        let shaders = [(Stage::Vertex, *vs), (Stage::Fragment, *fs)];
        add_program(&dir, name, &shaders, bindings, &mut programs, &mut failures);
    }
    let (vs, fs) = long_names_program();
    let shaders = [(Stage::Vertex, vs.as_str()), (Stage::Fragment, fs.as_str())];
    add_program(
        &dir,
        "long names",
        &shaders,
        &[],
        &mut programs,
        &mut failures,
    );
    assert_eq!(
        programs.len() - corpus_programs,
        TARGETED.len() + 1,
        "{failures}"
    );

    check_programs(&tool, &conf, &programs, &mut failures);
    for (case, ..) in INACTIVE {
        if !programs.iter().any(|p| p.case == *case) {
            let _ = writeln!(failures, "  INACTIVE lists {case}, which is not emitted");
        }
    }
    println!(
        "glslang validated and linked {} emitted programs: {corpus_programs} from the corpus \
         ({} pass, {} build_successful) and {} targeted",
        programs.len(),
        counts.0,
        counts.1,
        programs.len() - corpus_programs
    );
    assert!(
        failures.is_empty(),
        "emitted programs glslang refuses:\n{failures}"
    );
}

/// Compiles each emitted shader with glslang, lints it for the operators
/// WebGL 2 refuses, links each program's pair, and compares the
/// reflection with the driver's map, appending what fails to `failures`.
fn check_programs(tool: &str, conf: &Path, programs: &[Program], failures: &mut String) {
    // Each stage on its own.
    let files: Vec<PathBuf> = programs
        .iter()
        .flat_map(|p| [p.vertex.clone(), p.fragment.clone()])
        .collect();
    let mut compile_failed = BTreeSet::new();
    let (mut linted, mut refused_files) = (0, 0);
    for (file, messages) in glslang_outputs(tool, conf, &dir_of(programs), &files, &["-i"]) {
        let p = programs
            .iter()
            .find(|p| p.vertex == file || p.fragment == file)
            .unwrap();
        let source = || std::fs::read_to_string(&file).unwrap_or_default();
        if messages.contains("ERROR: ") {
            refused_files += 1;
            compile_failed.insert(p.case.clone());
            let _ = writeln!(
                failures,
                "  {} ({}) does not compile as GLSL ES 3.00:\n{messages}{}",
                p.case,
                file.display(),
                source()
            );
            continue;
        }
        linted += 1;
        let refused = webgl_operator_errors(&messages);
        if !refused.is_empty() {
            let _ = writeln!(
                failures,
                "  {} ({}) uses operators WebGL 2 refuses: {refused:?}\n{}",
                p.case,
                file.display(),
                source()
            );
        }
    }
    // Every file was reported, and each that compiled was linted.
    assert_eq!(linted + refused_files, files.len(), "glslang skipped files");

    // Both stages linked, in parallel, and their reflection compared with
    // the driver's map.
    let next = Mutex::new(0usize);
    let link_failures = Mutex::new(Vec::new());
    let reflected = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get().min(16));
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let i = {
                        let mut n = next.lock().unwrap();
                        let i = *n;
                        *n += 1;
                        i
                    };
                    let Some(p) = programs.get(i) else { break };
                    if compile_failed.contains(&p.case) {
                        continue;
                    }
                    match glslang_link(tool, conf, p) {
                        Ok(text) => {
                            let errors = reflection_errors(p, &reflection(&text));
                            reflected.lock().unwrap().push((i, errors));
                        }
                        Err(text) => link_failures.lock().unwrap().push((i, text)),
                    }
                }
            });
        }
    });
    let mut reflected = reflected.into_inner().unwrap();
    reflected.sort();
    let mut reflection_failures = 0;
    for (i, errors) in &reflected {
        let p = &programs[*i];
        if errors.is_empty() {
            continue;
        }
        reflection_failures += 1;
        let _ = writeln!(
            failures,
            "  {} ({}) reflects differently from the driver's map: {errors:?}",
            p.case,
            p.vertex.display()
        );
    }
    println!(
        "reflection: {} programs checked, {reflection_failures} differ",
        reflected.len()
    );
    let mut link_failures = link_failures.into_inner().unwrap();
    link_failures.sort();
    for (i, text) in link_failures {
        let p = &programs[i];
        let vs = std::fs::read_to_string(&p.vertex).unwrap_or_default();
        let fs = std::fs::read_to_string(&p.fragment).unwrap_or_default();
        let _ = writeln!(
            failures,
            "  {} does not link as GLSL ES 3.00:\n{text}--- vertex\n{vs}--- fragment\n{fs}",
            p.case
        );
    }
}

/// The directory the programs' files are in.
fn dir_of(programs: &[Program]) -> PathBuf {
    programs
        .first()
        .and_then(|p| p.vertex.parent())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// The GLES 3 corpus's programs expected to build, compiled as an OpenGL
/// ES 3.0 context compiles them, under the same checks.
#[test]
fn emitted_gles3_corpus_programs_validate_and_link_as_glsl_es_300() {
    let tool = glslang();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("emit-oracle-gles3");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let conf = config(&tool, &dir);

    let which = staged_corpus::Corpus::Gles3;
    let corpus = staged_corpus::corpus_of(which);
    assert_eq!(
        (
            corpus.len(),
            corpus.iter().map(|(_, cases)| cases.len()).sum::<usize>()
        ),
        which.size(),
        "the staged corpus is not the pinned one. Restage: {}",
        staged_corpus::stage_command()
    );
    let mut failures = String::new();
    let mut programs = Vec::new();
    let mut counts = (0, 0);
    for (_, cases) in corpus {
        for case in cases {
            match case.expect {
                Expect::Pass => counts.0 += 1,
                Expect::BuildSuccessful => counts.1 += 1,
                _ => continue,
            }
            let shaders: Vec<(Stage, &str)> = case
                .shaders
                .iter()
                .map(|(st, src)| (*st, src.as_str()))
                .collect();
            add_program_as(
                Version::V300,
                &dir,
                &case.name,
                &shaders,
                &[],
                &mut programs,
                &mut failures,
            );
        }
    }
    assert_eq!(counts, (3387, 74), "pass and build_successful cases");
    let corpus_programs = programs.len();
    for (name, vs, fs) in TARGETED_300 {
        let shaders = [(Stage::Vertex, *vs), (Stage::Fragment, *fs)];
        add_program_as(
            Version::V300,
            &dir,
            name,
            &shaders,
            &[],
            &mut programs,
            &mut failures,
        );
    }
    assert_eq!(
        programs.len() - corpus_programs,
        TARGETED_300.len(),
        "{failures}"
    );
    check_programs(&tool, &conf, &programs, &mut failures);
    for (case, ..) in INACTIVE_GLES3 {
        if !programs.iter().any(|p| p.case == *case) {
            let _ = writeln!(
                failures,
                "  INACTIVE_GLES3 lists {case}, which is not emitted"
            );
        }
    }
    println!(
        "glslang validated and linked {} emitted programs: {corpus_programs} of the GLES 3 \
         corpus ({} pass, {} build_successful) and {} targeted",
        programs.len(),
        counts.0,
        counts.1,
        TARGETED_300.len()
    );
    assert!(
        failures.is_empty(),
        "emitted programs glslang refuses:\n{failures}"
    );
}
