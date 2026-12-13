use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::*;
use crate::reflect::gl;
use crate::{Stage, Version, compile};

#[track_caller]
fn shader(stage: Stage, src: &str) -> CompiledShader {
    let c = compile(stage, Version::V100, &[src]);
    assert!(c.ok(), "expected {src:?} to compile:\n{}", c.log());
    c
}

/// A vertex shader: `decls`, then `body` in main.
fn vs(decls: &str, body: &str) -> String {
    format!("{decls}\nvoid main() {{\n{body}\ngl_Position = vec4(0.0);\n}}\n")
}

/// A fragment shader with default float precision.
fn fs(decls: &str, body: &str) -> String {
    format!("precision mediump float;\n{decls}\nvoid main() {{\n{body}\n}}\n")
}

fn link_with(v: &str, f: &str, bindings: &[(&str, u32)]) -> LinkedProgram {
    let v = shader(Stage::Vertex, v);
    let f = shader(Stage::Fragment, f);
    let bindings: Vec<(String, u32)> = bindings.iter().map(|(n, i)| (n.to_string(), *i)).collect();
    link(LinkInput {
        vertex: &v,
        fragment: &f,
        attrib_bindings: &bindings,
        feedback: Default::default(),
    })
}

#[track_caller]
fn links(v: &str, f: &str) -> LinkedProgram {
    let p = link_with(v, f, &[]);
    assert!(p.ok(), "expected to link:\n{v}\n{f}\n{}", p.log());
    p
}

/// The program must fail to link with `fragment` in its first error, and
/// a log of well-formed `ERROR: <string>:<line>: ` lines.
#[track_caller]
fn fails_with(v: &str, f: &str, bindings: &[(&str, u32)], fragment: &str) {
    let p = link_with(v, f, bindings);
    let log = p.log();
    assert!(!p.ok(), "expected a link failure:\n{v}\n{f}");
    let first = log.lines().find(|l| l.starts_with("ERROR: ")).unwrap_or("");
    assert!(
        first.contains(fragment),
        "expected '{fragment}' in the first error, got:\n{log}"
    );
    for line in log.lines() {
        let rest = line.strip_prefix("ERROR: ").expect("an error line");
        let mut parts = rest.splitn(3, ':');
        assert!(parts.next().unwrap().parse::<u32>().is_ok(), "{line}");
        assert!(parts.next().unwrap().parse::<u32>().is_ok(), "{line}");
        assert!(parts.next().unwrap().starts_with(' '), "{line}");
    }
}

#[track_caller]
fn fails(v: &str, f: &str, fragment: &str) {
    fails_with(v, f, &[], fragment)
}

#[test]
fn shaders_must_compile_and_match_their_stages() {
    let v = shader(Stage::Vertex, &vs("", ""));
    let f = shader(Stage::Fragment, &fs("", ""));
    let bad = compile(Stage::Fragment, Version::V100, &["void main() { x; }"]);
    assert!(!bad.ok());
    let p = link(LinkInput {
        vertex: &v,
        fragment: &bad,
        attrib_bindings: &[],
        feedback: Default::default(),
    });
    assert!(!p.ok());
    assert!(p.log().contains("did not compile"), "{}", p.log());
    let p = link(LinkInput {
        vertex: &f,
        fragment: &v,
        attrib_bindings: &[],
        feedback: Default::default(),
    });
    assert!(!p.ok());
    assert!(p.log().contains("not a vertex shader"), "{}", p.log());
    assert!(
        link(LinkInput {
            vertex: &v,
            fragment: &f,
            attrib_bindings: &[],
            feedback: Default::default(),
        })
        .ok()
    );
}

