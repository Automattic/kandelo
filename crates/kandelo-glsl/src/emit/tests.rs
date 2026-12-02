use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::*;
use crate::{LinkInput, Stage, compile, link};

#[track_caller]
fn shader(stage: Stage, src: &str) -> CompiledShader {
    let c = compile(stage, &[src]);
    assert!(c.ok(), "expected {src:?} to compile:\n{}", c.log());
    c
}

#[track_caller]
fn emitted_with(v: &str, f: &str, bindings: &[(&str, u32)]) -> Emitted {
    let vs = shader(Stage::Vertex, v);
    let fs = shader(Stage::Fragment, f);
    let bindings: Vec<(String, u32)> = bindings.iter().map(|(n, i)| (n.to_string(), *i)).collect();
    let p = link(LinkInput {
        vertex: &vs,
        fragment: &fs,
        attrib_bindings: &bindings,
    });
    assert!(p.ok(), "expected to link:\n{v}\n{f}\n{}", p.log());
    emit(&p)
}

#[track_caller]
fn emitted(v: &str, f: &str) -> Emitted {
    emitted_with(v, f, &[])
}

const VS: &str = "void main() { gl_Position = vec4(0.0); }\n";
const FS: &str = "precision mediump float;\nvoid main() { gl_FragColor = vec4(1.0); }\n";

#[track_caller]
fn has(text: &str, needle: &str) {
    assert!(
        text.contains(needle),
        "expected {needle:?} in the emitted shader:\n{text}"
    );
}

#[track_caller]
fn lacks(text: &str, needle: &str) {
    assert!(
        !text.contains(needle),
        "expected no {needle:?} in the emitted shader:\n{text}"
    );
}

/// The identifier-like words of `text`, in order.
fn words(text: &str) -> Vec<&str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .collect()
}

#[test]
fn emits_version_300_es_first() {
    let v = "#define SCALE 2.0\nattribute vec4 pos;\nvarying vec4 v;\nvoid main() { v = pos * SCALE; \
             gl_Position = pos; }\n";
    let f = "precision mediump float;\nvarying vec4 v;\n#ifdef GL_ES\nvoid main() { gl_FragColor = v; }\n#endif\n";
    let e = emitted(v, f);
    for text in [&e.vertex, &e.fragment] {
        assert!(text.starts_with("#version 300 es\n"), "{text}");
        // Fully macro-expanded: no directive but the version.
        assert_eq!(text.matches('#').count(), 1, "{text}");
        for old in ["attribute", "varying", "gl_FragColor", "SCALE", "GL_ES"] {
            assert!(!words(text).contains(&old), "{old} in:\n{text}");
        }
    }
    has(&e.vertex, "2.0");
    has(&e.vertex, "layout(location=0) in highp vec4 _kpos;");
    has(&e.vertex, "out highp vec4 _kv;");
    has(&e.fragment, "in mediump vec4 _kv;");
    // gl_FragColor is a plain variable the wrapper main writes to the
    // output, folded by the blend uniform (ruling F12).
    has(&e.fragment, "highp vec4 _gFragColor;\n");
    has(&e.fragment, "layout(location=0) out highp vec4 _gFragOut;");
    assert_eq!(e.attributes, Vec::from([(0, String::from("_kpos"))]));
}

#[test]
fn renames_reserved_es3_identifiers() {
    // Identifiers of GLSL ES 1.00 that GLSL ES 3.00 reserves as keywords
    // or defines as built-in functions.
    let v = "attribute vec4 centroid;\nuniform float layout;\nvarying float smooth;\n\
             float uint(float x) { return x; }\nfloat texture(float x) { return x; }\n\
             float round(float x) { return x; }\n\
             void main() { float sample = uint(layout); smooth = texture(sample) + round(1.0); \
             gl_Position = centroid; }\n";
    let f = "precision mediump float;\nvarying float smooth;\nvoid main() { \
             gl_FragColor = vec4(smooth); }\n";
    let e = emitted(v, f);
    for name in [
        "centroid", "layout", "smooth", "uint", "texture", "round", "sample",
    ] {
        let renamed = format!("_k{name}");
        has(&e.vertex, &renamed);
        // `layout` stays only as the qualifier the emitter writes.
        let own = e.vertex.matches("layout(location=").count();
        let count = words(&e.vertex).iter().filter(|w| **w == name).count();
        let expected = if name == "layout" { own } else { 0 };
        assert_eq!(count, expected, "{name} is not renamed:\n{}", e.vertex);
    }
    assert_eq!(e.uniforms, Vec::from([(0, String::from("_klayout"))]));
    assert_eq!(e.attributes, Vec::from([(0, String::from("_kcentroid"))]));
}

#[test]
fn texture_function_mapping() {
    let v = "uniform sampler2D s;\nuniform samplerCube c;\nattribute vec4 p;\nvarying vec4 o;\n\
             void main() { o = texture2D(s, p.xy) + texture2DLod(s, p.xy, 1.0) \
             + texture2DProj(s, p.xyz) + texture2DProj(s, p) + texture2DProjLod(s, p.xyz, 1.0) \
             + texture2DProjLod(s, p, 1.0) + textureCube(c, p.xyz) + textureCubeLod(c, p.xyz, 1.0); \
             gl_Position = p; }\n";
    let f = "precision mediump float;\nuniform sampler2D t;\nuniform samplerCube d;\nvarying vec4 o;\n\
             void main() { gl_FragColor = o + texture2D(t, o.xy) + texture2D(t, o.xy, 0.5) \
             + texture2DProj(t, o.xyz, 0.5) + texture2DProj(t, o, 0.5) + textureCube(d, o.xyz) \
             + textureCube(d, o.xyz, 0.5); }\n";
    let e = emitted(v, f);
    for text in [&e.vertex, &e.fragment] {
        for old in [
            "texture2D",
            "texture2DLod",
            "texture2DProj",
            "texture2DProjLod",
            "textureCube",
            "textureCubeLod",
        ] {
            assert!(!words(text).contains(&old), "{old} in:\n{text}");
        }
    }
    has(&e.vertex, "texture(_ks, ");
    has(&e.vertex, "textureLod(_ks, ");
    has(&e.vertex, "textureProj(_ks, ");
    has(&e.vertex, "textureProjLod(_ks, ");
    has(&e.vertex, "texture(_kc, ");
    has(&e.vertex, "textureLod(_kc, ");
    has(&e.fragment, "texture(_kt, ");
    has(&e.fragment, "textureProj(_kt, ");
    has(&e.fragment, "texture(_kd, ");
    assert_eq!(
        words(&e.vertex).iter().filter(|w| **w == "texture").count(),
        2
    );
    assert_eq!(
        words(&e.vertex)
            .iter()
            .filter(|w| **w == "textureProjLod")
            .count(),
        2
    );
    assert_eq!(
        words(&e.fragment)
            .iter()
            .filter(|w| **w == "texture")
            .count(),
        4
    );
}

