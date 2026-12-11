//! Transform feedback at link (OpenGL ES 3.0.6 §2.12.3, §2.15.2): the
//! names a program may capture, the failures each other name gives, the
//! modes' component limits, the reflection a link records, and the
//! emitted names the backend is given.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::*;
use crate::reflect::gl;
use crate::{Stage, Version, compile, emit};

/// A GLSL ES 3.00 vertex shader writing `gl_Position`, the outputs `v`
/// (vec4), `a` (float[3]), `m`, `m1`, `m2` and `m3` (mat4), `big`
/// (vec4[16]) and `s` (a structure), and declaring `unused` (vec2)
/// without using it;
/// `gl_PointSize` only when `point` is set.
fn vertex(point: bool) -> CompiledShader {
    let size = if point { "gl_PointSize = 2.0;" } else { "" };
    let src = alloc::format!(
        "#version 300 es\nstruct S {{ float f; }};\nin vec4 p;\nout vec4 v;\nout float a[3];\nout mat4 m;\nout mat4 m1;\n\
         out mat4 m2;\nout mat4 m3;\nout vec4 big[16];\nout vec2 unused;\nout S s;\nvoid main() {{\n  gl_Position = p; {size}\n  v = p;\n  \
         a[0] = 1.0; a[1] = 2.0; a[2] = 3.0;\n  m = mat4(1.0);\n  m1 = m; m2 = m; m3 = m;\n  s.f = 1.0;\n  for (int i = 0; i < 16; i++) big[i] = p;\n}}\n"
    );
    let c = compile(Stage::Vertex, Version::V300, &[&src]);
    assert!(c.ok(), "{}", c.log());
    c
}

fn fragment() -> CompiledShader {
    let src = "#version 300 es\nprecision mediump float;\nout vec4 color;\nvoid main() { color = vec4(1.0); }\n";
    let c = compile(Stage::Fragment, Version::V300, &[src]);
    assert!(c.ok(), "{}", c.log());
    c
}

fn link_capturing(names: &[&str], separate: bool, point: bool) -> LinkedProgram {
    let (v, f) = (vertex(point), fragment());
    let varyings: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    link(LinkInput {
        vertex: &v,
        fragment: &f,
        attrib_bindings: &[],
        feedback: Feedback {
            varyings: &varyings,
            separate,
        },
    })
}

#[track_caller]
fn captures(names: &[&str], separate: bool) -> LinkedProgram {
    let p = link_capturing(names, separate, false);
    assert!(p.ok(), "{names:?}: {}", p.log());
    p
}

/// The link fails, naming `fragment` in its log, and reports nothing.
#[track_caller]
fn refused(names: &[&str], separate: bool, fragment: &str) {
    let p = link_capturing(names, separate, false);
    assert!(!p.ok(), "{names:?} linked");
    assert!(
        p.log().contains(fragment),
        "{names:?}: expected '{fragment}' in:\n{}",
        p.log()
    );
    assert!(p.feedback.is_empty() && p.attributes.is_empty());
}

fn reflected(p: &LinkedProgram) -> Vec<(&str, u32, i32)> {
    p.feedback
        .iter()
        .map(|f| (f.name.as_str(), f.ty, f.size))
        .collect()
}

#[test]
fn captures_outputs_and_built_ins_in_order() {
    let p = captures(&["gl_Position", "v", "m"], false);
    assert_eq!(
        reflected(&p),
        [
            ("gl_Position", gl::FLOAT_VEC4, 1),
            ("v", gl::FLOAT_VEC4, 1),
            ("m", gl::FLOAT_MAT4, 1),
        ]
    );
    assert!(!p.feedback_separate);
    // The emitted names: user outputs renamed, built-ins captured
    // through the vertex wrapper's hidden copies.
    assert_eq!(emit(&p).feedback, ["_gXfbPosition", "_kv", "_km"]);
    let p = captures(&["v", "gl_Position"], true);
    assert_eq!(
        reflected(&p),
        [("v", gl::FLOAT_VEC4, 1), ("gl_Position", gl::FLOAT_VEC4, 1)]
    );
    assert!(p.feedback_separate);
    let p = link_capturing(&["gl_PointSize"], false, true);
    assert!(p.ok(), "{}", p.log());
    assert_eq!(reflected(&p), [("gl_PointSize", gl::FLOAT, 1)]);
    // Nothing captured is the default.
    let p = captures(&[], false);
    assert!(p.feedback.is_empty() && emit(&p).feedback.is_empty());
}