#[test]
fn varying_type_mismatch_fails() {
    // §4.3.5: the types of a varying declared in both shaders match.
    fails(
        &vs("varying float v;", "v = 1.0;"),
        &fs("varying vec2 v;", "gl_FragColor = vec4(v, 0.0, 0.0);"),
        "'v'",
    );
    // Even when the fragment shader does not use it.
    fails(
        &vs("varying float v;", "v = 1.0;"),
        &fs("varying vec2 v;", ""),
        "type",
    );
    fails(
        &vs("varying vec4 v[2];", "v[0] = vec4(1.0);"),
        &fs("varying vec4 v[3];", "gl_FragColor = v[0];"),
        "type",
    );
    // Precision may differ.
    links(
        &vs("varying highp vec4 v;", "v = vec4(1.0);"),
        &fs("varying lowp vec4 v;", "gl_FragColor = v;"),
    );
    // A fragment varying it statically uses must be declared by the
    // vertex shader; one it only declares need not be, and the vertex
    // shader may declare extra ones.
    fails(
        &vs("", ""),
        &fs("varying vec4 v;", "if (false) gl_FragColor = v;"),
        "not declared by the vertex shader",
    );
    let p = links(
        &vs("varying vec4 extra;", "extra = vec4(1.0);"),
        &fs("varying vec4 unused;", ""),
    );
    let names: Vec<&str> = p.varyings.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(names, ["extra", "unused"]);
    assert!(p.varyings[0].in_vertex && p.varyings[0].vertex_used && !p.varyings[0].in_fragment);
    assert!(p.varyings[1].in_fragment && !p.varyings[1].fragment_used);
}

#[test]
fn varying_invariance_mismatch_fails() {
    // §4.6.4: invariance of a varying declared in both matches.
    fails(
        &vs("invariant varying vec4 v;", "v = vec4(1.0);"),
        &fs("varying vec4 v;", "gl_FragColor = v;"),
        "invarian",
    );
    fails(
        &vs("varying vec4 v;", "v = vec4(1.0);"),
        &fs("invariant varying vec4 v;", "gl_FragColor = v;"),
        "invarian",
    );
    let p = links(
        &vs("varying vec4 v; invariant v;", "v = vec4(1.0);"),
        &fs("invariant varying vec4 v;", "gl_FragColor = v;"),
    );
    assert!(p.varyings[0].invariant);
}

/// Task 3 review item 6: `#pragma STDGL invariant(all)` in the vertex
/// shader makes its varyings invariant (§4.6.1), and the fragment
/// shader's pragma reaches only its outputs. So a vertex-only pragma
/// needs the fragment shader to declare the varying invariant (dEQP's
/// `pragmas.pragma_vertex` does), and a fragment-only pragma matches
/// plain vertex varyings (`pragmas.pragma_fragment`).
#[test]
fn invariant_all_pragma_at_link() {
    let pragma = "#pragma STDGL invariant(all)\n";
    fails(
        &format!("{pragma}{}", vs("varying vec4 v;", "v = vec4(1.0);")),
        &fs("varying vec4 v;", "gl_FragColor = v;"),
        "invarian",
    );
    links(
        &format!("{pragma}{}", vs("varying vec4 v;", "v = vec4(1.0);")),
        &fs("invariant varying vec4 v;", "gl_FragColor = v;"),
    );
    links(
        &vs("varying vec4 v;", "v = vec4(1.0);"),
        &format!("{pragma}{}", fs("varying vec4 v;", "gl_FragColor = v;")),
    );
}

#[test]
fn fragcoord_requires_position_invariance() {
    // §4.6.4: gl_FragCoord invariant only if gl_Position is; likewise
    // gl_PointCoord and gl_PointSize.
    fails(
        &vs("", ""),
        &fs("invariant gl_FragCoord;", "gl_FragColor = gl_FragCoord;"),
        "gl_Position",
    );
    links(
        &vs("invariant gl_Position;", ""),
        &fs("invariant gl_FragCoord;", "gl_FragColor = gl_FragCoord;"),
    );
    // gl_Position invariant alone is fine.
    links(&vs("invariant gl_Position;", ""), &fs("", ""));
    fails(
        &vs("", "gl_PointSize = 1.0;"),
        &fs(
            "invariant gl_PointCoord;",
            "gl_FragColor = vec4(gl_PointCoord, 0.0, 1.0);",
        ),
        "gl_PointSize",
    );
    links(
        &vs("invariant gl_PointSize;", "gl_PointSize = 1.0;"),
        &fs(
            "invariant gl_PointCoord;",
            "gl_FragColor = vec4(gl_PointCoord, 0.0, 1.0);",
        ),
    );
}

