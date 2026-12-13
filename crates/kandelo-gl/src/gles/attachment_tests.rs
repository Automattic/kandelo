//! OpenGL ES 3.0 framebuffer attachments over `FakeDevice` (ES 3.0.6
//! §4.4): the attachment points, texture levels and layers, the draw and
//! read framebuffer bindings, completeness, the attachment queries,
//! reads of integer and packed color buffers, `glClearBuffer*`, and draws
//! into several color buffers of different kinds.

use super::draw::draw_arrays;
use super::draw_tests::{GL_TRIANGLES_MODE, array_buffer, floats, sent_since};
use super::es3::*;
use super::es3_state::draw_buffers;
use super::es3_texture_tests::link;
use super::tests::{Gl, diags, ints};
use super::*;
use kgpu_stream::{ClearBuffer, FramebufferAttach, FramebufferAttachLayer, UniformData, fb, tex};

use std::vec::Vec;

const NULL: *const u8 = core::ptr::null();

/// A new framebuffer object bound to `GL_FRAMEBUFFER`: its name.
fn fbo(g: &mut Gl) -> GLuint {
    let mut name = 0;
    unsafe { framebuffer::gen_framebuffers(g, 1, &mut name) };
    state(g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, name)).unwrap();
    name
}

/// A new renderbuffer of `format`, `w` by `h`: its name.
fn rb(g: &mut Gl, format: GLenum, w: i32, h: i32) -> GLuint {
    let mut name = 0;
    unsafe { gen_renderbuffers(g, 1, &mut name) };
    state(g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, name)).unwrap();
    renderbuffer_storage(g, GL_RENDERBUFFER, format, w, h);
    assert_eq!(get_error(g), GL_NO_ERROR, "{format:#x}");
    name
}

/// Attaches renderbuffer `name` at `point` of the bound framebuffer.
fn attach(g: &mut Gl, point: GLenum, name: GLuint) {
    framebuffer_renderbuffer(g, GL_FRAMEBUFFER, point, GL_RENDERBUFFER, name);
    assert_eq!(get_error(g), GL_NO_ERROR);
}

/// Attaches a new renderbuffer of `format`, `w` by `h`, at `point`.
fn attach_new(g: &mut Gl, point: GLenum, format: GLenum, w: i32, h: i32) {
    let name = rb(g, format, w, h);
    attach(g, point, name);
}

/// A new texture bound to `target`: its name.
fn texture(g: &mut Gl, target: GLenum) -> GLuint {
    let mut name = 0;
    unsafe { gen_textures(g, 1, &mut name) };
    state(g, |s| s.bind_texture(target, name)).unwrap();
    name
}

fn param(g: &mut Gl, attachment: GLenum, pname: GLenum) -> Option<GLint> {
    get_framebuffer_attachment_parameter(g, GL_FRAMEBUFFER, attachment, pname)
}

fn status(g: &mut Gl) -> GLenum {
    check_framebuffer_status(g, GL_FRAMEBUFFER)
}

fn set_draw_buffers(g: &mut Gl, bufs: &[GLenum]) {
    unsafe { draw_buffers(g, bufs.len() as GLsizei, bufs.as_ptr()) };
    assert_eq!(get_error(g), GL_NO_ERROR);
}

/// Links and uses a GLSL ES 3.00 program whose fragment shader declares
/// `outputs` and runs `body`, with a triangle's array at location 0.
fn outputs_program(g: &mut Gl, outputs: &str, body: &str) -> GLuint {
    let vs = "#version 300 es\nin vec4 a_pos;\nvoid main() { gl_Position = a_pos; }\n";
    let fs = std::format!("#version 300 es\nprecision mediump float;\n{outputs}\nvoid main() {{ {body} }}\n");
    let p = link(g, vs, &fs);
    assert_eq!(get_program(g, p, GL_LINK_STATUS), Some(GL_TRUE as GLint), "{fs}");
    use_program(g, p);
    array_buffer(g, &floats(&[0.0; 12]));
    state(g, |s| s.vertex_attrib_pointer(0, 4, GL_FLOAT, false, 0, 0)).unwrap();
    state(g, |s| s.enable_vertex_attrib_array(0, true)).unwrap();
    assert_eq!(get_error(g), GL_NO_ERROR);
    p
}