#[test]
fn fragdata_dynamic_index_via_temp() {
    let f = "precision mediump float;\nuniform int i;\nvoid main() { gl_FragData[i] = vec4(1.0); \
             if (i > 2) return; gl_FragData[0] += vec4(0.5); }\n";
    let e = emitted(VS, f);
    let t = &e.fragment;
    has(t, "highp vec4 _gFragData[1];");
    has(t, "layout(location=0) out highp vec4 _gFragOut;");
    lacks(t, "gl_FragData");
    // The user's main runs from a wrapper that copies the temporary out at
    // the end, after any return.
    has(t, "void _kmain() {");
    has(
        t,
        "void main() {\n  _kmain();\n  _gFragOut = clamp(_gFragData[0], _gFlip.z, _gFlip.w) * _gBlendSrc;\n}",
    );
    // The dynamic store is guarded: an out-of-range index writes nothing.
    assert_eq!(
        lines_between(t, "void _kmain() {", "(_gFragData[0] += vec4(0.5));"),
        [
            "void _kmain() {",
            "highp int _gt0;",
            // gl_FragData is mediump (§7.2), and so is the value stored.
            "mediump vec4 _gt1;",
            "(_gt0 = _ki, _gt1 = vec4(1.0), \
             ((_gt0 >= 0 && _gt0 < 1) ? (_gFragData[_gt0] = _gt1) : _gFragData[clamp(_gt0, 0, 0)]));",
            "if ((_ki > 2)) {",
            "return;",
            "}",
            "(_gFragData[0] += vec4(0.5));",
        ]
    );
}

#[test]
fn sampler_loop_index_select_chain() {
    let f = "precision mediump float;\nuniform sampler2D s[3];\nvarying vec4 o;\n\
             void main() { vec4 c = vec4(0.0); \
             for (int i = 0; i < 3; i++) { c += texture2D(s[i], o.xy); } gl_FragColor = c; }\n";
    let v = "attribute vec4 p;\nvarying vec4 o;\nvoid main() { o = p; gl_Position = p; }\n";
    let e = emitted(v, f);
    let t = &e.fragment;
    // The call becomes a helper that selects among the constant indices;
    // an index past the end selects the last element.
    has(
        t,
        "highp vec4 _gh0(lowp sampler2D _gr0[3], highp int _gi0_0, highp vec2 _gp1) {",
    );
    has(
        t,
        "return (_gi0_0 <= 0 ? texture(_gr0[0], _gp1) : _gi0_0 == 1 ? texture(_gr0[1], _gp1) : \
         texture(_gr0[2], _gp1));",
    );
    has(t, "_gh0(_ks, _ki, ");
    // No sampler array is indexed with anything but a literal.
    for array in ["_gr0[", "_ks["] {
        for (i, _) in t.match_indices(array) {
            let next = t.as_bytes()[i + array.len()];
            assert!(next.is_ascii_digit(), "{t}");
        }
    }
    // The helper comes before the function that calls it.
    assert!(t.find("_gh0(lowp").unwrap() < t.find("void main()").unwrap());
}

#[test]
fn dynamic_index_clamped() {
    let v = "uniform vec4 a[4];\nuniform mat3 m;\nuniform int i;\nattribute vec4 p;\n\
             void main() { vec4 v = a[i]; float x = v[i] + m[i].y + m[i][i]; \
             float t[5]; t[i] = x; v[i] += 1.0; t[i]++; t[2] = t[i + 1]; \
             gl_Position = p + v + vec4(t[0]); }\n";
    let e = emitted(v, FS);
    assert_eq!(
        lines_between(&e.vertex, "void _kmain() {", "}"),
        [
            "void _kmain() {",
            // Reads are clamped to the array, vector or matrix.
            "highp vec4 _kv = _ka[clamp(_ki, 0, 3)];",
            "highp float _kx = (_kv[clamp(_ki, 0, 3)] + _km[clamp(_ki, 0, 2)].y \
             + _km[clamp(_ki, 0, 2)][clamp(_ki, 0, 2)]);",
            "highp float _kt[5];",
            // Stores: the index, then the value, each evaluated once; the
            // store only in range, else the clamped element's value.
            "highp int _gt0;",
            "highp float _gt1;",
            "(_gt0 = _ki, _gt1 = _kx, \
             ((_gt0 >= 0 && _gt0 < 5) ? (_kt[_gt0] = _gt1) : _kt[clamp(_gt0, 0, 4)]));",
            "highp int _gt2;",
            "highp float _gt3;",
            "(_gt2 = _ki, _gt3 = 1.0, \
             ((_gt2 >= 0 && _gt2 < 4) ? (_kv[_gt2] += _gt3) : _kv[clamp(_gt2, 0, 3)]));",
            "highp int _gt4;",
            "(_gt4 = _ki, ((_gt4 >= 0 && _gt4 < 5) ? (_kt[_gt4]++) : _kt[clamp(_gt4, 0, 4)]));",
            // A constant index is written as its value.
            "(_kt[2] = _kt[clamp((_ki + 1), 0, 4)]);",
            "(gl_Position = (_kp + _kv + vec4(_kt[0])));",
            "}",
        ]
    );
}

#[test]
fn aliased_attributes_share_one_input() {
    let v = "attribute vec2 a;\nattribute vec4 b;\nattribute mat2 m;\nattribute vec3 c;\n\
             attribute float d;\nvarying vec4 o;\n\
             void main() { o = vec4(a, 0.0, 1.0) + b + vec4(m[1], c.xy) + vec4(d); \
             gl_Position = b; }\n";
    let f = "precision mediump float;\nvarying vec4 o;\nvoid main() { gl_FragColor = o; }\n";
    let e = emitted_with(v, f, &[("a", 3), ("b", 3), ("m", 5), ("c", 6), ("d", 0)]);
    let t = &e.vertex;
    // Location 3 holds a and b, 5-6 hold m's columns and c: one vec4
    // input per shared location, each name a view of it.
    has(t, "layout(location=3) in highp vec4 _ga3;");
    has(t, "layout(location=5) in highp vec4 _ga5;");
    has(t, "layout(location=6) in highp vec4 _ga6;");
    assert_eq!(t.matches("location=3").count(), 1, "{t}");
    has(t, "layout(location=0) in highp float _kd;");
    for name in ["_ka", "_kb", "_km", "_kc"] {
        assert!(!words(t).contains(&name), "{name} declared:\n{t}");
    }
    has(t, "(_ga3.xy)");
    has(t, "(_ga3)");
    has(t, "(mat2(_ga5.xy, _ga6.xy))");
    has(t, "(_ga6.xyz)");
    assert_eq!(
        e.attributes,
        Vec::from([
            (0, String::from("_kd")),
            (3, String::from("_ga3")),
            (5, String::from("_ga5")),
            (6, String::from("_ga6")),
        ])
    );
}

#[test]
fn invariance_only_on_outputs() {
    let v = "invariant varying vec4 v;\nvarying vec4 w;\ninvariant w;\ninvariant gl_Position;\n\
             attribute vec4 p;\nvoid main() { v = p; w = p; gl_Position = p; gl_PointSize = 1.0; }\n";
    let f = "precision mediump float;\ninvariant varying vec4 v;\ninvariant varying vec4 w;\n\
             invariant gl_FragCoord;\nvoid main() { gl_FragColor = v + w + gl_FragCoord; }\n";
    let e = emitted(v, f);
    has(&e.vertex, "invariant gl_Position;");
    lacks(&e.vertex, "invariant gl_PointSize;");
    has(&e.vertex, "invariant out highp vec4 _kv;");
    has(&e.vertex, "invariant out highp vec4 _kw;");
    assert!(!words(&e.fragment).contains(&"invariant"), "{}", e.fragment);
    has(&e.fragment, "in mediump vec4 _kv;");

    // `#pragma STDGL invariant(all)` reaches the vertex outputs.
    let v = "#pragma STDGL invariant(all)\nattribute vec4 p;\nvarying vec4 v;\n\
             void main() { v = p; gl_Position = p; }\n";
    let f =
        "precision mediump float;\ninvariant varying vec4 v;\nvoid main() { gl_FragColor = v; }\n";
    let e = emitted(v, f);
    has(&e.vertex, "invariant gl_Position;");
    has(&e.vertex, "invariant gl_PointSize;");
    has(&e.vertex, "invariant out highp vec4 _kv;");
    lacks(&e.vertex, "#pragma");
    assert!(!words(&e.fragment).contains(&"invariant"), "{}", e.fragment);
}