#[test]
fn uniform_precision_mismatch_fails() {
    // §4.3.4: uniforms of one name have the same type and precision.
    fails(
        &vs("uniform highp float u;", "gl_PointSize = u;"),
        &fs("uniform mediump float u;", "gl_FragColor = vec4(u);"),
        "precision",
    );
    // The vertex default is highp, so an unqualified float differs from
    // a mediump-default fragment one.
    fails(
        &vs("uniform float u;", "gl_PointSize = u;"),
        &fs("uniform float u;", "gl_FragColor = vec4(u);"),
        "precision",
    );
    // Even when one stage does not use it.
    fails(
        &vs("uniform highp vec4 u;", ""),
        &fs("uniform lowp vec4 u;", ""),
        "precision",
    );
    fails(
        &vs("uniform highp vec4 u;", ""),
        &fs("uniform highp vec3 u;", ""),
        "type",
    );
    fails(
        &vs("uniform highp vec4 u[2];", ""),
        &fs("uniform highp vec4 u[3];", ""),
        "type",
    );
    links(
        &vs(
            "uniform mediump float u; uniform bool b;",
            "gl_PointSize = b ? u : 0.0;",
        ),
        &fs(
            "uniform float u; uniform bool b;",
            "gl_FragColor = vec4(b ? u : 0.0);",
        ),
    );
    // §4.2.4: structures match by name, field names, types and
    // precisions, recursively.
    let s = |def: &str| format!("struct S {{ {def} }}; uniform S s;");
    for (v, f, what) in [
        (
            "mediump float a; mediump float b;",
            "mediump float a;",
            "type",
        ),
        ("mediump int a;", "mediump float a;", "type"),
        ("highp float a;", "mediump float a;", "precision"),
        ("mediump float a;", "mediump float b;", "type"),
        ("lowp float a;", "float a;", "precision"),
    ] {
        fails(&vs(&s(v), "gl_PointSize = 1.0;"), &fs(&s(f), ""), what);
    }
    fails(
        &vs("struct S { mediump float a; }; uniform S s;", ""),
        &fs("struct T { mediump float a; }; uniform T s;", ""),
        "type",
    );
    let nested =
        "struct A { mediump vec2 x; }; struct S { A a[2]; mediump float b; }; uniform S s;";
    links(
        &vs(nested, "gl_PointSize = s.a[1].x.y + s.b;"),
        &fs(nested, "gl_FragColor = vec4(s.b);"),
    );
    fails(
        &vs(nested, ""),
        &fs(&nested.replace("mediump vec2 x", "lowp vec2 x"), ""),
        "precision",
    );
}

#[test]
fn attribute_location_assignment_and_aliasing() {
    let decls = "attribute vec4 a; attribute mat3 m; attribute vec2 b; attribute float unused;";
    let body = "gl_PointSize = a.x + m[0][0] + b.y;";
    let f = fs("", "");
    // Unbound attributes take the lowest free locations; a matrix takes
    // consecutive columns. Inactive attributes are not reported.
    let p = link_with(&vs(decls, body), &f, &[]);
    assert!(p.ok(), "{}", p.log());
    let names: Vec<(&str, u32, i32)> = p
        .attributes
        .iter()
        .map(|a| (a.name.as_str(), a.ty, a.location))
        .collect();
    assert_eq!(
        names,
        [
            ("a", gl::FLOAT_VEC4, 3),
            ("m", gl::FLOAT_MAT3, 0),
            ("b", gl::FLOAT_VEC2, 4)
        ]
    );
    assert!(p.attributes.iter().all(|a| a.size == 1));
    assert_eq!(p.attrib_location("m"), 0);
    assert_eq!(p.attrib_location("unused"), -1);
    assert_eq!(p.attrib_location("nothing"), -1);
    // Bindings apply first (bindings of absent or inactive names are
    // ignored); the rest fill the lowest free locations around them; a
    // later binding of a name replaces an earlier one.
    let p = link_with(
        &vs(decls, body),
        &f,
        &[("a", 7), ("m", 1), ("unused", 0), ("ghost", 2), ("a", 0)],
    );
    assert!(p.ok(), "{}", p.log());
    assert_eq!(
        (
            p.attrib_location("a"),
            p.attrib_location("m"),
            p.attrib_location("b")
        ),
        (0, 1, 4)
    );
    assert!(p.aliases.is_empty());
    // Aliased bindings link (§2.10.4), and the aliasing is recorded,
    // matrix columns included.
    let p = link_with(&vs(decls, body), &f, &[("a", 2), ("m", 1), ("b", 2)]);
    assert!(p.ok(), "{}", p.log());
    assert_eq!(
        p.aliases,
        [AttribAlias {
            location: 2,
            names: Vec::from(["a".to_string(), "m".to_string(), "b".to_string()]),
        }]
    );
    // A binding must leave room for a matrix's columns.
    fails_with(&vs(decls, body), &f, &[("m", 14)], "'m'");
    fails_with(&vs(decls, body), &f, &[("a", 16)], "'a'");
    // The unbound ones must still find room.
    let all = (0..16)
        .map(|i| format!("attribute vec4 a{i};"))
        .collect::<String>();
    let use_all = (0..16).map(|i| format!("a{i}.x + ")).collect::<String>();
    let p = links(&vs(&all, &format!("gl_PointSize = {use_all} 0.0;")), &f);
    let mut locations: Vec<i32> = p.attributes.iter().map(|a| a.location).collect();
    locations.sort();
    assert_eq!(locations, (0..16).collect::<Vec<_>>());
    // 16 slots exactly: three mat4, a mat3 and a vec4 fit unbound, but
    // not with the vec4 bound where it splits the free slots.
    let crowd = vs(
        "attribute mat4 m0; attribute mat4 m1; attribute mat4 m2; attribute vec4 a; \
         attribute mat3 m3;",
        "gl_PointSize = m0[0][0] + m1[0][0] + m2[0][0] + a.x + m3[0][0];",
    );
    assert!(link_with(&crowd, &f, &[]).ok());
    fails_with(&crowd, &f, &[("a", 13)], "no room");
}