#[test]
fn refuses_names_that_are_no_written_output() {
    refused(
        &["nothing"],
        false,
        "'nothing' is not an output of the vertex shader",
    );
    // An input, a fragment output and a uniform are not vertex outputs.
    refused(&["p"], false, "'p' is not an output");
    refused(&["color"], false, "'color' is not an output");
    // Declared but never used.
    refused(
        &["unused"],
        false,
        "'unused' is an output the vertex shader never uses",
    );
    // A built-in the shader does not write: WebGL refuses it too.
    refused(
        &["gl_PointSize"],
        false,
        "'gl_PointSize' is an output the vertex shader never uses",
    );
    refused(&["gl_FragCoord"], false, "'gl_FragCoord' is not an output");
    // A structure cannot be captured whole, and has no member names.
    refused(
        &["s"],
        false,
        "'s' is a structure, which cannot be captured whole",
    );
    refused(&["s.f"], false, "'s.f' is not an output");
    // Index spellings other than canonical decimal name nothing.
    for name in ["a[01]", "a[]", "a[-1]", "a[1", "a[x]", "a [1]"] {
        refused(&[name], false, "is not an output");
    }
}

#[test]
fn refuses_arrays_and_their_elements() {
    // OpenGL ES 3.0 leaves their capture undefined; WebGL 2 refuses it.
    for mode in [false, true] {
        refused(&["a"], mode, "'a' is an array, whose capture OpenGL ES 3.0 leaves undefined");
        refused(&["big"], mode, "'big' is an array");
        refused(&["a[1]"], mode, "'a[1]' is an element of an array");
        refused(&["a[3]"], mode, "'a[3]' is an element of an array");
    }
    refused(
        &["v[0]"],
        false,
        "'v[0]' names element 0, but 'v' is not an array",
    );
    refused(&["gl_Position[0]"], false, "'gl_Position' is not an array");
}

#[test]
fn refuses_a_varying_named_twice() {
    refused(&["v", "v"], false, "capture 'v' twice");
    refused(&["gl_Position", "v", "gl_Position"], true, "capture 'gl_Position' twice");
}

#[test]
fn checks_each_modes_component_limits() {
    // Separate: each varying at most 4 components.
    captures(&["v", "gl_Position"], true);
    refused(
        &["m"],
        true,
        "'m' has 16 components, more than MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS (4)",
    );
    refused(
        &["v", "v", "v", "v", "v"],
        true,
        "more than MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS (4)",
    );
    // Interleaved: 64 components in all. Four mat4s are exactly 64.
    captures(&["m", "m1", "m2", "m3"], false);
    refused(
        &["m", "m1", "m2", "m3", "v"],
        false,
        "have 68 components, more than MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS (64)",
    );
}

#[test]
fn glsl_100_varyings_are_captured_too() {
    // An OpenGL ES 3.0 context links GLSL ES 1.00 programs as well.
    let v = compile(
        Stage::Vertex,
        Version::V100,
        &["attribute vec4 p;\nvarying vec3 c;\nvoid main() { gl_Position = p; c = p.xyz; }\n"],
    );
    let f = compile(
        Stage::Fragment,
        Version::V100,
        &[
            "precision mediump float;\nvarying vec3 c;\nvoid main() { gl_FragColor = vec4(c, 1.0); }\n",
        ],
    );
    let varyings = ["c".to_string(), "gl_Position".to_string()];
    let p = link(LinkInput {
        vertex: &v,
        fragment: &f,
        attrib_bindings: &[],
        feedback: Feedback {
            varyings: &varyings,
            separate: false,
        },
    });
    assert!(p.ok(), "{}", p.log());
    assert_eq!(
        reflected(&p),
        [("c", gl::FLOAT_VEC3, 1), ("gl_Position", gl::FLOAT_VEC4, 1)]
    );
    assert_eq!(emit(&p).feedback, ["_kc", "_gXfbPosition"]);
}

#[test]
fn built_ins_are_captured_as_the_shader_wrote_them() {
    // GL captures the vertex shader's outputs (§2.15.2); the wrapper then
    // flips gl_Position for the draw target and the depth range, and
    // clamps gl_PointSize. A captured built-in is copied to its hidden
    // output after the shader's main and before either change.
    let p = link_capturing(&["gl_PointSize", "gl_Position"], false, true);
    assert!(p.ok(), "{}", p.log());
    assert_eq!(emit(&p).feedback, ["_gXfbPointSize", "_gXfbPosition"]);
    let vertex = emit(&p).vertex;
    let at = |text: &str| {
        vertex
            .find(text)
            .unwrap_or_else(|| panic!("no '{text}' in:\n{vertex}"))
    };
    assert!(at("out highp vec4 _gXfbPosition;") < at("void main() {\n  _kmain();"));
    assert!(at("out highp float _gXfbPointSize;") < at("void main() {\n  _kmain();"));
    let main = at("  _kmain();\n");
    let position = at("  _gXfbPosition = gl_Position;\n");
    let size = at("  _gXfbPointSize = gl_PointSize;\n");
    assert!(main < position && main < size, "{vertex}");
    assert!(position < at("gl_Position.z *= _gDepth.w;"), "{vertex}");
    assert!(position < at("gl_Position.y *= _gFlip.x;"), "{vertex}");
    assert!(size < at("gl_PointSize = clamp("), "{vertex}");
    // A program that captures neither declares neither.
    let vertex = emit(&captures(&["v"], false)).vertex;
    assert!(!vertex.contains("_gXfb"), "{vertex}");
}