/// Draws a triangle: whether a `Draw` was sent.
fn draws(g: &mut Gl) -> bool {
    let from = g.dev.log().len();
    draw_arrays(g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(g), GL_NO_ERROR);
    sent_since(g, from).iter().any(|c| matches!(c, Command::Draw { .. }))
}

#[test]
fn texture_levels_and_layers_attach() {
    let (mut g, _) = Gl::current_es3(4, 4);
    // ES 3.0.6 §4.4.2.4: any level the texture's target has.
    let t = texture(&mut g, GL_TEXTURE_2D);
    for (level, size) in [(0, 8), (1, 4)] {
        let (rgba, ub) = (GL_RGBA, GL_UNSIGNED_BYTE);
        unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, level, rgba as GLint, size, size, 0, rgba, ub, NULL) };
    }
    fbo(&mut g);
    framebuffer_texture_2d(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t, 1);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
    assert_eq!(param(&mut g, GL_COLOR_ATTACHMENT0, GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL), Some(1));
    let from = g.dev.log().len();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    let sent = sent_since(&mut g, from);
    assert!(
        sent.iter().any(|c| matches!(c, Command::FramebufferAttach(FramebufferAttach { level: 1, .. }))),
        "{sent:?}"
    );
    // A level past the target's last is GL_INVALID_VALUE.
    framebuffer_texture_2d(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t, 13);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);

    // §4.4.2.4: a layer of a 3D texture.
    let t3 = texture(&mut g, GL_TEXTURE_3D);
    unsafe { tex_image_3d(&mut g, GL_TEXTURE_3D, 0, GL_RGBA8 as GLint, 2, 2, 3, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL) };
    framebuffer_texture_layer(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT1, t3, 0, 2);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(param(&mut g, GL_COLOR_ATTACHMENT1, GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER), Some(2));
    // Mixed sizes: OpenGL ES 3.0 renders to their intersection, which
    // WebGL 2 refuses, so the combination is unsupported here.
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_UNSUPPORTED);
    framebuffer_texture_2d(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, 0, 0);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
    let from = g.dev.log().len();
    set_draw_buffers(&mut g, &[GL_NONE, GL_COLOR_ATTACHMENT1]);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    let sent = sent_since(&mut g, from);
    assert!(
        sent.iter().any(|c| matches!(c, Command::FramebufferAttachLayer(FramebufferAttachLayer { layer: 2, .. }))),
        "{sent:?}"
    );
    assert!(sent.iter().any(|c| matches!(c, Command::FramebufferBuffers { draw: 0b10, .. })), "{sent:?}");
    // §4.4.4.1: a layer past the image's depth is not attachment complete.
    framebuffer_texture_layer(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT1, t3, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT);
    // The errors, in dEQP's order: target, attachment, texture, layer.
    framebuffer_texture_layer(&mut g, GL_TEXTURE_2D, GL_COLOR_ATTACHMENT1, t3, 0, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    framebuffer_texture_layer(&mut g, GL_FRAMEBUFFER, GL_BACK, t3, 0, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    framebuffer_texture_layer(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT1, t, 0, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    framebuffer_texture_layer(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT1, t3, 0, -1);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    // Texture 0 detaches.
    framebuffer_texture_layer(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT1, 0, 0, 0);
    assert_eq!(param(&mut g, GL_COLOR_ATTACHMENT1, GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE), Some(GL_NONE as GLint));
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());

    // An OpenGL ES 2.0 context has no layers.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    framebuffer_texture_layer(&mut g2, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, 0, 0, 0);
    assert_eq!(get_error(&mut g2), GL_INVALID_OPERATION);
}

#[test]
fn draw_and_read_framebuffers_bind_apart() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let a = fbo(&mut g);
    attach_new(&mut g, GL_COLOR_ATTACHMENT0, GL_RGBA8, 4, 4);
    let b = fbo(&mut g);
    attach_new(&mut g, GL_COLOR_ATTACHMENT0, tex::RGBA8UI, 4, 4);
    // ES 3.0.6 §4.4.1: GL_FRAMEBUFFER binds both; each target its own.
    state(&mut g, |s| s.bind_framebuffer(GL_DRAW_FRAMEBUFFER, a)).unwrap();
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(ints(&mut g, GL_DRAW_FRAMEBUFFER_BINDING), [a as i32]);
    assert_eq!(ints(&mut g, GL_READ_FRAMEBUFFER_BINDING), [b as i32]);
    assert_eq!(check_framebuffer_status(&mut g, GL_READ_FRAMEBUFFER), GL_FRAMEBUFFER_COMPLETE);
    // The read framebuffer's read buffer decides the read pair (§4.3.2).
    assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_FORMAT), [GL_RGBA_INTEGER as i32]);
    assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_TYPE), [GL_UNSIGNED_INT as i32]);
    // A clear draws into a; a read reads b, as unsigned ints.
    let from = g.dev.log().len();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    let mut px = [0u32; 4];
    unsafe { read_pixels(&mut g, 0, 0, 1, 1, GL_RGBA_INTEGER, GL_UNSIGNED_INT, px.as_mut_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    let binds: Vec<(usize, u32)> = sent
        .iter()
        .enumerate()
        .filter_map(|(i, c)| match c {
            Command::FramebufferBind { framebuffer } => Some((i, *framebuffer)),
            _ => None,
        })
        .collect();
    let at = |want: fn(&Command) -> bool| sent.iter().position(want).expect("sent");
    let clear_at = at(|c| matches!(c, Command::Clear { .. }));
    let read_at = at(|c| matches!(c, Command::ReadPixels { type_: 0x1405, .. }));
    let bound_at = |i: usize| binds.iter().rev().find(|(at, _)| *at < i).map(|(_, f)| *f);
    assert_ne!(bound_at(clear_at), bound_at(read_at), "{sent:?}");
    // A pair the buffer does not take is GL_INVALID_OPERATION.
    unsafe { read_pixels(&mut g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, px.as_mut_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // An incomplete read framebuffer fails reads, not draws.
    let c = fbo(&mut g);
    state(&mut g, |s| s.bind_framebuffer(GL_DRAW_FRAMEBUFFER, a)).unwrap();
    assert_eq!(ints(&mut g, GL_READ_FRAMEBUFFER_BINDING), [c as i32]);
    unsafe { read_pixels(&mut g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, px.as_mut_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_INVALID_FRAMEBUFFER_OPERATION);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
    // An OpenGL ES 2.0 context has GL_FRAMEBUFFER only.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    state(&mut g2, |s| s.bind_framebuffer(GL_DRAW_FRAMEBUFFER, 0)).unwrap();
    assert_eq!(get_error(&mut g2), GL_INVALID_ENUM);
}

#[test]
fn packed_and_integer_color_buffers_read_their_pairs() {
    let (mut g, _) = Gl::current_es3(4, 4);
    fbo(&mut g);
    attach_new(&mut g, GL_COLOR_ATTACHMENT0, tex::RGB10_A2, 4, 4);
    // ES 3.0.6 §4.3.2: RGBA bytes, and RGB10_A2's own packed pair.
    assert_eq!(ints(&mut g, GL_IMPLEMENTATION_COLOR_READ_TYPE), [GL_UNSIGNED_INT_2_10_10_10_REV as i32]);
    let mut px = [0u32; 4];
    for type_ in [GL_UNSIGNED_BYTE, GL_UNSIGNED_INT_2_10_10_10_REV] {
        let from = g.dev.log().len();
        unsafe { read_pixels(&mut g, 0, 0, 1, 1, GL_RGBA, type_, px.as_mut_ptr().cast()) };
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        let sent = sent_since(&mut g, from);
        assert!(sent.iter().any(|c| matches!(c, Command::ReadPixels { type_: t, .. } if *t == type_)), "{sent:?}");
    }
    attach_new(&mut g, GL_COLOR_ATTACHMENT0, tex::RGBA8I, 4, 4);
    unsafe { read_pixels(&mut g, 0, 0, 1, 1, GL_RGBA_INTEGER, GL_INT, px.as_mut_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    unsafe { read_pixels(&mut g, 0, 0, 1, 1, GL_RGBA_INTEGER, GL_UNSIGNED_INT, px.as_mut_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert!(diags().is_empty());
}

#[test]
fn completeness_and_attachment_queries() {
    let (mut g, _) = Gl::current_es3(4, 4);
    // ES 3.0.6 §6.1.13: the default framebuffer's buffers.
    assert_eq!(
        get_framebuffer_attachment_parameter(&mut g, GL_FRAMEBUFFER, GL_BACK, GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE),
        Some(GL_FRAMEBUFFER_DEFAULT as GLint)
    );
    // Only renderbuffers and textures have an object name to answer.
    let back_name = GL_FRAMEBUFFER_ATTACHMENT_OBJECT_NAME;
    assert_eq!(get_framebuffer_attachment_parameter(&mut g, GL_FRAMEBUFFER, GL_BACK, back_name), None);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    fbo(&mut g);
    // Table 3.13's formats: each kind answers its component type, sizes
    // and encoding.
    for (format, component, red) in [
        (tex::RGBA8UI, GL_UNSIGNED_INT, 8),
        (tex::RGBA8I, GL_INT, 8),
        (tex::R32F, GL_FLOAT, 32),
        (tex::RGB10_A2, GL_UNSIGNED_NORMALIZED, 10),
        (tex::SRGB8_ALPHA8, GL_UNSIGNED_NORMALIZED, 8),
    ] {
        attach_new(&mut g, GL_COLOR_ATTACHMENT2, format, 4, 4);
        assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE, "{format:#x}");
        let at = |g: &mut Gl, pname| param(g, GL_COLOR_ATTACHMENT2, pname);
        assert_eq!(at(&mut g, GL_FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE), Some(component as GLint), "{format:#x}");
        assert_eq!(at(&mut g, GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE), Some(red), "{format:#x}");
        let encoding = if format == tex::SRGB8_ALPHA8 { GL_SRGB } else { GL_LINEAR };
        assert_eq!(at(&mut g, GL_FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING), Some(encoding as GLint), "{format:#x}");
    }
    // One depth-stencil image at both points; DEPTH_STENCIL_ATTACHMENT
    // names it.
    let ds = rb(&mut g, tex::DEPTH24_STENCIL8, 4, 4);
    attach(&mut g, GL_DEPTH_STENCIL_ATTACHMENT, ds);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_COMPLETE);
    let name = GL_FRAMEBUFFER_ATTACHMENT_OBJECT_NAME;
    assert_eq!(param(&mut g, GL_DEPTH_STENCIL_ATTACHMENT, name), Some(ds as GLint));
    let component = GL_FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE;
    assert_eq!(param(&mut g, GL_STENCIL_ATTACHMENT, component), Some(GL_UNSIGNED_INT as GLint));
    // §4.4.4.2: depth and stencil from different images are unsupported;
    // and the depth-stencil query has no one answer (§6.1.13).
    attach_new(&mut g, GL_STENCIL_ATTACHMENT, GL_STENCIL_INDEX8, 4, 4);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_UNSUPPORTED);
    assert_eq!(param(&mut g, GL_DEPTH_STENCIL_ATTACHMENT, name), None);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // Attachment points past GL_MAX_COLOR_ATTACHMENTS.
    framebuffer_renderbuffer(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT4, GL_RENDERBUFFER, ds);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert!(diags().is_empty());

    // OpenGL ES 2.0 keeps its rules: mixed sizes are incomplete
    // dimensions, and ES 3.0's formats are not renderbuffer formats.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    fbo(&mut g2);
    attach_new(&mut g2, GL_COLOR_ATTACHMENT0, GL_RGBA4, 4, 4);
    attach_new(&mut g2, GL_DEPTH_ATTACHMENT, GL_DEPTH_COMPONENT16, 8, 8);
    assert_eq!(status(&mut g2), GL_FRAMEBUFFER_INCOMPLETE_DIMENSIONS);
    renderbuffer_storage(&mut g2, GL_RENDERBUFFER, tex::RGBA8UI, 4, 4);
    assert_eq!(get_error(&mut g2), GL_INVALID_ENUM);
    framebuffer_renderbuffer(&mut g2, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT1, GL_RENDERBUFFER, 0);
    assert_eq!(get_error(&mut g2), GL_INVALID_ENUM);
}

#[test]
fn clear_buffer_clears_one_buffer_of_its_kind() {
    let (mut g, _) = Gl::current_es3(4, 4);
    fbo(&mut g);
    attach_new(&mut g, GL_COLOR_ATTACHMENT0, GL_RGBA8, 4, 4);
    attach_new(&mut g, GL_COLOR_ATTACHMENT1, tex::RGBA8UI, 4, 4);
    attach_new(&mut g, GL_DEPTH_STENCIL_ATTACHMENT, tex::DEPTH24_STENCIL8, 4, 4);
    set_draw_buffers(&mut g, &[GL_COLOR_ATTACHMENT0, GL_COLOR_ATTACHMENT1]);
    let clears = |g: &mut Gl, f: &dyn Fn(&mut Gl)| -> Vec<Command> {
        let from = g.dev.log().len();
        f(g);
        assert_eq!(get_error(g), GL_NO_ERROR);
        sent_since(g, from)
            .into_iter()
            .filter(|c| matches!(c, Command::Clear { .. } | Command::ClearBuffer(_)))
            .collect()
    };
    // ES 3.0.6 §4.2.3: Clear leaves an integer buffer undefined, so each
    // other drawn buffer is cleared alone, then depth and stencil.
    state(&mut g, |s| s.set_clear_color(0.25, 0.5, 0.75, 1.0)).unwrap();
    let all = GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT;
    let sent = clears(&mut g, &|g| clear(g, all));
    let color = [0.25f32, 0.5, 0.75, 1.0].map(f32::to_bits);
    let float0 = ClearBuffer {
        buffer: fb::CLEAR_COLOR,
        drawbuffer: 0,
        kind: fb::CLEAR_FLOAT,
        value: color,
        depth: 0.0,
        stencil: 0,
    };
    let depth_stencil = Command::Clear { mask: GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT };
    assert_eq!(sent, [Command::ClearBuffer(float0), depth_stencil]);
    // Each call clears its own kind.
    let sent = clears(&mut g, &|g| clear_buffer(g, "glClearBufferuiv", 1, Some(ClearValue::Uint([1, 2, 3, 4]))));
    let uint1 = ClearBuffer { drawbuffer: 1, kind: fb::CLEAR_UINT, value: [1, 2, 3, 4], ..float0 };
    assert_eq!(sent, [Command::ClearBuffer(uint1)]);
    // §4.2.3: depth clamps to [0, 1].
    let sent = clears(&mut g, &|g| clear_buffer(g, "glClearBufferfi", 0, Some(ClearValue::DepthStencil(2.0, 7))));
    let ds = ClearBuffer { buffer: fb::CLEAR_DEPTH_STENCIL, depth: 1.0, stencil: 7, value: [0; 4], ..float0 };
    assert_eq!(sent, [Command::ClearBuffer(ds)]);
    // A value of another kind than the buffer's is undefined in ES 3.0
    // and refused by WebGL 2: skipped, and reported once.
    assert!(clears(&mut g, &|g| clear_buffer(g, "glClearBufferfv", 1, Some(ClearValue::Float([0.0; 4])))).is_empty());
    assert!(clears(&mut g, &|g| clear_buffer(g, "glClearBufferiv", 0, Some(ClearValue::Int([0; 4])))).is_empty());
    assert_eq!(diags().len(), 1);
    // A draw buffer of GL_NONE clears nothing.
    set_draw_buffers(&mut g, &[GL_COLOR_ATTACHMENT0]);
    assert!(clears(&mut g, &|g| clear_buffer(g, "glClearBufferuiv", 1, Some(ClearValue::Uint([0; 4])))).is_empty());
    // The errors, in dEQP's order.
    let error = |g: &mut Gl, drawbuffer, value| {
        clear_buffer(g, "glClearBufferiv", drawbuffer, value);
        get_error(g)
    };
    assert_eq!(error(&mut g, 9, None), GL_INVALID_ENUM);
    assert_eq!(error(&mut g, -1, Some(ClearValue::Int([0; 4]))), GL_INVALID_VALUE);
    assert_eq!(error(&mut g, 4, Some(ClearValue::Int([0; 4]))), GL_INVALID_VALUE);
    assert_eq!(error(&mut g, 1, Some(ClearValue::Stencil(0))), GL_INVALID_VALUE);
    assert_eq!(error(&mut g, 1, Some(ClearValue::Depth(0.0))), GL_INVALID_VALUE);
    assert!(diags().is_empty());
    // OpenGL ES 2.0 has none.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    assert_eq!(error(&mut g2, 0, Some(ClearValue::Depth(0.0))), GL_INVALID_OPERATION);
}

#[test]
fn draws_write_each_output_to_its_draw_buffer() {
    let (mut g, _) = Gl::current_es3(4, 4);
    // The default framebuffer's GL_NONE draws and clears no color.
    set_draw_buffers(&mut g, &[GL_NONE]);
    outputs_program(&mut g, "out vec4 c;", "c = vec4(2.0);");
    let from = g.dev.log().len();
    assert!(draws(&mut g));
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    let sent = sent_since(&mut g, from);
    let mask = sent.iter().rev().find_map(|c| match c {
        Command::SetState(b) => b.color_mask,
        _ => None,
    });
    assert_eq!(mask, Some([false; 4]), "{sent:?}");
    set_draw_buffers(&mut g, &[GL_BACK]);

    // A float buffer at 0, a fixed-point one at 1, an unsigned one at 2.
    fbo(&mut g);
    attach_new(&mut g, GL_COLOR_ATTACHMENT0, tex::RGBA16F, 4, 4);
    attach_new(&mut g, GL_COLOR_ATTACHMENT1, GL_RGBA8, 4, 4);
    attach_new(&mut g, GL_COLOR_ATTACHMENT2, tex::RGBA8UI, 4, 4);
    set_draw_buffers(&mut g, &[GL_COLOR_ATTACHMENT0, GL_COLOR_ATTACHMENT1, GL_COLOR_ATTACHMENT2]);
    let outputs = "layout(location = 0) out vec4 f[2];\nlayout(location = 2) out uvec4 u;";
    outputs_program(&mut g, outputs, "f[0] = vec4(2.0); f[1] = vec4(2.0); u = uvec4(9u);");
    let from = g.dev.log().len();
    assert!(draws(&mut g));
    // The flip uniform's .z marks the buffers that clamp (ES 3.0.6
    // §4.1.7): all but the float one (the integer one, and 3 with no
    // image, are set though unused).
    let flip = sent_since(&mut g, from).into_iter().find_map(|c| match c {
        Command::UniformData(UniformData { location, data, .. }) if location == uniform::FLIP_LOCATION => Some(data),
        _ => None,
    });
    assert_eq!(flip.map(|d| f32::from_bits(d[2])), Some(0b1110 as f32));
    assert!(diags().is_empty());

    // An output of another kind than its buffer's: undefined in ES 3.0,
    // refused by WebGL 2, skipped with one report.
    set_draw_buffers(&mut g, &[GL_COLOR_ATTACHMENT0, GL_COLOR_ATTACHMENT1, GL_COLOR_ATTACHMENT2]);
    outputs_program(&mut g, "layout(location = 2) out vec4 c;", "c = vec4(1.0);");
    assert!(!draws(&mut g));
    assert!(!draws(&mut g));
    assert_eq!(diags().len(), 1);
    // Not drawn to, the integer buffer takes any output.
    set_draw_buffers(&mut g, &[GL_COLOR_ATTACHMENT0, GL_COLOR_ATTACHMENT1]);
    assert!(draws(&mut g));

    // Blending into a 32-bit float buffer needs GL_EXT_float_blend.
    attach_new(&mut g, GL_COLOR_ATTACHMENT0, tex::RGBA32F, 4, 4);
    attach_new(&mut g, GL_COLOR_ATTACHMENT1, tex::RGBA32F, 4, 4);
    state(&mut g, |s| s.enable(GL_BLEND, true)).unwrap();
    assert!(!draws(&mut g));
    assert_eq!(diags().len(), 1);
    state(&mut g, |s| s.enable(GL_BLEND, false)).unwrap();
    assert!(draws(&mut g));
    assert!(diags().is_empty());
}

#[test]
fn es3_contexts_list_ext_color_buffer_float() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let joined: Vec<&str> = EXTENSION_LIST_ES3.iter().map(|e| e.to_str().unwrap()).collect();
    assert_eq!(joined.join(" "), EXTENSIONS_ES3.to_str().unwrap());
    assert_eq!(get_string(&mut g, GL_EXTENSIONS), Some(EXTENSIONS_ES3));
    assert!(EXTENSIONS_ES3.to_str().unwrap().split(' ').any(|e| e == "GL_EXT_color_buffer_float"));
    // An OpenGL ES 2.0 context does not: the extension needs ES 3.0.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    assert_eq!(get_string(&mut g2, GL_EXTENSIONS), Some(EXTENSIONS));
    assert!(!EXTENSIONS.to_str().unwrap().contains("GL_EXT_color_buffer_float"));
}

#[test]
fn a_renderbuffer_without_storage_has_no_bits() {
    // ES 3.0.6 Table 6.15: a renderbuffer's sizes are 0 until it is given
    // storage, and an attachment of one answers them so; the framebuffer
    // is attachment incomplete (an image of no size).
    let (mut g, _) = Gl::current_es3(4, 4);
    fbo(&mut g);
    for (point, format) in [(GL_COLOR_ATTACHMENT0, GL_RGBA8), (GL_DEPTH_ATTACHMENT, GL_DEPTH_COMPONENT16)] {
        let mut name = 0;
        unsafe { gen_renderbuffers(&mut g, 1, &mut name) };
        state(&mut g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, name)).unwrap();
        attach(&mut g, point, name);
        for pname in GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE..=GL_FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE {
            assert_eq!(param(&mut g, point, pname), Some(0), "{point:#x} {pname:#x}");
        }
        assert_eq!(status(&mut g), GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT);
        // Once stored, the format's bits.
        renderbuffer_storage(&mut g, GL_RENDERBUFFER, format, 4, 4);
        let (pname, bits) = if point == GL_DEPTH_ATTACHMENT {
            (GL_FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE, 16)
        } else {
            (GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE, 8)
        };
        assert_eq!(param(&mut g, point, pname), Some(bits));
        framebuffer_renderbuffer(&mut g, GL_FRAMEBUFFER, point, GL_RENDERBUFFER, 0);
    }
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn an_es3_context_has_no_rgb16f_renderbuffer() {
    // GL_EXT_color_buffer_half_float alone makes RGB16F a renderbuffer
    // format, and an ES 3.0 context does not list it; an ES 2.0 context
    // does, and keeps the format.
    let (mut g, _) = Gl::current_es3(4, 4);
    let mut name = 0;
    unsafe { gen_renderbuffers(&mut g, 1, &mut name) };
    state(&mut g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, name)).unwrap();
    renderbuffer_storage(&mut g, GL_RENDERBUFFER, GL_RGB16F, 4, 4);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    renderbuffer_storage(&mut g, GL_RENDERBUFFER, GL_RGBA16F, 4, 4);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    rb(&mut g, GL_RGB16F_EXT, 4, 4);
    assert!(diags().is_empty());
}

#[test]
fn a_sized_copy_from_an_incomplete_framebuffer_is_refused() {
    // ES 3.0.6 §3.8.5: an incomplete read framebuffer fails the copy,
    // whatever internal format it would give.
    let (mut g, _) = Gl::current_es3(4, 4);
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, 1)).unwrap();
    fbo(&mut g);
    assert_eq!(status(&mut g), GL_FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT);
    copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, tex::RGBA8, 0, 0, 1, 1, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_FRAMEBUFFER_OPERATION);
    assert!(diags().is_empty());
}