#[test]
fn too_many_attributes_fails() {
    let f = fs("", "");
    let decls = (0..17)
        .map(|i| format!("attribute float a{i};"))
        .collect::<String>();
    let sum = (0..17).map(|i| format!("a{i} + ")).collect::<String>();
    let v = vs(&decls, &format!("gl_PointSize = {sum} 0.0;"));
    // 17 active attributes need 17 locations: the link fails, with one
    // error, its message in one piece.
    assert_eq!(
        link_with(&v, &f, &[]).log(),
        "ERROR: 0:0: the vertex shader's 17 active attributes need 17 generic attribute \
         locations, more than 16 (§2.10.4, L0004)\n"
    );
    // The limit is on locations: 17 attributes aliased in pairs (and one
    // alone) take 9 and link, each active and reported (dEQP's
    // attribute_location.bind_aliasing.max_cond cases).
    let bindings: Vec<(String, u32)> = (0..17).map(|i| (format!("a{i}"), i / 2)).collect();
    let refs: Vec<(&str, u32)> = bindings.iter().map(|(n, i)| (n.as_str(), *i)).collect();
    let p = link_with(&v, &f, &refs);
    assert!(p.ok(), "{}", p.log());
    assert_eq!(p.attributes.len(), 17);
    assert_eq!(p.aliases.len(), 8);
    assert_eq!(p.attrib_location("a16"), 8);
    // Bound ones take their locations, so 16 aliased onto location 0 and
    // one more unbound attribute still fit.
    let bindings: Vec<(String, u32)> = (0..16).map(|i| (format!("a{i}"), 0)).collect();
    let refs: Vec<(&str, u32)> = bindings.iter().map(|(n, i)| (n.as_str(), *i)).collect();
    assert!(link_with(&v, &f, &refs).ok());
    // Declared but unused ones do not count.
    links(&vs(&decls, "gl_PointSize = a0;"), &f);
}