/// Every declaration of a float-, int- or sampler-based type in `text`
/// names its precision: such a type keyword followed by a name has a
/// precision qualifier before it.
#[track_caller]
fn precision_on_every_declaration(text: &str) {
    let w = words(text);
    let typed = |s: &str| {
        matches!(
            s,
            "float"
                | "int"
                | "vec2"
                | "vec3"
                | "vec4"
                | "ivec2"
                | "ivec3"
                | "ivec4"
                | "mat2"
                | "mat3"
                | "mat4"
                | "sampler2D"
                | "samplerCube"
        )
    };
    let mut checked = 0;
    for (i, &word) in w.iter().enumerate() {
        if !typed(word) {
            continue;
        }
        // A declaration: the type is followed by a name, not '(' or ';'.
        let next = w.get(i + 1).copied().unwrap_or("");
        let is_decl = next.starts_with("_k") || next.starts_with("_g") || next.starts_with("_l");
        let pos = nth_word_offset(text, i);
        let after = &text[pos + word.len()..];
        if !is_decl || after.starts_with('(') {
            continue;
        }
        let prev = if i == 0 { "" } else { w[i - 1] };
        assert!(
            matches!(prev, "lowp" | "mediump" | "highp") && prev != "precision",
            "{word} {next} has no precision qualifier:\n{text}"
        );
        checked += 1;
    }
    assert!(checked > 0, "no declarations checked:\n{text}");
}

/// The byte offset of the `n`th word of `text` (as [`words`] splits it).
fn nth_word_offset(text: &str, n: usize) -> usize {
    let mut count = 0;
    let mut in_word = false;
    for (i, c) in text.char_indices() {
        let w = c.is_ascii_alphanumeric() || c == '_';
        if w && !in_word {
            if count == n {
                return i;
            }
            count += 1;
        }
        in_word = w;
    }
    text.len()
}

#[test]
fn precision_explicit_everywhere() {
    let v = "struct S { float x; vec3 v[2]; int n; };\nuniform S s;\nuniform sampler2D tex;\n\
             attribute vec4 p;\nvarying vec2 uv;\n\
             float f(float a, out vec2 b, int c) { b = vec2(a); return a * float(c); }\n\
             void main() { vec2 q; float r = f(s.x, q, s.n); int k = 2; mat2 m = mat2(1.0); \
             uv = q * r * m + texture2D(tex, q).xy + float(k); gl_Position = p; }\n";
    let f = "precision mediump float;\nprecision lowp int;\nstruct T { float y; };\n\
             uniform samplerCube cube;\nvarying vec2 uv;\nuniform T t;\n\
             vec4 g(T u, samplerCube c) { int n = 1; return textureCube(c, vec3(uv, u.y)) * float(n); }\n\
             void main() { highp float h = 1.0; gl_FragColor = g(t, cube) * h; }\n";
    let e = emitted(v, f);
    precision_on_every_declaration(&e.vertex);
    precision_on_every_declaration(&e.fragment);
    // The resolved precisions: the vertex defaults are highp, the
    // fragment ones those the shader states.
    has(&e.vertex, "highp float _kx;");
    has(&e.vertex, "highp vec3 _kv[2];");
    has(&e.vertex, "uniform lowp sampler2D _ktex;");
    has(
        &e.vertex,
        "highp float _kf(highp float _ka, out highp vec2 _kb, highp int _kc)",
    );
    has(&e.fragment, "mediump float _ky;");
    has(&e.fragment, "uniform lowp samplerCube _kcube;");
    has(
        &e.fragment,
        "mediump vec4 _kg(_gsT _ku, lowp samplerCube _kc)",
    );
    has(&e.fragment, "lowp int _kn = 1;");
    has(&e.fragment, "highp float _kh = 1.0;");
    // The shader's own default precision statements are kept.
    has(&e.fragment, "precision mediump float;");
    has(&e.fragment, "precision lowp int;");
}

#[test]
fn constants_are_literals() {
    let v = "const float c = 2.0 * 3.0;\nconst vec2 w = vec2(c, -1.0);\nfloat g = c + 1.0;\n\
             struct S { float a; vec2 b; };\nconst S k = S(0.5, w);\n\
             void main() { gl_PointSize = float(gl_MaxDrawBuffers + gl_MaxVertexAttribs) + g + k.a; \
             gl_Position = vec4(w, c, k.b.x); }\n";
    let e = emitted(v, FS);
    let t = &e.vertex;
    has(t, "const highp float _kc = 6.0;");
    has(t, "const highp vec2 _kw = vec2(6.0, (-1.0));");
    has(t, "highp float _kg = 7.0;");
    has(t, "const _gsS _kk = _gsS(0.5, vec2(6.0, (-1.0)));");
    // Built-in constants keep their mediump precision (§7.4), which a bare
    // literal would lose in the expressions they take part in.
    has(t, "const mediump int _gMaxDrawBuffers = 1;\n");
    has(t, "const mediump int _gMaxVertexAttribs = 16;\n");
    lacks(t, "_gMaxTextureImageUnits");
    has(t, "(_gMaxDrawBuffers + _gMaxVertexAttribs)");
    lacks(t, "gl_Max");
}

#[test]
fn locals_hiding_parameters_are_renamed() {
    // GLSL ES 3.00 puts a function's parameters and body in one scope;
    // GLSL ES 1.00 nests the body (dEQP's
    // local_variable_hides_function_parameter).
    let v = "float f(float x) { float x = 2.0; { float x = 3.0; } return x; }\n\
             void main() { gl_Position = vec4(f(1.0)); }\n";
    let e = emitted(v, FS);
    let t = &e.vertex;
    has(t, "highp float _kf(highp float _kx) {");
    let local = t
        .lines()
        .find(|l| l.contains("= 2.0;"))
        .expect("the hiding local");
    assert!(local.contains("_gn"), "{t}");
    has(t, "highp float _kx = 3.0;");
}

#[test]
fn unreachable_functions_are_not_emitted() {
    let v = "float unused(float x) { return x; }\nfloat used(float x) { return x; }\n\
             float later(float x);\nvoid main() { gl_Position = vec4(used(1.0)); }\n";
    let e = emitted(v, FS);
    has(&e.vertex, "_kused(");
    lacks(&e.vertex, "_kunused");
    lacks(&e.vertex, "_klater");
}

