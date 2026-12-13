//! Uniform blocks over `FakeDevice` (OpenGL ES 3.0.6 §2.12.6, §6.1.12):
//! the reflection the queries answer, their errors as dEQP's negative
//! tests probe them, block bindings as executable state, the limits an
//! ES 3.0 context reports, the `ProgramCreateEs3` record naming the
//! emitted blocks, and the `UniformBufferBind` records a draw sends.

use super::es3::*;
use super::draw::draw_arrays;
use super::draw_tests::{GL_TRIANGLES_MODE, differing_stencil_faces, sent_since};
use super::es3_state::{bind_buffer_base, bind_buffer_range};
use super::tests::{Gl, diags, ints};
use super::*;
use crate::kgpu::Call;
use core::ffi::c_char;
use kgpu_stream::{ProgramCreate, limits, prog};
use std::ffi::CString;
use std::string::String;
use std::vec::Vec;

/// Two vertex blocks, one shared with the fragment shader, and a
/// fragment-only block array, with a default-block uniform.
const VS: &str = "#version 300 es\nin vec4 p;\n\
                  layout(std140) uniform Transform { mat4 m; vec4 offset; } t;\n\
                  uniform Shared { highp vec4 tint; };\nuniform vec4 plain;\n\
                  void main() { gl_Position = t.m * p + t.offset + tint + plain; }\n";
const FS: &str = "#version 300 es\nprecision mediump float;\nuniform Shared { highp vec4 tint; };\n\
                  layout(std140, row_major) uniform Lights { mat2x3 r; vec4 c[2]; } lights[2];\nout vec4 o;\n\
                  void main() { o = tint + lights[1].c[1] + vec4(lights[0].r[1], 1.0); }\n";

fn shader(g: &mut Gl, kind: GLenum, text: &str) -> GLuint {
    let s = create_shader(g, kind);
    let text = CString::new(text).unwrap();
    let ptr: *const c_char = text.as_ptr();
    unsafe { shader_source(g, s, 1, &ptr, core::ptr::null()) };
    compile_shader(g, s);
    s
}

/// A linked program of `vs` and `fs`, and its vertex shader.
fn linked(g: &mut Gl, vs: &str, fs: &str) -> (GLuint, GLuint) {
    let v = shader(g, GL_VERTEX_SHADER, vs);
    let f = shader(g, GL_FRAGMENT_SHADER, fs);
    let p = create_program(g);
    attach_shader(g, p, v);
    attach_shader(g, p, f);
    link_program(g, p);
    assert_eq!(get_program(g, p, GL_LINK_STATUS), Some(1), "{}", log(g, p));
    (p, v)
}

fn log(g: &mut Gl, p: GLuint) -> String {
    let mut buf = vec![0u8; 1 << 16];
    unsafe { get_program_info_log(g, p, buf.len() as GLsizei, core::ptr::null_mut(), buf.as_mut_ptr().cast()) };
    let end = buf.iter().position(|&b| b == 0).unwrap();
    String::from_utf8(buf[..end].to_vec()).unwrap()
}

fn block_index(g: &mut Gl, p: GLuint, name: &str) -> GLuint {
    let name = CString::new(name).unwrap();
    unsafe { get_uniform_block_index(g, p, name.as_ptr()) }
}

fn uniform_indices(g: &mut Gl, p: GLuint, names: &[&str]) -> Vec<GLuint> {
    let owned: Vec<CString> = names.iter().map(|n| CString::new(*n).unwrap()).collect();
    let ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
    let mut out = vec![0xdead; names.len()];
    unsafe { get_uniform_indices(g, p, ptrs.len() as GLsizei, ptrs.as_ptr(), out.as_mut_ptr()) };
    out
}

/// `glGetActiveUniformsiv` of `pname` for `indices`, -7 where nothing was
/// written.
fn uniformsiv(g: &mut Gl, p: GLuint, indices: &[GLuint], pname: GLenum) -> Vec<GLint> {
    let mut out = vec![-7; indices.len()];
    unsafe { get_active_uniformsiv(g, p, indices.len() as GLsizei, indices.as_ptr(), pname, out.as_mut_ptr()) };
    out
}