#[test]
fn uniform_reflection_arrays_and_structs() {
    let v = vs(
        "struct L { vec3 pos; float k[2]; }; uniform L lights[2]; uniform mat4 mvp; \
         uniform vec4 unused;",
        "gl_Position = mvp * vec4(lights[1].pos, lights[0].k[1]);",
    );
    let f = fs(
        "uniform sampler2D tex[2]; uniform lowp vec4 tint; uniform bool on;",
        "gl_FragColor = on ? tint * texture2D(tex[1], vec2(0.0)) : vec4(gl_DepthRange.far);",
    );
    let p = links(&v, &f);
    let got: Vec<(&str, u32, i32, i32)> = p
        .uniforms
        .iter()
        .map(|u| (u.name.as_str(), u.ty, u.size, u.location_base))
        .collect();
    assert_eq!(
        got,
        [
            ("lights[0].pos", gl::FLOAT_VEC3, 1, 0),
            ("lights[0].k[0]", gl::FLOAT, 2, 1),
            ("lights[1].pos", gl::FLOAT_VEC3, 1, 3),
            ("lights[1].k[0]", gl::FLOAT, 2, 4),
            ("mvp", gl::FLOAT_MAT4, 1, 6),
            ("tex[0]", gl::SAMPLER_2D, 2, 7),
            ("tint", gl::FLOAT_VEC4, 1, 9),
            ("on", gl::BOOL, 1, 10),
            ("gl_DepthRange.near", gl::FLOAT, 1, -1),
            ("gl_DepthRange.far", gl::FLOAT, 1, -1),
            ("gl_DepthRange.diff", gl::FLOAT, 1, -1),
        ]
    );
    assert_eq!(p.uniform_locations, 11);
    let precision = |n: &str| p.uniforms.iter().find(|u| u.name == n).unwrap().precision;
    assert_eq!(precision("mvp"), Some(Precision::High));
    assert_eq!(precision("tint"), Some(Precision::Low));
    assert_eq!(precision("tex[0]"), Some(Precision::Low));
    assert_eq!(precision("on"), None);
    // Static uses of the built-ins.
    assert!(p.uses.position && p.uses.frag_color);
    assert!(!p.uses.frag_data && !p.uses.point_size && !p.uses.frag_coord);
    assert!(p.uses.depth_range);
}

#[test]
fn depth_uses_are_static_uses_in_either_stage() {
    // The driver lowers a reversed depth range only for a program that
    // reads neither gl_FragCoord nor gl_DepthRange (kandelo-gl draw_state).
    let none = links(&vs("", "gl_Position = vec4(0.0);"), &fs("", "gl_FragColor = vec4(1.0);"));
    assert!(!none.uses.frag_coord && !none.uses.depth_range);
    let vertex = links(&vs("", "gl_Position = vec4(gl_DepthRange.far);"), &fs("", "gl_FragColor = vec4(1.0);"));
    assert!(vertex.uses.depth_range && !vertex.uses.frag_coord);
    let fragment = links(&vs("", "gl_Position = vec4(0.0);"), &fs("", "gl_FragColor = gl_FragCoord;"));
    assert!(fragment.uses.frag_coord && !fragment.uses.depth_range);
}

#[test]
fn location_lookup_forms() {
    let p = links(
        &vs(
            "struct L { vec3 pos; float k[2]; }; uniform L lights[2]; uniform float a[3]; \
             uniform vec4 x;",
            "gl_Position = vec4(lights[1].pos, lights[0].k[1] + a[2]) + x;",
        ),
        &fs("", ""),
    );
    let at = |n: &str| p.uniform_location(n);
    // §2.10.4: an array by name, name[0] or name[i].
    assert_eq!((at("a"), at("a[0]"), at("a[1]"), at("a[2]")), (6, 6, 7, 8));
    assert_eq!(at("a[3]"), -1);
    assert_eq!((at("lights[0].pos"), at("lights[1].pos")), (0, 3));
    assert_eq!((at("lights[0].k"), at("lights[0].k[1]")), (1, 2));
    assert_eq!(at("lights[1].k[1]"), 5);
    assert_eq!(at("x"), 9);
    // Not a uniform name: a structure, an element of an array of
    // structures, a component, white space, malformed indices, gl_.
    for bad in [
        "lights",
        "lights[0]",
        "lights.pos",
        "x[0]",
        "x.x",
        "a[-1]",
        "a[01]",
        "a[ 1]",
        "a [1]",
        "a[1",
        "a[]",
        "a[1][0]",
        "a[99999999999999999999]",
        "gl_DepthRange.near",
        "",
    ] {
        assert_eq!(at(bad), -1, "{bad:?}");
    }
}