#[test]
fn out_arguments_with_dynamic_indices_are_guarded() {
    let v = "uniform int i;\nvoid set(out float x, inout vec2 y, float z) { x = z; y += vec2(z); }\n\
             void main() { float t[3]; vec2 u[2]; set(t[i], u[i], 1.0); \
             gl_Position = vec4(t[0], u[0], 0.0); }\n";
    let e = emitted(v, FS);
    let t = &e.vertex;
    assert_eq!(
        lines_between(t, "void _kmain() {", "}"),
        [
            "void _kmain() {",
            "highp float _kt[3];",
            "highp vec2 _ku[2];",
            "highp float _gp0;",
            "highp int _gt1;",
            "highp vec2 _gp2;",
            "highp int _gt3;",
            "highp float _gp4;",
            // Every argument once, in order: the out argument's index, the
            // inout argument's index and its value read clamped, the in
            // argument. Then the call (void, so through a forwarder that
            // is an operand of ','), and then each out value stored back,
            // in argument order, only where its index is in range.
            "(_gt1 = _ki, _gt3 = _ki, _gp2 = _ku[clamp(_gt3, 0, 1)], _gp4 = 1.0, \
             _gw0(_gp0, _gp2, _gp4), ((_gt1 >= 0 && _gt1 < 3) ? (_kt[_gt1] = _gp0) : _gp0), \
             ((_gt3 >= 0 && _gt3 < 2) ? (_ku[_gt3] = _gp2) : _gp2));",
            "(gl_Position = vec4(_kt[0], _ku[0], 0.0));",
            "}",
        ]
    );
    assert_eq!(
        lines_between(
            t,
            "lowp int _gw0(out highp float _gp0, inout highp vec2 _gp1, highp float _gp2) {",
            "}"
        ),
        [
            "lowp int _gw0(out highp float _gp0, inout highp vec2 _gp1, highp float _gp2) {",
            "_kset(_gp0, _gp1, _gp2);",
            "return 0;",
            "}",
        ]
    );
}

#[test]
fn uniforms_map_driver_locations_to_emitted_paths() {
    let v = "struct L { vec3 k[2]; float w; };\nuniform L lights[2];\nuniform vec4 a[3];\n\
             uniform float b;\nvoid main() { gl_Position = vec4(lights[1].k[0], lights[0].w) + a[2] \
             + vec4(b + gl_DepthRange.near); }\n";
    let f = "precision mediump float;\nuniform highp float b;\nuniform sampler2D s;\n\
             void main() { gl_FragColor = vec4(b) + texture2D(s, vec2(0.0)); }\n";
    let e = emitted(v, f);
    let paths: Vec<&str> = e.uniforms.iter().map(|(_, p)| p.as_str()).collect();
    let locations: Vec<i32> = e.uniforms.iter().map(|(l, _)| *l).collect();
    assert_eq!(
        paths,
        [
            "_klights[0]._kk[0]",
            "_klights[0]._kk[1]",
            "_klights[0]._kw",
            "_klights[1]._kk[0]",
            "_klights[1]._kk[1]",
            "_klights[1]._kw",
            "_ka[0]",
            "_ka[1]",
            "_ka[2]",
            "_kb",
            "_ks",
        ]
    );
    assert_eq!(locations, (0..11).collect::<Vec<i32>>());
    // gl_DepthRange has no location: it is the driver's _gDepth (F11).
    has(&e.vertex, "_gDepth.x");
}

#[test]
fn standard_derivatives_extension() {
    let fs = |head: &str, body: &str| {
        format!("{head}precision mediump float;\nvarying vec2 v;\nvoid main() {{ {body} }}\n")
    };
    let use_them = "gl_FragColor = vec4(dFdx(v.x), dFdy(v), fwidth(v.y));";
    // Without the extension the functions do not exist, and a shader may
    // declare its own.
    assert!(!compile(Stage::Fragment, &[&fs("", use_them)]).ok());
    let own = "precision mediump float;\nfloat dFdx(float x) { return x; }\nvarying vec2 v;\n\
               void main() { gl_FragColor = vec4(dFdx(v.x)); }\n";
    assert!(compile(Stage::Fragment, &[own]).ok());
    for behavior in ["enable", "require"] {
        let head = format!("#extension GL_OES_standard_derivatives : {behavior}\n");
        let c = compile(Stage::Fragment, &[&fs(&head, use_them)]);
        assert!(c.ok(), "{behavior}: {}", c.log());
        assert!(c.log().is_empty(), "{behavior}: {}", c.log());
    }
    let warn = "#extension GL_OES_standard_derivatives : warn\n";
    let c = compile(Stage::Fragment, &[&fs(warn, use_them)]);
    assert!(c.ok(), "{}", c.log());
    assert!(c.log().contains("WARNING"), "{}", c.log());
    let off = "#extension GL_OES_standard_derivatives : enable\n#extension all : disable\n";
    assert!(!compile(Stage::Fragment, &[&fs(off, use_them)]).ok());
    // The macro is defined in both stages; the functions are fragment-only.
    let macro_check = "#if GL_OES_standard_derivatives != 1\n#error\n#endif\n";
    assert!(compile(Stage::Fragment, &[&fs(macro_check, "")]).ok());
    let vs = format!(
        "#extension GL_OES_standard_derivatives : enable\n{macro_check}\
         void main() {{ gl_Position = vec4(0.0); }}\n"
    );
    assert!(compile(Stage::Vertex, &[&vs]).ok());
    let vs_use = "#extension GL_OES_standard_derivatives : enable\nattribute float a;\n\
                  void main() { gl_Position = vec4(dFdx(a)); }\n";
    assert!(!compile(Stage::Vertex, &[vs_use]).ok());
    // GLSL ES 3.00 has them in its core: no directive is emitted.
    let head = "#extension GL_OES_standard_derivatives : enable\n";
    let v = "attribute vec2 p;\nvarying vec2 v;\nvoid main() { v = p; gl_Position = vec4(p, 0.0, 1.0); }\n";
    let e = emitted(v, &fs(head, use_them));
    has(&e.fragment, "dFdx(");
    has(&e.fragment, "dFdy(");
    has(&e.fragment, "fwidth(");
    lacks(&e.fragment, "#extension");
}

#[test]
fn egl_image_external_extension() {
    // GL_OES_EGL_image_external (slice 7 Task 1): `samplerExternalOES` is
    // a type where the extension is enabled, with texture2D and the two
    // texture2DProj, and lowp by default in both languages. WebGL 2 has
    // no external textures: it is emitted as a sampler2D, with no
    // directive.
    let fs = |head: &str| {
        format!(
            "{head}precision mediump float;\nvarying vec2 v;\nuniform samplerExternalOES tex;\n\
             void main() {{ gl_FragColor = texture2D(tex, v) + texture2DProj(tex, vec3(v, 1.0)) \
             + texture2DProj(tex, vec4(v, 0.0, 1.0)); }}\n"
        )
    };
    for behavior in ["enable", "require", "warn"] {
        let head = format!("#extension GL_OES_EGL_image_external : {behavior}\n");
        let c = compile(Stage::Fragment, &[&fs(&head)]);
        assert!(c.ok(), "{behavior}: {}", c.log());
    }
    // Without it the word is an ordinary identifier: the declaration is a
    // syntax error, and a shader may name a variable so.
    assert!(!compile(Stage::Fragment, &[&fs("")]).ok());
    let own = "precision mediump float;\nfloat samplerExternalOES = 1.0;\n\
               void main() { gl_FragColor = vec4(samplerExternalOES); }\n";
    assert!(compile(Stage::Fragment, &[own]).ok(), "{}", compile(Stage::Fragment, &[own]).log());
    // The macro is defined to 1.
    let macro_check = "#if GL_OES_EGL_image_external != 1\n#error\n#endif\n";
    assert!(compile(Stage::Fragment, &[&format!("{macro_check}{FS}")]).ok());
    // A default precision statement takes it; no bias or LOD forms exist.
    let head = "#extension GL_OES_EGL_image_external : require\n";
    let precision = format!("{head}precision highp samplerExternalOES;\nprecision mediump float;\n\
                             uniform samplerExternalOES t;\nvoid main() {{ gl_FragColor = texture2D(t, vec2(0.0)); }}\n");
    assert!(compile(Stage::Fragment, &[&precision]).ok());
    let bias = format!("{head}precision mediump float;\nuniform samplerExternalOES t;\n\
                        void main() {{ gl_FragColor = texture2D(t, vec2(0.0), 1.0); }}\n");
    assert!(!compile(Stage::Fragment, &[&bias]).ok());
    let v = "attribute vec2 p;\nvarying vec2 v;\nvoid main() { v = p; gl_Position = vec4(p, 0.0, 1.0); }\n";
    let e = emitted(v, &fs(head));
    has(&e.fragment, "sampler2D");
    lacks(&e.fragment, "samplerExternalOES");
    lacks(&e.fragment, "#extension");
    // Reflection names the extension's type.
    let vs = shader(Stage::Vertex, v);
    let fsc = shader(Stage::Fragment, &fs(head));
    let p = link(LinkInput { vertex: &vs, fragment: &fsc, attrib_bindings: &[] });
    assert!(p.ok(), "{}", p.log());
    let tex = p.uniforms.iter().find(|u| u.name == "tex").expect("an active uniform");
    assert_eq!(tex.ty, crate::reflect::gl::SAMPLER_EXTERNAL_OES);
}