/// `glGetActiveUniformBlockiv`, -7 where nothing was written.
fn blockiv(g: &mut Gl, p: GLuint, index: GLuint, pname: GLenum) -> Vec<GLint> {
    let mut out = vec![-7; 8];
    unsafe { get_active_uniform_blockiv(g, p, index, pname, out.as_mut_ptr()) };
    let end = out.iter().position(|&v| v == -7).unwrap_or(out.len());
    out.truncate(end);
    out
}

fn block_name(g: &mut Gl, p: GLuint, index: GLuint, buf_size: GLsizei) -> (String, GLsizei) {
    let mut buf = vec![b'x'; buf_size.max(1) as usize];
    let mut length = -7;
    unsafe { get_active_uniform_block_name(g, p, index, buf_size, &mut length, buf.as_mut_ptr().cast()) };
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    (String::from_utf8(buf[..end].to_vec()).unwrap(), length)
}

#[test]
fn blocks_and_members_are_reflected_and_queried() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let (p, _) = linked(&mut g, VS, FS);
    // The vertex shader's blocks in declaration order, then the fragment
    // shader's others, each element of a block array a block.
    assert_eq!(get_program(&mut g, p, GL_ACTIVE_UNIFORM_BLOCKS), Some(4));
    assert_eq!(get_program(&mut g, p, GL_ACTIVE_UNIFORM_BLOCK_MAX_NAME_LENGTH), Some(10));
    let names = ["Transform", "Shared", "Lights[0]", "Lights[1]"];
    for (i, name) in names.iter().enumerate() {
        assert_eq!(block_index(&mut g, p, name), i as GLuint, "{name}");
        assert_eq!(block_name(&mut g, p, i as GLuint, 64), (String::from(*name), name.len() as GLsizei));
        assert_eq!(blockiv(&mut g, p, i as GLuint, GL_UNIFORM_BLOCK_NAME_LENGTH), [name.len() as GLint + 1]);
        assert_eq!(blockiv(&mut g, p, i as GLuint, GL_UNIFORM_BLOCK_BINDING), [0]);
    }
    for missing in ["Lights", "t", "Lights[2]", "tint"] {
        assert_eq!(block_index(&mut g, p, missing), GL_INVALID_INDEX, "{missing}");
    }
    assert_eq!(unsafe { get_uniform_block_index(&mut g, p, core::ptr::null()) }, GL_INVALID_INDEX);
    // Truncation, as glGetActiveUniform's: bufSize 1 writes the terminator.
    assert_eq!(block_name(&mut g, p, 2, 4), (String::from("Lig"), 3));
    assert_eq!(block_name(&mut g, p, 2, 1), (String::new(), 0));
    // std140 sizes, rounded to 16 (a row-major mat2x3 is three rows of
    // 16 bytes); who references each block.
    let data_sizes: Vec<_> = (0..4).map(|i| blockiv(&mut g, p, i, GL_UNIFORM_BLOCK_DATA_SIZE)[0]).collect();
    assert_eq!(data_sizes, [80, 16, 80, 80]);
    let referenced = |g: &mut Gl, i| {
        [GL_UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER, GL_UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER]
            .map(|pname| blockiv(g, p, i, pname)[0])
    };
    assert_eq!((0..4).map(|i| referenced(&mut g, i)).collect::<Vec<_>>(), [[1, 0], [1, 1], [0, 1], [0, 1]]);
    // Members join the active uniforms after the default block's, with no
    // location, named by the block when it has an instance name; a block
    // array's elements list the same members.
    let members = ["Transform.m", "Transform.offset", "tint", "Lights.r", "Lights.c[0]"];
    let all: Vec<&str> = core::iter::once("plain").chain(members).collect();
    assert_eq!(get_program(&mut g, p, GL_ACTIVE_UNIFORMS), Some(all.len() as GLint));
    let indices = uniform_indices(&mut g, p, &all);
    assert_eq!(indices, (0..all.len() as GLuint).collect::<Vec<_>>());
    // An array also by its name without [0]; anything else not at all.
    let other = uniform_indices(&mut g, p, &["Lights.c", "m", "Lights[0].c[0]", "nothing"]);
    assert_eq!(other, [5, GL_INVALID_INDEX, GL_INVALID_INDEX, GL_INVALID_INDEX]);
    let counts: Vec<_> = (0..4).map(|i| blockiv(&mut g, p, i, GL_UNIFORM_BLOCK_ACTIVE_UNIFORMS)[0]).collect();
    assert_eq!(counts, [2, 1, 2, 2]);
    let lists: Vec<_> = (0..4).map(|i| blockiv(&mut g, p, i, GL_UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES)).collect();
    assert_eq!(lists, [vec![1, 2], vec![3], vec![4, 5], vec![4, 5]]);
    // §6.1.12: -1 for a default-block uniform's place, 0 strides for a
    // member that is no array or no matrix; a block array's members
    // report element 0's block.
    let every: Vec<GLuint> = (0..6).collect();
    let column = |g: &mut Gl, pname| uniformsiv(g, p, &every, pname);
    let types = [GL_FLOAT_VEC4, GL_FLOAT_MAT4, GL_FLOAT_VEC4, GL_FLOAT_VEC4, GL_FLOAT_MAT2x3, GL_FLOAT_VEC4];
    assert_eq!(column(&mut g, GL_UNIFORM_TYPE), types.map(|t| t as GLint));
    assert_eq!(column(&mut g, GL_UNIFORM_SIZE), [1, 1, 1, 1, 1, 2]);
    assert_eq!(column(&mut g, GL_UNIFORM_NAME_LENGTH), all.iter().map(|n| n.len() as GLint + 1).collect::<Vec<_>>());
    assert_eq!(column(&mut g, GL_UNIFORM_BLOCK_INDEX), [-1, 0, 0, 1, 2, 2]);
    assert_eq!(column(&mut g, GL_UNIFORM_OFFSET), [-1, 0, 64, 0, 0, 48]);
    assert_eq!(column(&mut g, GL_UNIFORM_ARRAY_STRIDE), [-1, 0, 0, 0, 0, 16]);
    assert_eq!(column(&mut g, GL_UNIFORM_MATRIX_STRIDE), [-1, 16, 0, 0, 16, 0]);
    assert_eq!(column(&mut g, GL_UNIFORM_IS_ROW_MAJOR), [0, 0, 0, 0, 1, 0]);
    // A member has no location; the default block's uniform has one.
    let location = |g: &mut Gl, name: &str| {
        let name = CString::new(name).unwrap();
        unsafe { get_uniform_location(g, p, name.as_ptr()) }
    };
    assert!(location(&mut g, "plain") >= 0);
    for member in ["Transform.m", "t.m", "tint", "Lights.c[1]"] {
        assert_eq!(location(&mut g, member), -1, "{member}");
    }
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn block_queries_refuse_what_es3_refuses() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let (p, v) = linked(&mut g, VS, FS);
    let mut sink = [-7; 4];
    let one: [GLuint; 1] = [1];
    // dEQP negative_api.state: a name that is no object, and a shader's.
    for (name, error) in [(0xffff_ffff, GL_INVALID_VALUE), (v, GL_INVALID_OPERATION)] {
        unsafe { get_active_uniformsiv(&mut g, name, 1, one.as_ptr(), GL_UNIFORM_TYPE, sink.as_mut_ptr()) };
        assert_eq!(get_error(&mut g), error);
        let name_ptr = c"Block.blockVar".as_ptr();
        let mut index = 7;
        unsafe { get_uniform_indices(&mut g, name, 1, &name_ptr, &mut index) };
        assert_eq!(get_error(&mut g), error);
        assert_eq!(unsafe { get_uniform_block_index(&mut g, name, c"Shared".as_ptr()) }, GL_INVALID_INDEX);
        assert_eq!(get_error(&mut g), error);
        uniform_block_binding(&mut g, name, 0, 0);
        assert_eq!(get_error(&mut g), error);
    }
    // An index at GL_ACTIVE_UNIFORMS or past, anywhere in the list, is
    // GL_INVALID_VALUE before anything is written; the last one is fine.
    for (excess, error) in [(0, GL_NO_ERROR), (1, GL_INVALID_VALUE), (2, GL_INVALID_VALUE)] {
        let written = uniformsiv(&mut g, p, &[1, 5 + excess, 1], GL_UNIFORM_TYPE);
        assert_eq!(get_error(&mut g), error, "{excess}");
        if error != GL_NO_ERROR {
            assert_eq!(written, [-7, -7, -7]);
        }
    }
    // A pname of neither call's.
    uniformsiv(&mut g, p, &[1], 0xffff_ffff);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    uniformsiv(&mut g, p, &[1], GL_UNIFORM_BLOCK_BINDING);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    assert_eq!(blockiv(&mut g, p, 0, 0xffff_ffff), [] as [GLint; 0]);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    assert_eq!(blockiv(&mut g, p, 0, GL_UNIFORM_TYPE), [] as [GLint; 0]);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    // A block index at GL_ACTIVE_UNIFORM_BLOCKS.
    assert_eq!(blockiv(&mut g, p, 4, GL_UNIFORM_BLOCK_BINDING), [] as [GLint; 0]);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(block_name(&mut g, p, 4, 64).1, -7);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(block_name(&mut g, p, 0, -1).1, -7);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    // Negative counts, and NULL arrays with entries to read or write.
    unsafe { get_uniform_indices(&mut g, p, -1, core::ptr::null(), core::ptr::null_mut()) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    unsafe { get_uniform_indices(&mut g, p, 1, core::ptr::null(), sink.as_mut_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    unsafe { get_active_uniformsiv(&mut g, p, -1, one.as_ptr(), GL_UNIFORM_TYPE, sink.as_mut_ptr()) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    unsafe { get_active_uniformsiv(&mut g, p, 1, core::ptr::null(), GL_UNIFORM_TYPE, sink.as_mut_ptr()) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    // Without a successful link: no blocks, no uniforms, and every name
    // INVALID_INDEX without an error.
    let unlinked = create_program(&mut g);
    assert_eq!(get_program(&mut g, unlinked, GL_ACTIVE_UNIFORM_BLOCKS), Some(0));
    assert_eq!(get_program(&mut g, unlinked, GL_ACTIVE_UNIFORM_BLOCK_MAX_NAME_LENGTH), Some(0));
    assert_eq!(uniform_indices(&mut g, unlinked, &["tint", "plain"]), [GL_INVALID_INDEX; 2]);
    assert_eq!(block_index(&mut g, unlinked, "Shared"), GL_INVALID_INDEX);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    uniformsiv(&mut g, unlinked, &[0], GL_UNIFORM_TYPE);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(blockiv(&mut g, unlinked, 0, GL_UNIFORM_BLOCK_BINDING), [] as [GLint; 0]);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    uniform_block_binding(&mut g, unlinked, 0, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert!(diags().is_empty());
}

#[test]
fn an_es2_context_has_no_uniform_blocks() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let p = create_program(&mut g);
    let name = c"b".as_ptr();
    let mut out = [0u32; 1];
    unsafe { get_uniform_indices(&mut g, p, 1, &name, out.as_mut_ptr()) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    let mut sink = [0; 1];
    unsafe { get_active_uniformsiv(&mut g, p, 1, out.as_ptr(), GL_UNIFORM_TYPE, sink.as_mut_ptr()) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(unsafe { get_uniform_block_index(&mut g, p, name) }, GL_INVALID_INDEX);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    unsafe { get_active_uniform_blockiv(&mut g, p, 0, GL_UNIFORM_BLOCK_BINDING, sink.as_mut_ptr()) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    unsafe { get_active_uniform_block_name(&mut g, p, 0, 0, core::ptr::null_mut(), core::ptr::null_mut()) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    uniform_block_binding(&mut g, p, 0, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // Nor its program pnames: GL_INVALID_ENUM, as ES 2.0 has none.
    assert_eq!(get_program(&mut g, p, GL_ACTIVE_UNIFORM_BLOCKS), None);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    assert!(diags().is_empty());
}

#[test]
fn block_bindings_are_executable_state() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let v = shader(&mut g, GL_VERTEX_SHADER, VS);
    let f = shader(&mut g, GL_FRAGMENT_SHADER, FS);
    let p = create_program(&mut g);
    attach_shader(&mut g, p, v);
    attach_shader(&mut g, p, f);
    link_program(&mut g, p);
    uniform_block_binding(&mut g, p, 3, 23);
    uniform_block_binding(&mut g, p, 0, 5);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let bindings = |g: &mut Gl| (0..4).map(|i| blockiv(g, p, i, GL_UNIFORM_BLOCK_BINDING)[0]).collect::<Vec<_>>();
    assert_eq!(bindings(&mut g), [5, 0, 0, 23]);
    // A point past GL_MAX_UNIFORM_BUFFER_BINDINGS, or a block index past
    // the active ones, changes nothing.
    uniform_block_binding(&mut g, p, 1, limits::MAX_UNIFORM_BUFFER_BINDINGS as GLuint);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    uniform_block_binding(&mut g, p, 4, 1);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(bindings(&mut g), [5, 0, 0, 23]);
    // The program in use draws with its executable's bindings through a
    // failed relink (§2.12.3); a successful one starts again from 0.
    use_program(&mut g, p);
    let (buffer, exec) = uniform_buffer(&mut g, 1024);
    for (point, offset) in [(0, 0), (5, 256), (23, 512)] {
        bind_buffer_range(&mut g, GL_UNIFORM_BUFFER, point, buffer, offset, 128);
    }
    let broken = shader(&mut g, GL_FRAGMENT_SHADER, "#version 300 es\nvoid main() { undeclared = 1.0; }\n");
    detach_shader(&mut g, p, f);
    attach_shader(&mut g, p, broken);
    link_program(&mut g, p);
    assert_eq!(get_program(&mut g, p, GL_LINK_STATUS), Some(0));
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let expected =
        [bind(0, exec, 256, 128), bind(1, exec, 0, 128), bind(2, exec, 0, 128), bind(3, exec, 512, 128), DRAW];
    assert_eq!(binds_and_draws(&sent_since(&mut g, from)), expected);
    detach_shader(&mut g, p, broken);
    attach_shader(&mut g, p, f);
    link_program(&mut g, p);
    assert_eq!(get_program(&mut g, p, GL_LINK_STATUS), Some(1));
    assert_eq!(bindings(&mut g), [0; 4]);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn uniform_block_limits_are_es3_minimums() {
    use kandelo_glsl::check;
    // The linker's limits are what the context reports, and what the
    // renderer must have (`REQUIRED_LIMITS_ES3`).
    assert_eq!(check::MAX_VERTEX_UNIFORM_BLOCKS, limits::MAX_VERTEX_UNIFORM_BLOCKS);
    assert_eq!(check::MAX_FRAGMENT_UNIFORM_BLOCKS, limits::MAX_FRAGMENT_UNIFORM_BLOCKS);
    assert_eq!(check::MAX_COMBINED_UNIFORM_BLOCKS, limits::MAX_COMBINED_UNIFORM_BLOCKS);
    assert_eq!(check::MAX_UNIFORM_BLOCK_SIZE, limits::MAX_UNIFORM_BLOCK_SIZE);
    assert_eq!(check::MAX_COMBINED_UNIFORM_BLOCKS, limits::MAX_UNIFORM_BUFFER_BINDINGS);
    let (mut g, _) = Gl::current_es3(4, 4);
    for (pname, value) in [
        (GL_MAX_VERTEX_UNIFORM_BLOCKS, 12),
        (GL_MAX_FRAGMENT_UNIFORM_BLOCKS, 12),
        (GL_MAX_COMBINED_UNIFORM_BLOCKS, 24),
        (GL_MAX_UNIFORM_BLOCK_SIZE, 16384),
        (GL_MAX_UNIFORM_BUFFER_BINDINGS, 24),
        (GL_UNIFORM_BUFFER_OFFSET_ALIGNMENT, 256),
        // Table 6.32's formula over the values above and the default
        // block's components (4 per vector: 256 and 224).
        (GL_MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS, 12 * 16384 / 4 + 1024),
        (GL_MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS, 12 * 16384 / 4 + 896),
    ] {
        assert_eq!(ints(&mut g, pname), [value], "{pname:#x}");
        let required = kgpu_stream::REQUIRED_LIMITS_ES3.iter().find(|l| l.pname == pname);
        assert!(required.is_some(), "{pname:#x} is not required of the renderer");
    }
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

/// The `ProgramCreate` records and staging copies since the marks.
fn created_since(g: &mut Gl, from: usize, reads: usize) -> (Vec<ProgramCreate>, Vec<Vec<u8>>) {
    flush(g);
    let created = g.dev.log()[from..]
        .iter()
        .flat_map(|c| match c {
            Call::Submit { commands, .. } => commands.clone(),
            _ => Vec::new(),
        })
        .filter_map(|c| match c {
            Command::ProgramCreate(p) => Some(p),
            _ => None,
        })
        .collect();
    (created, g.dev.reads()[reads..].to_vec())
}

#[test]
fn a_program_with_blocks_is_sent_with_their_emitted_names() {
    let (mut g, _) = Gl::current_es3(4, 4);
    flush(&mut g);
    let (from, reads) = (g.dev.log().len(), g.dev.reads().len());
    linked(&mut g, VS, FS);
    let (created, uploaded) = created_since(&mut g, from, reads);
    let [create] = created[..] else { panic!("one ProgramCreate: {created:?}") };
    assert_eq!((create.varyings, create.mode, create.blocks), (0, 0, 4));
    let table = &uploaded[create.interface as usize];
    let table = prog::Interface::parse(table, create.attributes, create.uniforms, 0, create.blocks).expect("a table");
    let blocks: Vec<&str> = table.blocks().collect();
    assert_eq!(blocks, ["_kTransform", "_kShared", "_kLights[0]", "_kLights[1]"]);
    // The emitted shaders declare them so.
    let vertex = String::from_utf8(uploaded[create.vertex as usize].clone()).unwrap();
    let fragment = String::from_utf8(uploaded[create.fragment as usize].clone()).unwrap();
    assert!(vertex.contains("_kTransform") && vertex.contains("_kShared"), "{vertex}");
    assert!(fragment.contains("_kLights") && fragment.contains("_kShared"), "{fragment}");
}

/// A program reading blocks, in use, on `g`'s ES 3.0 context.
fn drawing(mut g: Gl) -> (Gl, GLuint) {
    let (p, _) = linked(&mut g, VS, FS);
    use_program(&mut g, p);
    flush(&mut g);
    (g, p)
}

/// A buffer of `size` bytes, bound to `GL_UNIFORM_BUFFER`, and its
/// executor name.
fn uniform_buffer(g: &mut Gl, size: usize) -> (GLuint, u32) {
    let mut name = 0;
    unsafe { gen_buffers(g, 1, &mut name) };
    state(g, |s| s.bind_buffer(GL_UNIFORM_BUFFER, name)).unwrap();
    let bytes = vec![0u8; size];
    unsafe { buffer_data(g, GL_UNIFORM_BUFFER, size as GLsizeiptr, bytes.as_ptr().cast(), GL_STATIC_DRAW) };
    let exec = state(g, |s| s.buffer(name).exec().expect("a store")).unwrap();
    (name, exec)
}

/// The uniform buffer binds and draws among `commands`.
fn binds_and_draws(commands: &[Command]) -> Vec<Command> {
    commands.iter().filter(|c| matches!(c, Command::UniformBufferBind { .. } | Command::Draw { .. })).copied().collect()
}

fn bind(index: u32, buffer: u32, offset: u32, size: u32) -> Command {
    Command::UniformBufferBind { index, buffer, offset, size }
}

const DRAW: Command = Command::Draw { mode: 4, first: 0, count: 3 };

#[test]
fn each_draw_binds_the_range_each_block_reads() {
    let (mut g, p) = drawing(Gl::current_es3(4, 4).0);
    let (big, big_exec) = uniform_buffer(&mut g, 1024);
    let (small, small_exec) = uniform_buffer(&mut g, 100);
    // Blocks 0..3 at points 7, 0, 3 and 3: a block array's elements may
    // share a point.
    for (block, point) in [(0, 7), (1, 0), (2, 3), (3, 3)] {
        uniform_block_binding(&mut g, p, block, point);
    }
    bind_buffer_range(&mut g, GL_UNIFORM_BUFFER, 7, big, 256, 80);
    // A base binding reads the whole store.
    bind_buffer_base(&mut g, GL_UNIFORM_BUFFER, 0, small);
    // A range past the store reads what the store holds.
    bind_buffer_range(&mut g, GL_UNIFORM_BUFFER, 3, big, 768, 4096);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // Block i at the executor's point i, before every draw record.
    let once = [
        bind(0, big_exec, 256, 80),
        bind(1, small_exec, 0, 100),
        bind(2, big_exec, 768, 256),
        bind(3, big_exec, 768, 256),
        DRAW,
    ];
    assert_eq!(binds_and_draws(&sent_since(&mut g, from)), [once, once].concat());
    // glUniformBlockBinding takes effect at the next draw.
    uniform_block_binding(&mut g, p, 1, 7);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let sent = binds_and_draws(&sent_since(&mut g, from));
    assert_eq!(sent[1], bind(1, big_exec, 256, 80));
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn a_draw_whose_blocks_lack_their_data_is_skipped() {
    let (mut g, p) = drawing(Gl::current_es3(4, 4).0);
    let (big, _) = uniform_buffer(&mut g, 1024);
    for block in 0..4 {
        uniform_block_binding(&mut g, p, block, block);
    }
    for point in 0..4 {
        bind_buffer_range(&mut g, GL_UNIFORM_BUFFER, point, big, 256 * point as GLintptr, 80);
    }
    // Shared's 16 bytes at point 1 shrunk to 12.
    bind_buffer_range(&mut g, GL_UNIFORM_BUFFER, 1, big, 0, 12);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(binds_and_draws(&sent_since(&mut g, from)), []);
    let first = diags();
    assert_eq!(first.len(), 1, "{first:?}");
    assert!(first[0].contains("uniform block Shared reads 12 bytes of buffer"), "{}", first[0]);
    // Reported once per context: no buffer at all at point 3 is skipped
    // silently.
    bind_buffer_range(&mut g, GL_UNIFORM_BUFFER, 1, big, 256, 16);
    bind_buffer_base(&mut g, GL_UNIFORM_BUFFER, 3, 0);
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
    // Every block covered, the draw is sent.
    bind_buffer_range(&mut g, GL_UNIFORM_BUFFER, 3, big, 768, 80);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(binds_and_draws(&sent_since(&mut g, from)).last(), Some(&DRAW));
}

#[test]
fn a_mapped_uniform_buffer_refuses_the_draw() {
    let (mut g, p) = drawing(Gl::current_es3(4, 4).0);
    let (big, _) = uniform_buffer(&mut g, 1024);
    for block in 0..4 {
        uniform_block_binding(&mut g, p, block, 0);
    }
    bind_buffer_base(&mut g, GL_UNIFORM_BUFFER, 0, big);
    let mapped = map_buffer_range(&mut g, GL_UNIFORM_BUFFER, 0, 16, GL_MAP_READ_BIT);
    assert!(!mapped.is_null());
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(binds_and_draws(&sent_since(&mut g, from)), []);
    assert_eq!(unmap_buffer(&mut g, GL_UNIFORM_BUFFER), GL_TRUE);
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

#[test]
fn both_stencil_passes_bind_the_blocks_buffers() {
    // A draw whose stencil faces differ is sent twice (`draw.rs`); the
    // executor unbinds uniform buffers after each draw record, so each
    // pass binds them again.
    let (mut g, _) = drawing(Gl::current_es3_config(3, 4, 4));
    let (buffer, exec) = uniform_buffer(&mut g, 256);
    bind_buffer_base(&mut g, GL_UNIFORM_BUFFER, 0, buffer);
    differing_stencil_faces(&mut g);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let once: Vec<Command> = (0..4).map(|i| bind(i, exec, 0, 256)).chain([DRAW]).collect();
    assert_eq!(binds_and_draws(&sent_since(&mut g, from)), [once.clone(), once].concat());
    assert!(diags().is_empty());
}