#[test]
fn samplers_count_against_unit_limits() {
    // Each active sampler, array elements included, counts against its
    // stage's limit (16 and 16) and the combined one (32), §2.10.4.
    let samplers = |n: u32| {
        (
            format!("uniform sampler2D s[{n}];"),
            (0..n)
                .map(|i| format!("texture2D(s[{i}], vec2(0.0)) + "))
                .collect::<String>(),
        )
    };
    let (d16, u16) = samplers(16);
    let (d17, u17) = samplers(17);
    links(
        &vs("", ""),
        &fs(&d16, &format!("gl_FragColor = {u16} vec4(0.0);")),
    );
    fails(
        &vs("", ""),
        &fs(&d17, &format!("gl_FragColor = {u17} vec4(0.0);")),
        "sampler",
    );
    let vdecl = "uniform sampler2D vt[16];";
    let vuse = (0..16)
        .map(|i| format!("texture2DLod(vt[{i}], vec2(0.0), 0.0) + "))
        .collect::<String>();
    links(
        &vs(vdecl, &format!("gl_Position = {vuse} vec4(0.0);")),
        &fs(&d16, &format!("gl_FragColor = {u16} vec4(0.0);")),
    );
    // A sampler used by both stages counts twice against the combined
    // limit, which 16 + 16 reaches exactly.
    let shared = "uniform sampler2D s[16];";
    let vshared = (0..16)
        .map(|i| format!("texture2DLod(s[{i}], vec2(0.0), 0.0) + "))
        .collect::<String>();
    links(
        &vs(shared, &format!("gl_Position = {vshared} vec4(0.0);")),
        &fs(&d16, &format!("gl_FragColor = {u16} vec4(0.0);")),
    );
    // Unused samplers do not count.
    links(&vs("", ""), &fs(&d17, "gl_FragColor = vec4(0.0);"));
}

#[test]
fn uniform_and_varying_packing_limits() {
    let v_uniforms = |n: u32| vs(&format!("uniform vec4 u[{n}];"), "gl_Position = u[0];");
    // 254: two of WebGL's 256 are the driver's depth (F11) and flip (G9)
    // uniforms.
    links(&v_uniforms(254), &fs("", ""));
    fails(&v_uniforms(255), &fs("", ""), "uniform");
    // 222: two of WebGL's 224 are the driver's blend (F12) and flip (G9)
    // uniforms.
    let f_uniforms = |n: u32| fs(&format!("uniform vec4 u[{n}];"), "gl_FragColor = u[0];");
    links(&vs("", ""), &f_uniforms(222));
    fails(&vs("", ""), &f_uniforms(223), "uniform");
    // A fragment shader's gl_DepthRange is the driver's depth uniform, a
    // whole vec4 row (F11), not three floats that could share the
    // columns a vec3 array leaves free.
    let f_vec3 = |n: u32, depth: bool| {
        let read = if depth { " + gl_DepthRange.near" } else { "" };
        fs(&format!("uniform vec3 u[{n}];"), &format!("gl_FragColor = vec4(u[0]{read}, 1.0);"))
    };
    links(&vs("", ""), &f_vec3(222, false));
    fails(&vs("", ""), &f_vec3(223, false), "uniform");
    links(&vs("", ""), &f_vec3(221, true));
    fails(&vs("", ""), &f_vec3(222, true), "uniform");
    links(&vs("", ""), &fs("uniform vec4 u[221];", "gl_FragColor = u[0] + gl_DepthRange.far;"));
    fails(&vs("", ""), &fs("uniform vec4 u[222];", "gl_FragColor = u[0] + gl_DepthRange.far;"), "uniform");
    // A vertex shader's gl_DepthRange reads the driver's depth uniform,
    // which every emitted vertex shader declares and the 255 already
    // leaves out (F11): it costs nothing, in the packing or in the count
    // of leaves against the grid and the sampler units.
    let v_depth = |n: u32, extra: &str, read: &str| {
        vs(
            &format!("uniform vec4 u[{n}];{extra}"),
            &format!("gl_Position = u[0] + vec4(gl_DepthRange.near{read});"),
        )
    };
    links(&v_depth(254, "", ""), &fs("", ""));
    fails(&v_depth(255, "", ""), &fs("", ""), "uniform");
    // 1,016 float leaves fill the grid's cells and 16 samplers its units:
    // gl_DepthRange's three floats would be one leaf too many.
    let full = vs(
        "uniform float a[254], b[254], c[254], d[254]; uniform sampler2D s[16];",
        "gl_Position = vec4(a[0], b[0], c[0], d[0]) \
         + texture2DLod(s[0], vec2(0.0), 0.0) + vec4(gl_DepthRange.near);",
    );
    links(&full, &fs("", ""));
    // Both stages reading it: the fragment row counts there only.
    links(
        &v_depth(254, "", ""),
        &fs("uniform vec4 w[221];", "gl_FragColor = w[0] + gl_DepthRange.diff;"),
    );
    // Unused uniforms do not count; a mat2 takes two rows.
    links(
        &vs(
            "uniform vec4 u[254]; uniform vec4 w;",
            "gl_Position = u[0];",
        ),
        &fs("", ""),
    );
    fails(
        &vs(
            "uniform vec4 u[253]; uniform mat2 m;",
            "gl_Position = u[0] + m[0].xyxy;",
        ),
        &fs("", ""),
        "uniform",
    );
    // Varyings: 15 rows; only those both stages use count, with
    // gl_FragCoord, gl_FrontFacing and gl_PointCoord when the fragment
    // shader uses them.
    let varyings = |n: u32| {
        (
            vs(&format!("varying vec4 v[{n}];"), "v[0] = vec4(1.0);"),
            fs(&format!("varying vec4 v[{n}];"), "gl_FragColor = v[0];"),
        )
    };
    let (v15, f15) = varyings(15);
    links(&v15, &f15);
    let (v16, f16) = varyings(16);
    fails(&v16, &f16, "varying");
    let v14 = vs("varying vec4 v[14];", "v[0] = vec4(1.0);");
    links(
        &v14,
        &fs("varying vec4 v[14];", "gl_FragColor = v[0] + gl_FragCoord;"),
    );
    fails(
        &v14,
        &fs(
            "varying vec4 v[14];",
            "gl_FragColor = v[0] + gl_FragCoord + vec4(gl_PointCoord, 0.0, 0.0);",
        ),
        "varying",
    );
    // The vertex shader writing more than fits is fine when the fragment
    // shader reads no more than fits.
    links(&v16, &fs("", ""));
}

