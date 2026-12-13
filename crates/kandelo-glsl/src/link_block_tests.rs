//! Uniform block reflection at link (OpenGL ES 3.0.6 §2.12.6, §6.1.12):
//! the active blocks and their order, their members among the active
//! uniforms with their `std140` places, and the name lookups.

use alloc::vec::Vec;

use super::*;
use crate::reflect::gl;
use crate::{Stage, Version, compile};

fn link_300(vertex: &str, fragment: &str) -> LinkedProgram {
    let v = compile(Stage::Vertex, Version::V300, &[vertex]);
    let f = compile(Stage::Fragment, Version::V300, &[fragment]);
    assert!(v.ok() && f.ok(), "{}{}", v.log(), f.log());
    let p = link(LinkInput { vertex: &v, fragment: &f, attrib_bindings: &[], feedback: Default::default() });
    assert!(p.ok(), "{}", p.log());
    p
}

const VERTEX: &str = "#version 300 es\nstruct S { float f; vec2 g; };\n\
    uniform B { float x; vec3 v; layout(row_major) mat2x3 m[2]; S s[2]; } b;\n\
    uniform U { highp vec4 u; };\nuniform A { float y; } a[2];\nlayout(packed) uniform P { float p; };\n\
    uniform highp float d;\nin vec4 pos;\n\
    void main() { gl_Position = pos + vec4(b.x + a[1].y + d) + u; }\n";
const FRAGMENT: &str = "#version 300 es\nprecision mediump float;\nuniform U { highp vec4 u; };\n\
    layout(std140) uniform K { float k; };\nout vec4 o;\nvoid main() { o = u; }\n";

/// (name, type, size, block, offset, array stride, matrix stride, row
/// major) of active uniform `i`.
fn place(p: &LinkedProgram, i: usize) -> (&str, u32, i32, Option<(u32, u32, u32, u32, bool)>) {
    let u = &p.uniforms[i];
    let block = u.block.map(|b| (b.block, b.offset, b.array_stride, b.matrix_stride, b.row_major));
    (u.name.as_str(), u.ty, u.size, block)
}

#[test]
fn blocks_are_reflected_in_emitted_order_with_std140_places() {
    let p = link_300(VERTEX, FRAGMENT);
    // The vertex shader's active blocks in declaration order, each array
    // element its own block, then the fragment shader's others. The
    // packed block no stage uses is inactive; the std140 one is active
    // unused.
    let blocks: Vec<(&str, u32, bool, bool)> =
        p.blocks.iter().map(|b| (b.name.as_str(), b.data_size, b.vertex, b.fragment)).collect();
    assert_eq!(
        blocks,
        [("B", 160, true, false), ("U", 16, true, true), ("A[0]", 16, true, false), ("A[1]", 16, true, false),
         ("K", 16, false, true)]
    );
    assert_eq!(p.active_uniform_blocks(), 5);
    // The emitted program names them in the same order.
    let emitted: Vec<&str> = p.emitted_block_names().collect();
    assert_eq!(emitted, ["_kB", "_kU", "_kA[0]", "_kA[1]", "_kK"]);
    let uniforms: Vec<&[u32]> = p.blocks.iter().map(|b| b.uniforms.as_slice()).collect();
    assert_eq!(uniforms, [&[1, 2, 3, 4, 5, 6, 7][..], &[8], &[9], &[9], &[10]]);

    // The default block first, with its location; then the members.
    assert_eq!(place(&p, 0), ("d", gl::FLOAT, 1, None));
    assert_eq!(p.uniforms[0].location_base, 0);
    let expected = [
        ("B.x", gl::FLOAT, 1, Some((0, 0, 0, 0, false))),
        // A vec3 aligns to 16 bytes.
        ("B.v", gl::FLOAT_VEC3, 1, Some((0, 16, 0, 0, false))),
        // A row-major mat2x3 is three rows padded to vec4s.
        ("B.m[0]", gl::FLOAT_MAT2X3, 2, Some((0, 32, 48, 16, true))),
        // A structure aligns to 16 bytes; a vec2 to 8.
        ("B.s[0].f", gl::FLOAT, 1, Some((0, 128, 0, 0, false))),
        ("B.s[0].g", gl::FLOAT_VEC2, 1, Some((0, 136, 0, 0, false))),
        ("B.s[1].f", gl::FLOAT, 1, Some((0, 144, 0, 0, false))),
        ("B.s[1].g", gl::FLOAT_VEC2, 1, Some((0, 152, 0, 0, false))),
        // A block without an instance name names its members alone.
        ("u", gl::FLOAT_VEC4, 1, Some((1, 0, 0, 0, false))),
        // A block array's members are listed once, in element 0's block.
        ("A.y", gl::FLOAT, 1, Some((2, 0, 0, 0, false))),
        ("k", gl::FLOAT, 1, Some((4, 0, 0, 0, false))),
    ];
    for (i, want) in expected.into_iter().enumerate() {
        assert_eq!(place(&p, i + 1), want, "uniform {}", i + 1);
        assert_eq!(p.uniforms[i + 1].location_base, -1);
    }
    assert_eq!(p.uniforms.len(), 11);

    // Lookups: members have indices but no location.
    assert_eq!(p.uniform_location("B.x"), -1);
    assert_eq!(p.uniform_location("d"), 0);
    assert_eq!(p.uniform_index("B.m"), Some(3));
    assert_eq!(p.uniform_index("B.m[0]"), Some(3));
    assert_eq!(p.uniform_index("B.m[1]"), None);
    assert_eq!(p.uniform_index("b.x"), None);
    assert_eq!(p.uniform_index("u"), Some(8));
    assert_eq!(p.uniform_index("d"), Some(0));
    assert_eq!(p.block_index("A[1]"), Some(3));
    assert_eq!(p.block_index("A"), None);
    assert_eq!(p.block_index("P"), None);
    assert_eq!(p.block_index("K"), Some(4));
}

#[test]
fn a_used_packed_block_lists_every_member() {
    // §2.12.6 lets an implementation keep a packed block's unused
    // members; laid out std140, they keep their places.
    let v = "#version 300 es\nlayout(packed) uniform P { float p; mat3 q; };\nin vec4 pos;\n\
             void main() { gl_Position = pos * p; }\n";
    let f = "#version 300 es\nprecision mediump float;\nout vec4 o;\nvoid main() { o = vec4(1.0); }\n";
    let p = link_300(v, f);
    assert_eq!(p.blocks.len(), 1);
    assert_eq!(p.blocks[0].data_size, 64);
    assert_eq!(place(&p, 0), ("p", gl::FLOAT, 1, Some((0, 0, 0, 0, false))));
    assert_eq!(place(&p, 1), ("q", gl::FLOAT_MAT3, 1, Some((0, 16, 0, 16, false))));
}

#[test]
fn programs_without_blocks_reflect_none() {
    let v = "#version 300 es\nin vec4 pos;\nvoid main() { gl_Position = pos; }\n";
    let f = "#version 300 es\nprecision mediump float;\nout vec4 o;\nvoid main() { o = vec4(1.0); }\n";
    let p = link_300(v, f);
    assert!(p.blocks.is_empty());
    assert_eq!(p.emitted_block_names().count(), 0);
}