#[test]
fn emission_is_bounded_on_a_small_stack() {
    // Close to the deepest nesting the parser allows (each level is a
    // parenthesis and a unary operator), emitted on a 256 KiB stack.
    let depth = crate::MAX_NESTING / 2 - 2;
    let mut e = String::from("p.x");
    for _ in 0..depth {
        e = format!("(-{e})");
    }
    let v = format!("attribute vec4 p;\nvoid main() {{ float x = {e}; gl_Position = vec4(x); }}\n");
    let handle = std::thread::Builder::new()
        .stack_size(256 << 10)
        .spawn(move || {
            let e = emitted(&v, FS);
            e.vertex.len()
        })
        .unwrap();
    assert!(handle.join().unwrap() > 0);
}

/// The lines of `text` from the one equal to `first` (trimmed), up to and
/// including the one equal to `last`.
#[track_caller]
fn lines_between<'a>(text: &'a str, first: &str, last: &str) -> Vec<&'a str> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let a = lines
        .iter()
        .position(|l| *l == first)
        .unwrap_or_else(|| panic!("no line {first:?} in:\n{text}"));
    let b = a + lines[a..]
        .iter()
        .position(|l| *l == last)
        .unwrap_or_else(|| panic!("no line {last:?} after {first:?} in:\n{text}"));
    lines[a..=b].to_vec()
}

#[test]
fn void_operands_call_forwarders() {
    // WebGL 2 refuses void operands of ',' and void '?:' (WebGL 2.0,
    // "Disallowed variants of GLSL ES 3.00 operators"): a void call there
    // calls a forwarder that returns 0.
    let v = "void f(inout float x) { x += 1.0; }\nvoid g() {}\nuniform bool c;\n\
             void main() { float k = 0.0; (f(k), k); k++, f(k); c ? f(k) : g(); \
             c ? (k++, g()) : f(k); for (int i = 0; i < 2; i++, g()) {} g(); \
             gl_Position = vec4(k); }\n";
    let e = emitted(v, FS);
    assert_eq!(
        lines_between(&e.vertex, "lowp int _gw0(inout highp float _gp0) {", "}"),
        [
            "lowp int _gw0(inout highp float _gp0) {",
            "_kf(_gp0);",
            "return 0;",
            "}"
        ]
    );
    assert_eq!(
        lines_between(&e.vertex, "lowp int _gw1() {", "}"),
        ["lowp int _gw1() {", "_kg();", "return 0;", "}"]
    );
    assert_eq!(
        lines_between(
            &e.vertex,
            "highp float _kk = 0.0;",
            "(gl_Position = vec4(_kk));"
        ),
        [
            "highp float _kk = 0.0;",
            "(_gw0(_kk), _kk);",
            "((_kk++), _gw0(_kk));",
            "(_kc ? _gw0(_kk) : _gw1());",
            "(_kc ? ((_kk++), _gw1()) : _gw0(_kk));",
            "for (highp int _ki = 0; (_ki < 2); ((_ki++), _gw1())) {",
            "}",
            // A void call standing alone stays as it is.
            "_kg();",
            "(gl_Position = vec4(_kk));",
        ]
    );
}

#[test]
fn array_operands_are_not_sequenced_or_selected() {
    // WebGL 2 refuses ',' operands and '?:' results that are arrays or
    // structures containing arrays.
    let v = "struct S { float a[2]; float b; };\nuniform S u, w;\nuniform float arr[2];\n\
             uniform bool c;\nfloat h(S s, float y[2]) { return s.b + y[1]; }\n\
             void main() { float k = 0.0; k += (k, arr)[1]; k += h((k, u), arr); \
             k += (c ? u : w).b; (u, k); (arr, k++); gl_Position = vec4(k); }\n";
    let e = emitted(v, FS);
    let t = &e.vertex;
    assert_eq!(
        lines_between(
            t,
            "highp float[2] _gq0(lowp int _gd, highp float _gv[2]) {",
            "}"
        ),
        [
            "highp float[2] _gq0(lowp int _gd, highp float _gv[2]) {",
            "return _gv;",
            "}"
        ]
    );
    assert_eq!(
        lines_between(t, "_gsS _gq1(lowp int _gd, _gsS _gv) {", "}"),
        ["_gsS _gq1(lowp int _gd, _gsS _gv) {", "return _gv;", "}"]
    );
    assert_eq!(
        lines_between(t, "lowp int _ga2(out _gsS _gd, _gsS _gv) {", "}"),
        [
            "lowp int _ga2(out _gsS _gd, _gsS _gv) {",
            "_gd = _gv;",
            "return 0;",
            "}"
        ]
    );
    assert_eq!(
        lines_between(t, "highp float _kk = 0.0;", "(gl_Position = vec4(_kk));"),
        [
            "highp float _kk = 0.0;",
            // The sequence's value comes from a forwarder taking the
            // earlier operands' value and the last operand.
            "(_kk += _gq0((_kk, 0), _karr)[1]);",
            "(_kk += _kh(_gq1((_kk, 0), _ku), _karr));",
            // The selection copies the chosen branch into a temporary,
            // which a forwarder then yields: one branch evaluated.
            "_gsS _gt0;",
            "(_kk += _gq1((_kc ? _ga2(_gt0, _ku) : _ga2(_gt0, _kw)), _gt0)._kb);",
            // An array operand whose value is discarded and that has no
            // effect is left out.
            "(_kk);",
            "((_kk++));",
            "(gl_Position = vec4(_kk));",
        ]
    );
}