#[test]
fn called_functions_must_be_defined() {
    fails(&vs("float f();", "gl_PointSize = f();"), &fs("", ""), "'f'");
    // A prototype nothing reachable from main calls is fine.
    links(&vs("float f(); float g() { return f(); }", ""), &fs("", ""));
}

/// Task 3 review: a uniform of a deeply nested structure type has
/// 2^30 leaves. The link must fail on the limits without enumerating
/// them, and match structures across stages without walking every
/// path.
#[test]
fn nested_struct_uniforms_are_bounded() {
    let mut decls = String::from("struct S0 { mediump float x; };");
    for k in 1..=30 {
        decls.push_str(&format!(" struct S{k} {{ S{} a, b; }};", k - 1));
    }
    let v = vs(
        &format!("{decls} uniform S30 u;"),
        "gl_PointSize = u == u ? 1.0 : 0.0;",
    );
    let f = fs(
        &format!("{decls} uniform S30 u;"),
        "gl_FragColor = vec4(u == u);",
    );
    crate::parse::tests::with_stack(256 << 10, move || {
        fails(&v, &f, "vectors");
    });
    // A long chain of single-field structures matches across stages on a
    // bounded stack.
    let mut decls = String::from("struct S0 { mediump float x; };");
    for k in 1..=5000 {
        decls.push_str(&format!(" struct S{k} {{ S{} a; }};", k - 1));
    }
    let v = vs(&format!("{decls} uniform S5000 u;"), "");
    let f = fs(&format!("{decls} uniform S5000 u;"), "");
    crate::parse::tests::with_stack(256 << 10, move || {
        // It is emitted, then refused for WebGL's nesting limit.
        fails(&v, &f, "nested 5001 levels deep");
    });
}

/// WebGL refuses structures nested more than 4 levels deep ("Maximum
/// Nesting of Structures in GLSL Shaders", WebGL 1.0, kept by WebGL 2), so
/// a program whose emitted shaders would define one fails to link here
/// rather than in WebGL. A structure only a function main does not reach
/// declares is not emitted, and does not count.
#[test]
fn structures_nested_beyond_webgl_limit_fail_to_link() {
    let chain = |levels: u32| {
        let mut decls = String::from("struct S1 { float x; };");
        for k in 2..=levels {
            decls.push_str(&format!(" struct S{k} {{ S{} a; float b; }};", k - 1));
        }
        decls
    };
    let four = chain(4);
    links(
        &vs(
            &format!("{four} uniform S4 u;"),
            "gl_PointSize = u.a.a.a.x;",
        ),
        &fs("", ""),
    );
    let five = chain(5);
    fails(
        &vs(&five, ""),
        &fs("", ""),
        "the vertex shader's structure 'S5' is nested 5 levels deep; WebGL allows 4",
    );
    fails(
        &vs("", ""),
        &fs(
            &format!("{five} uniform S5 u;"),
            "gl_FragColor = vec4(u.b);",
        ),
        "the fragment shader's structure 'S5' is nested 5 levels deep",
    );
    // An array of structures nests like the structure.
    fails(
        &vs(&format!("{four} struct T {{ S4 t[2]; }};"), ""),
        &fs("", ""),
        "'T' is nested 5 levels deep",
    );
    // A local structure counts where it is emitted.
    let local = "struct S1 { float x; }; struct S2 { S1 a; }; struct S3 { S2 a; }; \
                 struct S4 { S3 a; };";
    fails(
        &vs(
            &format!("{local} float f() {{ struct L {{ S4 a; }}; L l; return 1.0; }}"),
            "gl_PointSize = f();",
        ),
        &fs("", ""),
        "'L' is nested 5 levels deep",
    );
    links(
        &vs(
            &format!("{local} float f() {{ struct L {{ S4 a; }}; L l; return 1.0; }}"),
            "",
        ),
        &fs("", ""),
    );
}

fn link_300(v: &str, f: &str) -> LinkedProgram {
    let v = compile(Stage::Vertex, Version::V300, &[v]);
    let f = compile(Stage::Fragment, Version::V300, &[f]);
    assert!(v.ok() && f.ok(), "{}\n{}", v.log(), f.log());
    let p = link(LinkInput {
        vertex: &v,
        fragment: &f,
        attrib_bindings: &[],
        feedback: Default::default(),
    });
    assert!(p.ok(), "{}", p.log());
    p
}

#[test]
fn fragment_outputs_and_their_locations() {
    let v = "#version 300 es\nvoid main() { gl_Position = vec4(0.0); }\n";
    let p = link_300(
        v,
        "#version 300 es\nprecision mediump float;\n\
         layout(location = 1) out vec4 colors[2];\n\
         layout(location = 0) out uvec4 id;\n\
         layout(location = 3) out vec4 unused;\n\
         void main() { colors[0] = vec4(0.0); colors[1] = vec4(1.0); id = uvec4(1u); }\n",
    );
    assert_eq!(
        p.outputs,
        [
            FragOutput {
                name: "colors".into(),
                ty: gl::FLOAT_VEC4,
                array: Some(2),
                location: 1
            },
            FragOutput {
                name: "id".into(),
                ty: gl::UNSIGNED_INT_VEC4,
                array: None,
                location: 0
            },
        ]
    );
    for (name, location) in [
        ("colors", 1),
        ("colors[0]", 1),
        ("colors[1]", 2),
        ("colors[2]", -1),
        ("colors[01]", -1),
        ("colors[+1]", -1),
        ("colors[]", -1),
        ("id", 0),
        ("id[0]", -1),
        ("unused", -1),
        ("gl_FragColor", -1),
    ] {
        assert_eq!(p.frag_data_location(name), location, "{name}");
    }

    // A lone output without a location is at location 0.
    let p = link_300(
        v,
        "#version 300 es\nprecision mediump float;\nout vec4 color;\n\
         void main() { color = vec4(1.0); }\n",
    );
    assert_eq!(p.frag_data_location("color"), 0);

    // GLSL ES 1.00 programs have none.
    let p = links(&vs("", ""), &fs("", "gl_FragColor = vec4(1.0);"));
    assert!(p.outputs.is_empty());
    assert_eq!(p.frag_data_location("gl_FragColor"), -1);
}