#[test]
fn sampler_operands_of_sequences_and_selections_do_not_compile() {
    // GLSL ES 1.00.17 §4.1.7: a sampler is an operand only of indexing,
    // field selection and parentheses, and a value holding one exists
    // only as a uniform or a parameter.
    let fs = |decls: &str, body: &str| {
        format!("precision mediump float;\n{decls}\nvoid main() {{ {body} }}\n")
    };
    let s = "struct S { sampler2D s; float f; };\nuniform S u, w;\nuniform sampler2D a, b;\n\
             uniform bool c;\nvec4 g(S x) { return texture2D(x.s, vec2(x.f)); }";
    for body in [
        "gl_FragColor = texture2D((1.0, a), vec2(0.0));",
        "gl_FragColor = texture2D(c ? a : b, vec2(0.0));",
        "gl_FragColor = g(c ? u : w);",
        "gl_FragColor = g((1.0, u));",
        "gl_FragColor = vec4((c ? u : w).f);",
    ] {
        let c = compile(Stage::Fragment, &[&fs(s, body)]);
        assert!(!c.ok(), "{body} compiles");
        assert!(c.log().contains("§4.1.7"), "{body}: {}", c.log());
    }
    assert!(
        compile(
            Stage::Fragment,
            &[&fs(s, "gl_FragColor = g(u) + texture2D(a, vec2(0.0));")]
        )
        .ok()
    );
}

#[test]
fn guarded_calls_keep_webgl_operands() {
    let v = "uniform int i;\nuniform float arr[2];\nvoid set(out float x, float z) { x = z; }\n\
             void take(float y[2], out float x) { x = y[0]; }\n\
             void main() { float t[3]; float k = 1.0; set(t[i], k); take(arr, t[i]); \
             (set(t[i], 2.0), k); gl_Position = vec4(t[0], k, 0.0, 0.0); }\n";
    let e = emitted(v, FS);
    let t = &e.vertex;
    assert_eq!(
        lines_between(
            t,
            "lowp int _gw0(out highp float _gp0, highp float _gp1) {",
            "}"
        ),
        [
            "lowp int _gw0(out highp float _gp0, highp float _gp1) {",
            "_kset(_gp0, _gp1);",
            "return 0;",
            "}"
        ]
    );
    assert_eq!(
        lines_between(
            t,
            "highp float _kt[3];",
            "(gl_Position = vec4(_kt[0], _kk, 0.0, 0.0));"
        ),
        [
            "highp float _kt[3];",
            "highp float _kk = 1.0;",
            "highp float _gp0;",
            "highp int _gt1;",
            "highp float _gp2;",
            // Arguments in order into temporaries, the call, then the
            // guarded store of the out argument.
            "(_gt1 = _ki, _gp2 = _kk, _gw0(_gp0, _gp2), \
             ((_gt1 >= 0 && _gt1 < 3) ? (_kt[_gt1] = _gp0) : _gp0));",
            "highp float _gp3;",
            "highp int _gt4;",
            // The array argument, which nothing after it can change, is
            // passed in place.
            "(_gt4 = _ki, _gw1(_karr, _gp3), ((_gt4 >= 0 && _gt4 < 3) ? (_kt[_gt4] = _gp3) : _gp3));",
            "highp float _gp5;",
            "highp int _gt6;",
            "highp float _gp7;",
            // As an operand of ',', the void call's value is an int.
            "((_gt6 = _ki, _gp7 = 2.0, _gw0(_gp5, _gp7), \
             ((_gt6 >= 0 && _gt6 < 3) ? (_kt[_gt6] = _gp5) : _gp5), 0), _kk);",
            "(gl_Position = vec4(_kt[0], _kk, 0.0, 0.0));",
        ]
    );
}

fn float_text(f: f32) -> String {
    let mut t = String::new();
    super::stage::float_literal(f, &mut t);
    t
}

#[test]
fn float_literals_at_the_edges_are_bits() {
    // Values a range-checked or denormal-flushing decimal parser could
    // refuse or change (|f| >= 1e38, 0 < |f| < 1e-37) are their bits.
    let cases: &[(f32, &str)] = &[
        (0.0, "0.0"),
        (-0.0, "(-0.0)"),
        (1.5, "1.5"),
        (-2.5, "(-2.5)"),
        (f32::from_bits(1), "intBitsToFloat(1)"),
        (-f32::from_bits(1), "intBitsToFloat((-2147483647))"),
        (f32::from_bits(0x007f_ffff), "intBitsToFloat(8388607)"),
        (f32::MIN_POSITIVE, "intBitsToFloat(8388608)"),
        (f32::MAX, "intBitsToFloat(2139095039)"),
        (f32::MIN, "intBitsToFloat((-8388609))"),
        (f32::INFINITY, "intBitsToFloat(2139095040)"),
        (f32::NEG_INFINITY, "intBitsToFloat((-8388608))"),
        // Across Rust's switch to exponent form (at 1e16 and 1e-5).
        (1e15, "1000000000000000.0"),
        (1e16, "1e16"),
        (1e-4, "0.0001"),
        (1e-5, "1e-5"),
        (-1e-5, "(-1e-5)"),
        (1e37, "1e37"),
        (9.999999e37, "9.999999e37"),
        (1e38, "intBitsToFloat(2123789977)"),
        (1e-37, "1e-37"),
        (9.999999e-38, "intBitsToFloat(34086121)"),
        (1e-38, "intBitsToFloat(7136238)"),
    ];
    for &(f, text) in cases {
        assert_eq!(float_text(f), text, "{f:e}");
    }
}

/// `text` as `float_literal` writes it, read back.
fn parse_float_text(text: &str) -> f32 {
    if let Some(bits) = text
        .strip_prefix("intBitsToFloat(")
        .and_then(|t| t.strip_suffix(')'))
    {
        let bits = bits.trim_start_matches('(').trim_end_matches(')');
        return f32::from_bits(bits.parse::<i32>().unwrap() as u32);
    }
    match text.strip_prefix("(-").and_then(|t| t.strip_suffix(')')) {
        Some(t) => -t.parse::<f32>().unwrap(),
        None => text.parse::<f32>().unwrap(),
    }
}

#[test]
fn float_literals_round_trip() {
    // Every exponent with mantissas at both ends and between, both signs,
    // then a pseudo-random sweep of bit patterns.
    let mut bits: Vec<u32> = Vec::new();
    for exponent in 0..=255u32 {
        for mantissa in [0, 1, 2, 0x40_0000, 0x55_5555, 0x7f_fffe, 0x7f_ffff] {
            let b = (exponent << 23) | mantissa;
            bits.push(b);
            bits.push(b | 0x8000_0000);
        }
    }
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    for _ in 0..200_000 {
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        bits.push((x >> 32) as u32);
    }
    for b in bits {
        let f = f32::from_bits(b);
        let text = float_text(f);
        let back = parse_float_text(&text);
        assert_eq!(back.to_bits(), b, "{text} for {b:#010x}");
        let decimal = !text.starts_with("intBitsToFloat");
        if decimal {
            // A decimal literal of GLSL ES: digits with a point or an
            // exponent, in the range read unchanged.
            let t = text.trim_start_matches("(-").trim_end_matches(')');
            assert!(t.contains('.') || t.contains('e'), "{text}");
            assert!(f == 0.0 || (1e-37..1e38).contains(&f.abs()), "{text}");
        }
    }
}

#[test]
fn temporaries_take_the_precision_they_stand_for() {
    // A stored value takes its l-value's precision, an argument its
    // parameter's, a result its function's. Indices, compound values and
    // built-ins' arguments have no knowable precision and are highp.
    let f = "precision mediump float;\nuniform int i;\nuniform lowp sampler2D s[2];\n\
             lowp float set(out lowp float x, float z) { x = z; return z; }\n\
             void main() { lowp float t[3]; mediump vec4 v; highp float h[2]; \
             t[i] = 1.0; v[i] = 2.0; h[i] += 1.0; float r = set(t[i], 1.0); \
             for (int k = 0; k < 2; k++) { v += texture2D(s[k], v.xy); } \
             gl_FragColor = v + vec4(t[0], h[0], r, 0.0); }\n";
    let e = emitted(VS, f);
    let t = &e.fragment;
    let last = "mediump float _kr = (_gt7 = _ki, _gp8 = 1.0, _gp9 = _kset(_gp6, _gp8), \
                ((_gt7 >= 0 && _gt7 < 3) ? (_kt[_gt7] = _gp6) : _gp6), _gp9);";
    assert_eq!(
        lines_between(t, "lowp float _kt[3];", last),
        [
            "lowp float _kt[3];",
            "mediump vec4 _kv;",
            "highp float _kh[2];",
            "highp int _gt0;",
            "lowp float _gt1;",
            "(_gt0 = _ki, _gt1 = 1.0, \
             ((_gt0 >= 0 && _gt0 < 3) ? (_kt[_gt0] = _gt1) : _kt[clamp(_gt0, 0, 2)]));",
            "highp int _gt2;",
            "mediump float _gt3;",
            "(_gt2 = _ki, _gt3 = 2.0, \
             ((_gt2 >= 0 && _gt2 < 4) ? (_kv[_gt2] = _gt3) : _kv[clamp(_gt2, 0, 3)]));",
            "highp int _gt4;",
            "highp float _gt5;",
            "(_gt4 = _ki, _gt5 = 1.0, \
             ((_gt4 >= 0 && _gt4 < 2) ? (_kh[_gt4] += _gt5) : _kh[clamp(_gt4, 0, 1)]));",
            "lowp float _gp6;",
            "highp int _gt7;",
            "mediump float _gp8;",
            "lowp float _gp9;",
            last,
        ]
    );
    // The sampler array keeps its precision in the helper; the built-in's
    // coordinate and result have none to keep.
    has(
        t,
        "highp vec4 _gh0(lowp sampler2D _gr0[2], highp int _gi0_0, highp vec2 _gp1) {",
    );
}

#[test]
fn anonymous_structures_are_named_by_their_fields() {
    // Identical anonymous structures share one definition and one name,
    // whatever else a stage declares, so a uniform has one type in both
    // stages (GLSL ES 3.00.6 §4.3.5 matches structures by name).
    let v = "uniform struct { vec4 x; } a;\nuniform struct { vec4 x; } b;\n\
             uniform struct { vec4 y; } c;\n\
             void main() { gl_Position = a.x + b.x + c.y; }\n";
    let f = "precision mediump float;\nuniform struct { highp vec4 x; } b;\n\
             void main() { gl_FragColor = b.x; }\n";
    let e = emitted(v, f);
    let declared = |text: &str, var: &str| -> String {
        let line = text
            .lines()
            .find(|l| l.starts_with("uniform ") && l.ends_with(&format!(" {var};")))
            .unwrap_or_else(|| panic!("no uniform {var} in:\n{text}"));
        String::from(line.split(' ').nth(1).unwrap())
    };
    let ty = declared(&e.vertex, "_kb");
    assert!(ty.starts_with("_gs0x"), "{}", e.vertex);
    assert_eq!(declared(&e.vertex, "_ka"), ty);
    assert_eq!(declared(&e.fragment, "_kb"), ty);
    assert_ne!(declared(&e.vertex, "_kc"), ty);
    assert_eq!(
        e.vertex.matches(&format!("struct {ty} {{")).count(),
        1,
        "{}",
        e.vertex
    );
    assert_eq!(
        e.fragment.matches(&format!("struct {ty} {{")).count(),
        1,
        "{}",
        e.fragment
    );
}

#[test]
fn point_size_is_clamped_to_the_reported_range() {
    // GLES 2.0.25 §3.3: a point's size is clamped to the implementation's
    // range, which the driver reports as [1, 64]
    // (`kgpu_stream::limits::ALIASED_POINT_SIZE_RANGE`). The renderer
    // clamps only to its own, larger, range, so the wrapper main clamps to
    // the reported one after the user's main (slice 4b Task 7: dEQP
    // rasterization.limits.points on WebKit drew a size-80 point).
    let v = "attribute vec4 p;\nuniform float s;\nuniform bool b;\n\
             void main() { gl_Position = p; gl_PointSize = s; if (b) return; gl_PointSize = 2.0 * s; }\n";
    let e = emitted(v, FS);
    assert!(
        e.vertex.ends_with(
            "void main() {\n  _kmain();\n  gl_Position.z *= _gDepth.w;\n  gl_Position.y *= _gFlip.x;\n  \
             gl_PointSize = clamp(gl_PointSize, 1.0, 64.0);\n}\n"
        ),
        "{}",
        e.vertex
    );
    assert_eq!(super::POINT_SIZE_RANGE, [1.0, 64.0]);
    // A shader that writes no point size gets no clamp of an undefined one.
    let e = emitted("attribute vec4 p;\nvoid main() { gl_Position = p; }\n", FS);
    lacks(&e.vertex, "gl_PointSize");
}

#[test]
fn vertex_main_negates_z_under_the_depth_uniform() {
    // Ruling F11: the driver sends WebGL a reversed depth range ordered
    // and sets _gDepth.w to -1, so window z is GLES's (§2.12.1). The user's
    // main runs as _kmain, so an early return still reaches the negation.
    let v = "attribute vec4 p;\nuniform bool b;\n\
             void main() { if (b) { gl_Position = -p; return; } gl_Position = p; }\n";
    let e = emitted(v, FS);
    has(&e.vertex, "uniform highp vec4 _gDepth;\n");
    has(&e.vertex, "void _kmain() {");
    assert!(
        e.vertex.ends_with("void main() {\n  _kmain();\n  gl_Position.z *= _gDepth.w;\n  gl_Position.y *= _gFlip.x;\n}\n"),
        "{}",
        e.vertex
    );
    assert_eq!(e.vertex.matches("void main()").count(), 1, "{}", e.vertex);
    // A fragment shader that does not read gl_DepthRange has no use for it.
    lacks(&e.fragment, "_gDepth");
    // A prototype of main is renamed with it.
    let e = emitted("void main();\nvoid main() { gl_Position = vec4(0.0); }\n", FS);
    has(&e.vertex, "void _kmain();");
    assert_eq!(DEPTH_UNIFORM, "_gDepth");
}

/// Neither WebGL's `gl_DepthRange` nor its structure is named.
#[track_caller]
fn no_builtin_depth_range(text: &str) {
    let w = words(text);
    assert!(
        !w.contains(&"gl_DepthRange") && !w.contains(&"gl_DepthRangeParameters"),
        "{text}"
    );
}

#[test]
fn depth_range_reads_the_driver_uniform() {
    // §7.5's gl_DepthRange is the driver's _gDepth (near, far, diff),
    // never WebGL's built-in, which holds the ordered range sent and,
    // on Firefox, can read another uniform
    // (FIREFOX-VERTEX-DEPTH-RANGE-UNIFORM).
    let v = "attribute vec4 p;\nvoid main() { gl_Position = p * gl_DepthRange.diff \
             + vec4(gl_DepthRange.near, gl_DepthRange.far, 0.0, 0.0); }\n";
    let f = "precision mediump float;\n\
             void main() { gl_FragColor = vec4(gl_DepthRange.near, gl_DepthRange.far, gl_DepthRange.diff, 1.0); }\n";
    let e = emitted(v, f);
    for text in [&e.vertex, &e.fragment] {
        has(text, "uniform highp vec4 _gDepth;\n");
        has(text, "_gDepth.x");
        has(text, "_gDepth.y");
        has(text, "_gDepth.z");
        no_builtin_depth_range(text);
        // Fields alone need no structure.
        lacks(text, "struct");
    }
    // The structure as a value is built from the uniform, under a type of
    // the emitter's own (a user structure cannot be named _gsgl_...).
    let f = "precision mediump float;\n\
             float far(gl_DepthRangeParameters r) { return r.far; }\n\
             void main() { gl_DepthRangeParameters r = gl_DepthRange; \
             gl_FragColor = vec4(r.near, far(gl_DepthRange), r.diff, 1.0); }\n";
    let e = emitted(VS, f);
    has(
        &e.fragment,
        "struct _gsgl_DepthRangeParameters {\n  highp float near;\n  highp float far;\n  highp float diff;\n};\n",
    );
    has(
        &e.fragment,
        "_gsgl_DepthRangeParameters(_gDepth.x, _gDepth.y, _gDepth.z)",
    );
    has(&e.fragment, "_kr.near");
    no_builtin_depth_range(&e.fragment);
    // The definition comes before anything that names the type.
    let def = e.fragment.find("struct _gsgl_").unwrap();
    assert!(def < e.fragment.find("_kfar").unwrap(), "{}", e.fragment);
    lacks(&e.vertex, "struct");
}

#[test]
fn fragment_output_is_clamped_and_folded_by_the_blend_uniform() {
    // Ruling F12: WebGL refuses a constant-color factor against a
    // constant-alpha one in the RGB pair. The driver folds the source RGB
    // factor, a constant, into the fragment output and blends with ONE.
    // The color is clamped to the draw target's bounds before blending
    // (_gFlip.zw: [0, 1] for a fixed-point color buffer, §4.1.8; none for
    // a floating-point one): clamp, then scale, is what GL blends with.
    // The user's main runs as _kmain, so an early return or a write after
    // another still reaches the output.
    let f = "precision mediump float;\nuniform bool b;\n\
             void main() { gl_FragColor = vec4(2.0); if (b) return; gl_FragColor = vec4(-1.0); }\n";
    let e = emitted(VS, f);
    let t = &e.fragment;
    has(t, "uniform highp vec4 _gBlendSrc;\n");
    has(t, "highp vec4 _gFragColor;\n");
    lacks(t, "out highp vec4 _gFragColor");
    has(t, "layout(location=0) out highp vec4 _gFragOut;\n");
    has(t, "void _kmain() {");
    assert!(
        t.ends_with("void main() {\n  _kmain();\n  _gFragOut = clamp(_gFragColor, _gFlip.z, _gFlip.w) * _gBlendSrc;\n}\n"),
        "{t}"
    );
    assert_eq!(t.matches("void main()").count(), 1, "{t}");
    // gl_FragData's element 0 is the output, folded the same way.
    let f = "precision mediump float;\nvoid main() { gl_FragData[0] = vec4(0.5); }\n";
    let e = emitted(VS, f);
    has(&e.fragment, "uniform highp vec4 _gBlendSrc;\n");
    assert!(
        e.fragment
            .ends_with("void main() {\n  _kmain();\n  _gFragOut = clamp(_gFragData[0], _gFlip.z, _gFlip.w) * _gBlendSrc;\n}\n"),
        "{}",
        e.fragment
    );
    // A shader that writes no color has no output to fold (GLES leaves
    // the color undefined) and keeps its own main.
    let f = "precision mediump float;\nvoid main() { discard; }\n";
    let e = emitted(VS, f);
    lacks(&e.fragment, "_gBlendSrc");
    lacks(&e.fragment, "_kmain");
    // The vertex shader has no use for it.
    lacks(&e.vertex, "_gBlendSrc");
    assert_eq!(BLEND_UNIFORM, "_gBlendSrc");
}

// --- Window y flip (slice 5 ruling G9, `FLIP_UNIFORM`) ---

/// The emitted pair validated by glslangValidator as GLSL ES 3.00, as the
/// emit oracle validates every corpus shader.
fn glslang_accepts(e: &Emitted) {
    let dir = std::env::temp_dir().join(format!("kandelo-glsl-flip-{}-{:?}", std::process::id(), std::thread::current().id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text) in [("p.vert", &e.vertex), ("p.frag", &e.fragment)] {
        std::fs::write(dir.join(name), text).unwrap();
    }
    let out = std::process::Command::new("glslangValidator")
        .args(["-l", "p.vert", "p.frag"])
        .current_dir(&dir)
        .output()
        .expect("glslangValidator runs (the dev shell provides it)");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.status.success(), "{}\n{}\n{}", String::from_utf8_lossy(&out.stdout), e.vertex, e.fragment);
}

#[test]
fn flip_negates_clip_y() {
    let e = emitted(VS, FS);
    has(&e.vertex, "uniform highp vec4 _gFlip;\n");
    assert!(
        e.vertex.ends_with("  gl_Position.z *= _gDepth.w;\n  gl_Position.y *= _gFlip.x;\n}\n"),
        "{}",
        e.vertex
    );
    assert_eq!(super::FLIP_UNIFORM, "_gFlip");
    glslang_accepts(&e);
}

#[test]
fn flip_frag_coord_y() {
    // gl_FragCoord.y reads _gFlip.y + _gFlip.x * y: H - y for a window of
    // height H, y itself otherwise. x, z and w are unchanged.
    let fs = "precision mediump float;\nvoid main() { gl_FragColor = gl_FragCoord / 64.0; }\n";
    let e = emitted(VS, fs);
    has(&e.fragment, "uniform highp vec4 _gFlip;\n");
    has(&e.fragment, "vec4(gl_FragCoord.x, (_gFlip.y + _gFlip.x * gl_FragCoord.y), gl_FragCoord.z, gl_FragCoord.w)");
    glslang_accepts(&e);
}

#[test]
fn flip_dfdy_sign() {
    let fs = "#extension GL_OES_standard_derivatives : enable\nprecision mediump float;\nvarying vec2 v;\n\
              void main() { gl_FragColor = vec4(dFdx(v.x), dFdy(v), fwidth(v.y)); }\n";
    let vs = "attribute vec2 p;\nvarying vec2 v;\nvoid main() { v = p; gl_Position = vec4(p, 0.0, 1.0); }\n";
    let e = emitted(vs, fs);
    has(&e.fragment, "(_gFlip.x * dFdy(");
    // dFdx and fwidth (a sum of magnitudes) are unchanged.
    lacks(&e.fragment, "_gFlip.x * dFdx(");
    lacks(&e.fragment, "_gFlip.x * fwidth(");
    glslang_accepts(&e);
}

#[test]
fn flip_point_coord_t() {
    // §3.3: t's origin is the point's upper left in window space, so a
    // flipped window reverses t about the point's center.
    let fs = "precision mediump float;\nvoid main() { gl_FragColor = vec4(gl_PointCoord, 0.0, 1.0); }\n";
    let e = emitted(VS, fs);
    has(&e.fragment, "vec2(gl_PointCoord.x, (0.5 + _gFlip.x * (gl_PointCoord.y - 0.5)))");
    glslang_accepts(&e);
}
