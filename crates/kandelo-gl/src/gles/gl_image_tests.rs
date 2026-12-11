//! EGLImages of GL objects over `FakeDevice` (Rust GPU slice 5 Task 12):
//! each target and EGL 1.5 §3.9.1 error, levels and completeness, the
//! export/import handshake between contexts, orphaning, and lifetimes.

use super::framebuffer::{gen_renderbuffers, renderbuffer_storage};
use super::tests::{Gl, diags};
use super::texture::egl_image_target;
use super::*;
use crate::egl::image::{EGL_GL_RENDERBUFFER, EGL_GL_TEXTURE_2D, EGL_GL_TEXTURE_LEVEL, EGL_GL_TEXTURE_ZOFFSET};
use crate::egl::{self, DISPLAY, EGLAttrib, EGLint, NO_HANDLE};
use kgpu_stream::{ImageCreate, ImageDesc, img};
use std::string::String;
use std::vec::Vec;

const CUBE_PX: EGLint = 0x30B3;
const PRESERVED: EGLAttrib = 0x30D2;

/// The current context's handle and kgpu id.
fn current(g: &mut Gl) -> (usize, u32) {
    let (_, r) = egl::current().expect("current");
    (r.handle, g.drv.context_mut(r).unwrap().kgpu_context())
}

/// A texture named `name` of `target`, bound, with every face's level 0
/// 64x64 RGBA and the minification filter `min`.
fn texture(g: &mut Gl, target: GLenum, min: GLenum) -> GLuint {
    let mut name = 0;
    unsafe { gen_textures(g, 1, &mut name) };
    state(g, |s| s.bind_texture(target, name)).unwrap();
    let faces: Vec<GLenum> = if target == GL_TEXTURE_2D {
        vec![GL_TEXTURE_2D]
    } else {
        (GL_TEXTURE_CUBE_MAP_POSITIVE_X..=GL_TEXTURE_CUBE_MAP_NEGATIVE_Z).collect()
    };
    for face in faces {
        unsafe { tex_image_2d(g, face, 0, GL_RGBA as GLint, 64, 64, 0, GL_RGBA, GL_UNSIGNED_BYTE, core::ptr::null()) };
    }
    tex_parameter_i(g, target, GL_TEXTURE_MIN_FILTER, min as GLint);
    assert_eq!(get_error(g), GL_NO_ERROR);
    name
}

/// A 64x64 renderbuffer of `format`, bound.
fn renderbuffer(g: &mut Gl, format: GLenum) -> GLuint {
    let mut name = 0;
    unsafe { gen_renderbuffers(g, 1, &mut name) };
    state(g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, name)).unwrap();
    renderbuffer_storage(g, GL_RENDERBUFFER, format, 64, 64);
    assert_eq!(get_error(g), GL_NO_ERROR);
    name
}

fn create(g: &mut Gl, ctx: usize, target: EGLint, name: GLuint, attribs: &[EGLAttrib]) -> usize {
    let mut list: Vec<EGLAttrib> = attribs.to_vec();
    list.push(egl::EGL_NONE as EGLAttrib);
    g.drv.create_image(&mut g.dev, DISPLAY, ctx, target as u32, name as usize, &list)
}

/// `create` that must fail with `error`.
fn refused(g: &mut Gl, ctx: usize, target: EGLint, name: GLuint, attribs: &[EGLAttrib], error: EGLint) {
    assert_eq!(create(g, ctx, target, name, attribs), NO_HANDLE, "target {target:#x} name {name}");
    assert_eq!(egl::eglGetError(), error, "target {target:#x} name {name} attribs {attribs:?}");
}

/// Every command the context with kgpu id `kgpu` submitted.
fn commands_of(g: &Gl, kgpu: u32) -> Vec<Command> {
    g.dev
        .log()
        .iter()
        .filter_map(|c| match c {
            crate::kgpu::Call::Submit { context, commands, .. } if *context == kgpu => Some(commands.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

const RGBA_64: ImageDesc = ImageDesc { width: 64, height: 64, format: GL_RGBA, type_: GL_UNSIGNED_BYTE };

#[test]
fn texture_2d_image_queues_image_create_in_its_context() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (ctx, kgpu) = current(&mut g);
    let name = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
    let image = create(&mut g, ctx, EGL_GL_TEXTURE_2D, name, &[EGL_GL_TEXTURE_LEVEL as EGLAttrib, 0, PRESERVED, 1]);
    assert_ne!(image, NO_HANDLE);
    assert_eq!(egl::eglGetError(), egl::EGL_SUCCESS);
    flush(&mut g);
    let commands = commands_of(&g, kgpu);
    assert!(commands.iter().any(|c| matches!(c, Command::ImageCreate(ImageCreate {
        kind: img::TEXTURE, face: GL_TEXTURE_2D, level: 0, desc: RGBA_64, ..
    }))), "{commands:?}");
    // No BO: the submission lists nothing (ruling F19).
    let (_, buffers) = g.submits().pop().unwrap();
    assert!(buffers.iter().all(|b| b.access & wasm_posix_shared::kgpu::KGPU_ACCESS_BO == 0));
}

#[test]
fn each_target_and_error() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (ctx, _) = current(&mut g);
    let flat = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
    let cube = texture(&mut g, GL_TEXTURE_CUBE_MAP, GL_LINEAR);
    let color = renderbuffer(&mut g, GL_RGBA4);
    let depth = renderbuffer(&mut g, GL_DEPTH_COMPONENT16);
    let stencil = renderbuffer(&mut g, GL_STENCIL_INDEX8);
    let level = |l| [EGL_GL_TEXTURE_LEVEL as EGLAttrib, l];
    // ctx: EGL_NO_CONTEXT, or not a context of the display.
    refused(&mut g, NO_HANDLE, EGL_GL_TEXTURE_2D, flat, &[], egl::EGL_BAD_CONTEXT);
    refused(&mut g, 0x1234_5678, EGL_GL_TEXTURE_2D, flat, &[], egl::EGL_BAD_CONTEXT);
    // buffer: 0, no object, an object of another type.
    refused(&mut g, ctx, EGL_GL_TEXTURE_2D, 0, &[], egl::EGL_BAD_PARAMETER);
    refused(&mut g, ctx, EGL_GL_TEXTURE_2D, 999, &[], egl::EGL_BAD_PARAMETER);
    refused(&mut g, ctx, EGL_GL_TEXTURE_2D, cube, &[], egl::EGL_BAD_PARAMETER);
    refused(&mut g, ctx, CUBE_PX, flat, &[], egl::EGL_BAD_PARAMETER);
    refused(&mut g, ctx, EGL_GL_RENDERBUFFER, flat + 1000, &[], egl::EGL_BAD_PARAMETER);
    // Levels: past the maximum, or not one of a complete texture's.
    refused(&mut g, ctx, EGL_GL_TEXTURE_2D, flat, &level(13), egl::EGL_BAD_MATCH);
    refused(&mut g, ctx, EGL_GL_TEXTURE_2D, flat, &level(-1), egl::EGL_BAD_MATCH);
    // Attributes: one of no table, one valid for another target.
    refused(&mut g, ctx, EGL_GL_TEXTURE_2D, flat, &[0x3333, 0], egl::EGL_BAD_PARAMETER);
    refused(&mut g, ctx, EGL_GL_TEXTURE_2D, flat, &[EGL_GL_TEXTURE_ZOFFSET as EGLAttrib, 0], egl::EGL_BAD_MATCH);
    refused(&mut g, ctx, EGL_GL_RENDERBUFFER, color, &level(0), egl::EGL_BAD_MATCH);
    // Every target succeeds once; another image of the same (face, level)
    // is refused, since an image's source is an EGLImage sibling. Another
    // face is a resource of its own (Task 12 review M3).
    assert_ne!(create(&mut g, ctx, CUBE_PX + 5, cube, &[]), NO_HANDLE);
    refused(&mut g, ctx, CUBE_PX + 5, cube, &[], egl::EGL_BAD_ACCESS);
    assert_ne!(create(&mut g, ctx, CUBE_PX + 4, cube, &[]), NO_HANDLE);
    refused(&mut g, ctx, CUBE_PX + 4, cube, &[], egl::EGL_BAD_ACCESS);
    assert_ne!(create(&mut g, ctx, EGL_GL_TEXTURE_2D, flat, &[PRESERVED, 1]), NO_HANDLE);
    refused(&mut g, ctx, EGL_GL_TEXTURE_2D, flat, &[], egl::EGL_BAD_ACCESS);
    for rb in [color, depth, stencil] {
        assert_ne!(create(&mut g, ctx, EGL_GL_RENDERBUFFER, rb, &[]), NO_HANDLE, "renderbuffer {rb}");
        refused(&mut g, ctx, EGL_GL_RENDERBUFFER, rb, &[], egl::EGL_BAD_ACCESS);
    }
    // A renderbuffer without storage is not complete.
    let mut empty = 0;
    unsafe { gen_renderbuffers(&mut g, 1, &mut empty) };
    state(&mut g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, empty)).unwrap();
    refused(&mut g, ctx, EGL_GL_RENDERBUFFER, empty, &[], egl::EGL_BAD_PARAMETER);
}

#[test]
fn a_multisampled_renderbuffer_is_no_image_source() {
    // EGL_KHR_gl_renderbuffer_image: EGL_BAD_PARAMETER.
    let (mut g, _) = Gl::current_es3(4, 4);
    let (ctx, _) = current(&mut g);
    let rb = renderbuffer(&mut g, GL_RGBA8_OES);
    super::framebuffer::renderbuffer_storage_multisample(&mut g, GL_RENDERBUFFER, 2, GL_RGBA8_OES, 64, 64);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    refused(&mut g, ctx, EGL_GL_RENDERBUFFER, rb, &[], egl::EGL_BAD_PARAMETER);
    // Single-sampled again, it is one.
    renderbuffer_storage(&mut g, GL_RENDERBUFFER, GL_RGBA8_OES, 64, 64);
    assert_ne!(create(&mut g, ctx, EGL_GL_RENDERBUFFER, rb, &[]), NO_HANDLE);
}

#[test]
fn levels_follow_the_completeness_rule() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (ctx, _) = current(&mut g);
    // Level 0 alone, mipmap filter (incomplete): allowed, as dEQP's
    // `_level0_only` cases make it.
    let only = texture(&mut g, GL_TEXTURE_2D, GL_NEAREST_MIPMAP_LINEAR);
    assert_ne!(create(&mut g, ctx, EGL_GL_TEXTURE_2D, only, &[]), NO_HANDLE);
    // Incomplete with another level specified: EGL_BAD_PARAMETER at level
    // 0, and at any other level.
    let partial = texture(&mut g, GL_TEXTURE_2D, GL_NEAREST_MIPMAP_LINEAR);
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 1, GL_RGBA as GLint, 32, 32, 0, GL_RGBA, GL_UNSIGNED_BYTE, core::ptr::null()) };
    refused(&mut g, ctx, EGL_GL_TEXTURE_2D, partial, &[], egl::EGL_BAD_PARAMETER);
    refused(&mut g, ctx, EGL_GL_TEXTURE_2D, partial, &[EGL_GL_TEXTURE_LEVEL as EGLAttrib, 1], egl::EGL_BAD_PARAMETER);
    // Complete: any of its levels.
    let full = texture(&mut g, GL_TEXTURE_2D, GL_NEAREST_MIPMAP_LINEAR);
    generate_mipmap_target(&mut g, GL_TEXTURE_2D);
    let image = create(&mut g, ctx, EGL_GL_TEXTURE_2D, full, &[EGL_GL_TEXTURE_LEVEL as EGLAttrib, 3]);
    assert_ne!(image, NO_HANDLE);
    assert_eq!(g.drv.gl_image(image).unwrap().desc, ImageDesc { width: 8, height: 8, ..RGBA_64 });
    assert!(!g.drv.gl_image(image).unwrap().texture_ok, "a level above 0 is no texture sibling's");
    // A cube map with a face missing.
    let mut cube = 0;
    unsafe { gen_textures(&mut g, 1, &mut cube) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_CUBE_MAP, cube)).unwrap();
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_CUBE_MAP_POSITIVE_X, 0, GL_RGBA as GLint, 8, 8, 0, GL_RGBA, GL_UNSIGNED_BYTE, core::ptr::null()) };
    refused(&mut g, ctx, CUBE_PX, cube, &[], egl::EGL_BAD_PARAMETER);
}

#[test]
fn a_sibling_in_another_context_exports_then_imports() {
    // dEQP's render_multiple_contexts: the image is made in one context
    // and its source deleted; a sibling in another, unshared context of
    // the display aliases it.
    let mut g = Gl::current_pbuffer(4, 4).0;
    let (a, a_kgpu) = current(&mut g);
    let name = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
    let image = create(&mut g, a, EGL_GL_TEXTURE_2D, name, &[PRESERVED, 1]);
    unsafe { delete_textures(&mut g, 1, &name) };
    let (b, s) = (g.context(), g.pbuffer(4, 4));
    assert_eq!(g.make_current(s, b), 1);
    let (_, b_kgpu) = current(&mut g);
    let mut sibling = 0;
    unsafe { gen_textures(&mut g, 1, &mut sibling) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, sibling)).unwrap();
    egl_image_target(&mut g, GL_TEXTURE_2D, image, false);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    let from_a = commands_of(&g, a_kgpu);
    let create_at = from_a.iter().position(|c| matches!(c, Command::ImageCreate(_))).unwrap();
    let Command::ImageCreate(created) = from_a[create_at] else { unreachable!() };
    assert!(from_a[create_at..].contains(&Command::ImageExport { image: created.image, to: b_kgpu }), "{from_a:?}");
    let from_b = commands_of(&g, b_kgpu);
    let import = from_b
        .iter()
        .find_map(|c| match *c {
            Command::ImageImport { image, from, source, desc } if from == a_kgpu && source == created.image => {
                assert_eq!(desc, RGBA_64);
                Some(image)
            }
            _ => None,
        })
        .expect("an import");
    assert!(from_b.iter().any(|c| matches!(c, Command::TextureFromImage { image, .. } if *image == import)));
    // A second sibling in b needs no second import.
    let mut again = 0;
    unsafe { gen_textures(&mut g, 1, &mut again) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, again)).unwrap();
    egl_image_target(&mut g, GL_TEXTURE_2D, image, false);
    flush(&mut g);
    assert_eq!(commands_of(&g, b_kgpu).iter().filter(|c| matches!(c, Command::ImageImport { .. })).count(), 1);
    assert_eq!(commands_of(&g, a_kgpu).iter().filter(|c| matches!(c, Command::ImageExport { .. })).count(), 1);
}

#[test]
fn re_specifying_the_source_orphans_it_keeping_its_other_images() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (ctx, kgpu) = current(&mut g);
    // A single-level source: fresh storage, nothing kept.
    let only = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
    assert_ne!(create(&mut g, ctx, EGL_GL_TEXTURE_2D, only, &[]), NO_HANDLE);
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 16, 16, 0, GL_RGBA, GL_UNSIGNED_BYTE, core::ptr::null()) };
    flush(&mut g);
    let commands = commands_of(&g, kgpu);
    let at = commands.iter().position(|c| matches!(c, Command::TextureOrphan { .. })).expect("orphaned");
    assert!(matches!(commands[at + 1], Command::TextureImage(t) if t.width == 16), "{commands:?}");
    // It is no longer a source: a new image of it is allowed.
    assert_ne!(create(&mut g, ctx, EGL_GL_TEXTURE_2D, only, &[]), NO_HANDLE);
    // A cube source's face: the other five faces are kept.
    let cube = texture(&mut g, GL_TEXTURE_CUBE_MAP, GL_LINEAR);
    assert_ne!(create(&mut g, ctx, CUBE_PX + 2, cube, &[]), NO_HANDLE);
    let before = commands_of(&g, kgpu).len();
    flush(&mut g);
    // Re-specifying another face changes nothing of the image.
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_CUBE_MAP_POSITIVE_X, 0, GL_RGBA as GLint, 64, 64, 0, GL_RGBA, GL_UNSIGNED_BYTE, core::ptr::null()) };
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_CUBE_MAP_POSITIVE_Y, 0, GL_RGBA as GLint, 64, 64, 0, GL_RGBA, GL_UNSIGNED_BYTE, core::ptr::null()) };
    flush(&mut g);
    let commands = commands_of(&g, kgpu)[before..].to_vec();
    let at = commands.iter().position(|c| matches!(c, Command::TextureOrphan { .. })).expect("orphaned");
    let keeps: Vec<u32> = commands[at..].iter().filter_map(|c| match c {
        Command::TextureKeep(k) => Some(k.face),
        _ => None,
    }).collect();
    assert_eq!(keeps, vec![
        GL_TEXTURE_CUBE_MAP_POSITIVE_X, GL_TEXTURE_CUBE_MAP_NEGATIVE_X, GL_TEXTURE_CUBE_MAP_NEGATIVE_Y,
        GL_TEXTURE_CUBE_MAP_POSITIVE_Z, GL_TEXTURE_CUBE_MAP_NEGATIVE_Z,
    ]);
    assert_eq!(commands.iter().filter(|c| matches!(c, Command::TextureOrphan { .. })).count(), 1);
}

#[test]
fn generate_mipmap_orphans_only_an_incomplete_source() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (ctx, kgpu) = current(&mut g);
    let complete = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
    assert_ne!(create(&mut g, ctx, EGL_GL_TEXTURE_2D, complete, &[]), NO_HANDLE);
    generate_mipmap_target(&mut g, GL_TEXTURE_2D);
    flush(&mut g);
    assert!(!commands_of(&g, kgpu).iter().any(|c| matches!(c, Command::TextureOrphan { .. })));
    let incomplete = texture(&mut g, GL_TEXTURE_2D, GL_NEAREST_MIPMAP_LINEAR);
    assert_ne!(create(&mut g, ctx, EGL_GL_TEXTURE_2D, incomplete, &[]), NO_HANDLE);
    generate_mipmap_target(&mut g, GL_TEXTURE_2D);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    let commands = commands_of(&g, kgpu);
    let at = commands.iter().position(|c| matches!(c, Command::TextureOrphan { .. })).expect("orphaned");
    assert!(matches!(commands[at + 1], Command::TextureKeep(k) if k.level == 0 && k.desc == RGBA_64));
    assert!(matches!(commands[at + 2], Command::GenerateMipmap { .. }));
}

#[test]
fn a_sibling_outlives_the_image_and_the_source_and_orphans_alone() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (ctx, kgpu) = current(&mut g);
    let source = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
    let image = create(&mut g, ctx, EGL_GL_TEXTURE_2D, source, &[]);
    let mut sibling = 0;
    unsafe { gen_textures(&mut g, 1, &mut sibling) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, sibling)).unwrap();
    egl_image_target(&mut g, GL_TEXTURE_2D, image, false);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // Destroying the image releases the table entry; the sibling stays
    // one (it still refuses mipmaps of its own).
    assert_eq!(g.drv.destroy_image(&mut g.dev, DISPLAY, image), 1);
    unsafe { delete_textures(&mut g, 1, &source) };
    generate_mipmap_target(&mut g, GL_TEXTURE_2D);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    flush(&mut g);
    let commands = commands_of(&g, kgpu);
    assert!(commands.iter().any(|c| matches!(c, Command::ImageRelease { .. })), "{commands:?}");
    // Re-specifying the sibling orphans it alone: no orphan of anything
    // else, and it may now generate mipmaps.
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 64, 64, 0, GL_RGBA, GL_UNSIGNED_BYTE, core::ptr::null()) };
    generate_mipmap_target(&mut g, GL_TEXTURE_2D);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    assert!(!commands_of(&g, kgpu).iter().any(|c| matches!(c, Command::TextureOrphan { .. })));
    // A destroyed image makes no more siblings.
    egl_image_target(&mut g, GL_TEXTURE_2D, image, false);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
}

#[test]
fn what_webgl_2_cannot_alias_is_invalid_operation_said_once() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (ctx, _) = current(&mut g);
    let cube = texture(&mut g, GL_TEXTURE_CUBE_MAP, GL_LINEAR);
    let face = create(&mut g, ctx, CUBE_PX, cube, &[]);
    let depth = renderbuffer(&mut g, GL_DEPTH_COMPONENT16);
    let depth_image = create(&mut g, ctx, EGL_GL_RENDERBUFFER, depth, &[]);
    let mut lum = 0;
    unsafe { gen_textures(&mut g, 1, &mut lum) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, lum)).unwrap();
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_LUMINANCE as GLint, 8, 8, 0, GL_LUMINANCE, GL_UNSIGNED_BYTE, core::ptr::null()) };
    let lum_image = create(&mut g, ctx, EGL_GL_TEXTURE_2D, lum, &[]);
    assert!([face, depth_image, lum_image].iter().all(|&i| i != NO_HANDLE));
    let before = diags().len();
    let mut t = 0;
    unsafe { gen_textures(&mut g, 1, &mut t) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, t)).unwrap();
    for image in [face, depth_image] {
        egl_image_target(&mut g, GL_TEXTURE_2D, image, false);
        assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    }
    // A luminance image samples, but is renderable at no attachment.
    egl_image_target(&mut g, GL_TEXTURE_2D, lum_image, false);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let rb = renderbuffer(&mut g, GL_RGBA4);
    egl_image_target(&mut g, GL_RENDERBUFFER, lum_image, true);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // A cube face and a depth renderbuffer make renderbuffer siblings.
    egl_image_target(&mut g, GL_RENDERBUFFER, face, true);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    egl_image_target(&mut g, GL_RENDERBUFFER, depth_image, true);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(state(&mut g, |s| s.renderbuffer(rb).format).unwrap(), GL_DEPTH_COMPONENT16);
    // One diagnostic per reason.
    let said = diags()[before..].to_vec();
    assert_eq!(said.len(), 2, "{said:?}");
}

#[test]
fn a_color_renderbuffer_image_has_texture_siblings() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (ctx, _) = current(&mut g);
    let rb = renderbuffer(&mut g, GL_RGB565);
    let image = create(&mut g, ctx, EGL_GL_RENDERBUFFER, rb, &[PRESERVED, 1]);
    let mut t = 0;
    unsafe { gen_textures(&mut g, 1, &mut t) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, t)).unwrap();
    egl_image_target(&mut g, GL_TEXTURE_2D, image, false);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let level = state(&mut g, |s| s.bound_texture(GL_TEXTURE_2D).level(0, 0)).unwrap().unwrap();
    assert_eq!((level.format, level.type_, level.width), (GL_RGB, GL_UNSIGNED_SHORT_5_6_5, 64));
}

#[test]
fn an_image_dies_with_the_last_context_that_held_it() {
    // Known gaps: the executor's image lives in its holders' tables, so
    // once every holder is gone a sibling has no storage to share.
    let mut g = Gl::current_pbuffer(4, 4).0;
    let (a, _) = current(&mut g);
    let name = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
    let image = create(&mut g, a, EGL_GL_TEXTURE_2D, name, &[]);
    let (b, s) = (g.context(), g.pbuffer(4, 4));
    assert_eq!(g.make_current(s, b), 1);
    assert_eq!(g.drv.destroy_context(&mut g.dev, DISPLAY, a), 1);
    let before = diags().len();
    let mut t = 0;
    unsafe { gen_textures(&mut g, 1, &mut t) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, t)).unwrap();
    egl_image_target(&mut g, GL_TEXTURE_2D, image, false);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert!(diags()[before..].iter().any(|d| d.contains("last context that held it")), "{:?}", diags());
}

#[test]
fn dma_buf_images_keep_refusing_a_context() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (ctx, _) = current(&mut g);
    let attribs = [egl::EGL_NONE as EGLAttrib];
    let target = crate::egl::image::EGL_LINUX_DMA_BUF_EXT as u32;
    assert_eq!(g.drv.create_image(&mut g.dev, DISPLAY, ctx, target, 0, &attribs), NO_HANDLE);
    assert_eq!(egl::eglGetError(), egl::EGL_BAD_CONTEXT);
}

#[test]
fn a_source_stays_one_after_its_image_is_destroyed() {
    // Task 12 review I1 (a): KHR_image_base keeps the source an EGLImage
    // sibling while any sibling shares its storage, after eglDestroyImage
    // too. Re-specifying it then still orphans it, so the sibling in the
    // other context keeps the old storage instead of sampling the new
    // size in place.
    let mut g = Gl::current_pbuffer(4, 4).0;
    let (a, a_kgpu) = current(&mut g);
    let source = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
    let image = create(&mut g, a, EGL_GL_TEXTURE_2D, source, &[]);
    let (b, s) = (g.context(), g.pbuffer(4, 4));
    assert_eq!(g.make_current(s, b), 1);
    let mut sibling = 0;
    unsafe { gen_textures(&mut g, 1, &mut sibling) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, sibling)).unwrap();
    egl_image_target(&mut g, GL_TEXTURE_2D, image, false);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    assert_eq!(g.drv.destroy_image(&mut g.dev, DISPLAY, image), 1);
    let pa = g.pbuffer(4, 4);
    assert_eq!(g.make_current(pa, a), 1);
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, source)).unwrap();
    // A new image of it is refused: it is still a sibling.
    refused(&mut g, a, EGL_GL_TEXTURE_2D, source, &[], egl::EGL_BAD_ACCESS);
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 16, 16, 0, GL_RGBA, GL_UNSIGNED_BYTE, core::ptr::null()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    let commands = commands_of(&g, a_kgpu);
    let release = commands.iter().position(|c| matches!(c, Command::ImageRelease { .. })).expect("released");
    let orphan = commands.iter().position(|c| matches!(c, Command::TextureOrphan { .. })).expect("orphaned");
    assert!(release < orphan, "{commands:?}");
    assert!(matches!(commands[orphan + 1], Command::TextureImage(t) if t.width == 16), "{commands:?}");
    // Orphaned, it is no longer a source: a new image of it is allowed.
    assert_ne!(create(&mut g, a, EGL_GL_TEXTURE_2D, source, &[]), NO_HANDLE);
}

#[test]
fn a_moved_color_renderbuffer_is_not_imaged_again_after_destroy() {
    // Task 12 review I1 (b): a color renderbuffer's image moves its storage
    // into a texture and makes it that texture's sibling in the executor.
    // After eglDestroyImage a second image of it must be EGL_BAD_ACCESS,
    // not an ImageCreate the executor refuses (EINVAL), which would lose
    // the context.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (ctx, kgpu) = current(&mut g);
    let rb = renderbuffer(&mut g, GL_RGBA4);
    let image = create(&mut g, ctx, EGL_GL_RENDERBUFFER, rb, &[]);
    assert_ne!(image, NO_HANDLE);
    assert_eq!(g.drv.destroy_image(&mut g.dev, DISPLAY, image), 1);
    refused(&mut g, ctx, EGL_GL_RENDERBUFFER, rb, &[], egl::EGL_BAD_ACCESS);
    flush(&mut g);
    assert_eq!(commands_of(&g, kgpu).iter().filter(|c| matches!(c, Command::ImageCreate(_))).count(), 1);
    // Re-specified, it has storage of its own again and may be imaged.
    renderbuffer_storage(&mut g, GL_RENDERBUFFER, GL_RGBA4, 32, 32);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_ne!(create(&mut g, ctx, EGL_GL_RENDERBUFFER, rb, &[]), NO_HANDLE);
}

#[test]
fn each_level_of_a_texture_is_its_own_source() {
    // Task 12 review M3: EGL 1.5 §3.9.1's resource is the (face, level)
    // image, so two levels of one complete texture each make an image,
    // and only the same image again is EGL_BAD_ACCESS. Re-specifying one
    // marked image orphans the texture, which keeps copies of the others
    // and is then no image's source.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (ctx, kgpu) = current(&mut g);
    let full = texture(&mut g, GL_TEXTURE_2D, GL_NEAREST_MIPMAP_LINEAR);
    generate_mipmap_target(&mut g, GL_TEXTURE_2D);
    let level = |l| [EGL_GL_TEXTURE_LEVEL as EGLAttrib, l];
    assert_ne!(create(&mut g, ctx, EGL_GL_TEXTURE_2D, full, &level(0)), NO_HANDLE);
    assert_ne!(create(&mut g, ctx, EGL_GL_TEXTURE_2D, full, &level(2)), NO_HANDLE);
    refused(&mut g, ctx, EGL_GL_TEXTURE_2D, full, &level(0), egl::EGL_BAD_ACCESS);
    refused(&mut g, ctx, EGL_GL_TEXTURE_2D, full, &level(2), egl::EGL_BAD_ACCESS);
    flush(&mut g);
    assert_eq!(commands_of(&g, kgpu).iter().filter(|c| matches!(c, Command::ImageCreate(_))).count(), 2);
    // Re-specifying an unmarked level changes nothing of either image.
    let before = commands_of(&g, kgpu).len();
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 1, GL_RGBA as GLint, 32, 32, 0, GL_RGBA, GL_UNSIGNED_BYTE, core::ptr::null()) };
    flush(&mut g);
    assert!(!commands_of(&g, kgpu)[before..].iter().any(|c| matches!(c, Command::TextureOrphan { .. })));
    // Re-specifying level 2 orphans: every other level is kept.
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 2, GL_RGBA as GLint, 16, 16, 0, GL_RGBA, GL_UNSIGNED_BYTE, core::ptr::null()) };
    flush(&mut g);
    let commands = commands_of(&g, kgpu)[before..].to_vec();
    let at = commands.iter().position(|c| matches!(c, Command::TextureOrphan { .. })).expect("orphaned");
    let kept: Vec<i32> = commands[at..].iter().filter_map(|c| match c {
        Command::TextureKeep(k) => Some(k.level),
        _ => None,
    }).collect();
    assert_eq!(kept, vec![0, 1, 3, 4, 5, 6]);
    // No longer a source anywhere: level 0 may make a new image.
    assert_ne!(create(&mut g, ctx, EGL_GL_TEXTURE_2D, full, &level(0)), NO_HANDLE);
}

/// A bound 2D texture with an 8x8 level 0 of `format` and `type_`.
fn texture_of(g: &mut Gl, format: GLenum, type_: GLenum) -> GLuint {
    let mut name = 0;
    unsafe { gen_textures(g, 1, &mut name) };
    state(g, |s| s.bind_texture(GL_TEXTURE_2D, name)).unwrap();
    unsafe { tex_image_2d(g, GL_TEXTURE_2D, 0, format as GLint, 8, 8, 0, format, type_, core::ptr::null()) };
    assert_eq!(get_error(g), GL_NO_ERROR);
    name
}

#[test]
fn red_green_and_half_float_objects_are_images() {
    // Slice 6 Task 8 ruling (stream version 23): GL_EXT_texture_rg and
    // half-float textures and renderbuffers make EGLImages that alias the
    // GPU worker's object, described by their own pair or format; dEQP-EGL
    // image.api.create_image_gles2_tex2d_{red,rg} expect success.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (ctx, kgpu) = current(&mut g);
    let pairs = [
        (GL_RED_EXT, GL_UNSIGNED_BYTE),
        (GL_RG_EXT, GL_UNSIGNED_BYTE),
        (GL_RED_EXT, GL_HALF_FLOAT_OES),
        (GL_RG_EXT, GL_HALF_FLOAT_OES),
        (GL_RGBA, GL_HALF_FLOAT_OES),
        (GL_RGB, GL_HALF_FLOAT_OES),
        (GL_LUMINANCE, GL_HALF_FLOAT_OES),
    ];
    let before = diags().len();
    for (format, type_) in pairs {
        let name = texture_of(&mut g, format, type_);
        let image = create(&mut g, ctx, EGL_GL_TEXTURE_2D, name, &[]);
        assert_ne!(image, NO_HANDLE, "{format:#x}/{type_:#x}");
        assert_eq!(egl::eglGetError(), egl::EGL_SUCCESS);
    }
    for format in [GL_R8_EXT, GL_RG8_EXT, GL_R16F_EXT, GL_RG16F_EXT, GL_RGBA16F_EXT] {
        let rb = renderbuffer(&mut g, format);
        assert_ne!(create(&mut g, ctx, EGL_GL_RENDERBUFFER, rb, &[]), NO_HANDLE, "{format:#x}");
    }
    assert_eq!(diags().len(), before, "{:?}", &diags()[before..]);
    flush(&mut g);
    let descs: Vec<ImageDesc> = commands_of(&g, kgpu)
        .iter()
        .filter_map(|c| match c {
            Command::ImageCreate(c) => Some(c.desc),
            _ => None,
        })
        .collect();
    let mut want: Vec<ImageDesc> =
        pairs.iter().map(|&(format, type_)| ImageDesc { width: 8, height: 8, format, type_ }).collect();
    want.extend(
        [GL_R8_EXT, GL_RG8_EXT, GL_R16F_EXT, GL_RG16F_EXT, GL_RGBA16F_EXT]
            .map(|format| ImageDesc { width: 64, height: 64, format, type_: 0 }),
    );
    assert_eq!(descs, want);
}

#[test]
fn an_rgb16f_renderbuffer_is_no_image() {
    // WebGL 2 cannot render to RGB16F: the executor stores it as RGBA16F
    // and nothing is drawn into it, so it is refused, with one diagnostic.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (ctx, _) = current(&mut g);
    let rb = renderbuffer(&mut g, GL_RGB16F_EXT);
    let before = diags().len();
    refused(&mut g, ctx, EGL_GL_RENDERBUFFER, rb, &[], egl::EGL_BAD_MATCH);
    let said = diags()[before..].to_vec();
    assert!(said.len() == 1 && said[0].contains("RGB16F"), "{said:?}");
}

#[test]
fn red_green_and_half_float_siblings_take_their_pairs() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (ctx, _) = current(&mut g);
    // An R8 renderbuffer's image samples as a RED byte texture.
    let r8 = renderbuffer(&mut g, GL_R8_EXT);
    let r8_image = create(&mut g, ctx, EGL_GL_RENDERBUFFER, r8, &[]);
    let rg = texture_of(&mut g, GL_RG_EXT, GL_UNSIGNED_BYTE);
    let rg_image = create(&mut g, ctx, EGL_GL_TEXTURE_2D, rg, &[]);
    let half = texture_of(&mut g, GL_RGB, GL_HALF_FLOAT_OES);
    let half_image = create(&mut g, ctx, EGL_GL_TEXTURE_2D, half, &[]);
    let mut t = 0;
    unsafe { gen_textures(&mut g, 1, &mut t) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, t)).unwrap();
    egl_image_target(&mut g, GL_TEXTURE_2D, r8_image, false);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let level = state(&mut g, |s| s.bound_texture(GL_TEXTURE_2D).level(0, 0)).unwrap().unwrap();
    assert_eq!((level.format, level.type_, level.width), (GL_RED_EXT, GL_UNSIGNED_BYTE, 64));
    // An RG byte texture's image makes an RG8 renderbuffer.
    let rb = renderbuffer(&mut g, GL_RGBA4);
    egl_image_target(&mut g, GL_RENDERBUFFER, rg_image, true);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(state(&mut g, |s| s.renderbuffer(rb).format).unwrap(), GL_RG8_EXT);
    // A half-float RGB image samples. It is renderable at no attachment
    // (`img::renderbuffer_format` is None, kgpu-stream's
    // red_green_and_half_float_images_map_both_ways); its renderbuffer
    // refusal is not exercised here, since that diagnostic is said once
    // per process and what_webgl_2_cannot_alias_is_invalid_operation_said_once
    // counts it.
    egl_image_target(&mut g, GL_TEXTURE_2D, half_image, false);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let level = state(&mut g, |s| s.bound_texture(GL_TEXTURE_2D).level(0, 0)).unwrap().unwrap();
    assert_eq!((level.format, level.type_), (GL_RGB, GL_HALF_FLOAT_OES));
}

// ---- Feedback by storage, not by name (slice 7 Task 1 review M1) ----

/// A current program sampling `sampler` (`sampler2D` or
/// `samplerExternalOES`) `s` on unit 0, with a client-array triangle.
fn sampling_program(g: &mut Gl, sampler: &str) {
    use core::ffi::c_char;
    use std::ffi::CString;
    let vs = "attribute vec4 a_pos; void main() { gl_Position = a_pos; }";
    let fs = std::format!(
        "#extension GL_OES_EGL_image_external : enable\nprecision mediump float; uniform {sampler} s;\n\
         void main() {{ gl_FragColor = texture2D(s, vec2(0.5)); }}"
    );
    let shader = |g: &mut Gl, kind, text: &str| {
        let s = create_shader(g, kind);
        let text = CString::new(text).unwrap();
        let ptr: *const c_char = text.as_ptr();
        unsafe { shader_source(g, s, 1, &ptr, core::ptr::null()) };
        compile_shader(g, s);
        s
    };
    let (v, f) = (shader(g, GL_VERTEX_SHADER, vs), shader(g, GL_FRAGMENT_SHADER, &fs));
    let p = create_program(g);
    attach_shader(g, p, v);
    attach_shader(g, p, f);
    link_program(g, p);
    assert_eq!(get_program(g, p, GL_LINK_STATUS), Some(1));
    use_program(g, p);
    static VERTICES: [f32; 12] = [0.0; 12];
    state(g, |s| {
        s.vertex_attrib_pointer(0, 4, GL_FLOAT, false, 0, VERTICES.as_ptr() as usize);
        s.enable_vertex_attrib_array(0, true);
    })
    .unwrap();
}

/// A framebuffer object, bound.
fn framebuffer(g: &mut Gl) -> GLuint {
    let mut fbo = 0;
    unsafe { gen_framebuffers(g, 1, &mut fbo) };
    state(g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fbo)).unwrap();
    fbo
}

/// Draws once: whether a draw record reached the stream, and the
/// diagnostics said.
fn draws(g: &mut Gl) -> (bool, Vec<String>) {
    diags();
    let from = g.dev.log().len();
    draw::draw_arrays(g, 4, 0, 3);
    assert_eq!(get_error(g), GL_NO_ERROR, "a feedback loop is no GL error (it is skipped)");
    flush(g);
    let drew = g.dev.log()[from..].iter().any(|c| match c {
        crate::kgpu::Call::Submit { commands, .. } => commands.iter().any(|c| matches!(c, Command::Draw { .. })),
        _ => false,
    });
    (drew, diags())
}

#[test]
fn feedback_through_a_gl_image_sibling_is_caught() {
    // Texture T is the bound framebuffer's color image; an EGLImage of T
    // makes a sibling S, which the draw samples. S and T are different
    // names over the one WebGL texture, which WebGL 2 refuses as a
    // feedback loop and the executor would report as a context loss. The
    // driver skips the draw, as it does when T itself is sampled.
    for (target, sampler) in [(GL_TEXTURE_EXTERNAL_OES, "samplerExternalOES"), (GL_TEXTURE_2D, "sampler2D")] {
        let (mut g, _) = Gl::current_pbuffer(4, 4);
        let (ctx, _) = current(&mut g);
        let t = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
        let image = create(&mut g, ctx, EGL_GL_TEXTURE_2D, t, &[]);
        assert_ne!(image, NO_HANDLE);
        let mut s = 0;
        unsafe { gen_textures(&mut g, 1, &mut s) };
        state(&mut g, |st| st.bind_texture(target, s)).unwrap();
        egl_image_target(&mut g, target, image, false);
        tex_parameter_i(&mut g, target, GL_TEXTURE_MIN_FILTER, GL_LINEAR as GLint);
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        sampling_program(&mut g, sampler);
        // Drawn to the pbuffer, S samples freely.
        assert_eq!(draws(&mut g), (true, vec![]), "{sampler}: no framebuffer object");
        framebuffer(&mut g);
        framebuffer_texture_2d(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t, 0);
        assert_eq!(check_framebuffer_status(&mut g, GL_FRAMEBUFFER), GL_FRAMEBUFFER_COMPLETE);
        let (drew, said) = draws(&mut g);
        assert!(!drew, "{sampler}: S's storage is the color image drawn to");
        assert_eq!(said.len(), 1, "{sampler}: {said:?}");
        assert!(said[0].contains("feedback loop"), "{said:?}");
        // T's source relation ends when T is re-specified (orphaned): S
        // keeps the image's storage and T gets its own, so S samples
        // freely again.
        unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 4, 4, 0, GL_RGBA, GL_UNSIGNED_BYTE, core::ptr::null()) };
        state(&mut g, |st| st.bind_texture(GL_TEXTURE_2D, 0)).unwrap();
        assert!(draws(&mut g).0, "{sampler}: after T is orphaned");
    }
}

#[test]
fn feedback_through_a_dma_buf_is_caught() {
    // A renderbuffer sibling of a dma-buf's BO is the color image drawn
    // to; a texture sibling of the same BO is sampled. Both are the BO's
    // one storage in the executor.
    for (target, sampler) in [(GL_TEXTURE_EXTERNAL_OES, "samplerExternalOES"), (GL_TEXTURE_2D, "sampler2D")] {
        let (mut g, _) = Gl::current_pbuffer(4, 4);
        let fd = g.dev.add_dmabuf(7, false, false);
        let image = super::image_tests::create(&mut g, fd, 0x3432_5241);
        let mut rb = 0;
        unsafe { gen_renderbuffers(&mut g, 1, &mut rb) };
        state(&mut g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, rb)).unwrap();
        egl_image_target(&mut g, GL_RENDERBUFFER, image, true);
        let mut s = 0;
        unsafe { gen_textures(&mut g, 1, &mut s) };
        state(&mut g, |st| st.bind_texture(target, s)).unwrap();
        egl_image_target(&mut g, target, image, false);
        tex_parameter_i(&mut g, target, GL_TEXTURE_MIN_FILTER, GL_LINEAR as GLint);
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        sampling_program(&mut g, sampler);
        framebuffer(&mut g);
        framebuffer_renderbuffer(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
        assert_eq!(check_framebuffer_status(&mut g, GL_FRAMEBUFFER), GL_FRAMEBUFFER_COMPLETE);
        let (drew, said) = draws(&mut g);
        assert!(!drew, "{sampler}: the sampled BO is the color image drawn to");
        assert!(said.iter().any(|d| d.contains("feedback loop")), "{said:?}");
        // Another BO's sibling drawn to: no loop.
        let other = g.dev.add_dmabuf(8, false, false);
        let other = super::image_tests::create(&mut g, other, 0x3432_5241);
        egl_image_target(&mut g, GL_RENDERBUFFER, other, true);
        framebuffer_renderbuffer(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
        assert!(draws(&mut g).0, "{sampler}: another BO");
    }
}

#[test]
fn es3_sized_images_share_as_the_pair_webgl_2_stores() {
    // A sized image WebGL 2 stores as a GLES 2.0 pair makes an image of
    // that pair; a texture holding a sized image with none makes no image
    // (EGL_BAD_MATCH, one diagnostic), and while a texture is a source it
    // takes no such image.
    let sized = |g: &mut Gl, level, internalformat: GLenum, format, type_, size| unsafe {
        tex_image_2d(g, GL_TEXTURE_2D, level, internalformat as GLint, size, size, 0, format, type_, core::ptr::null())
    };
    let (mut g, _) = Gl::current_es3(4, 4);
    let (ctx, kgpu) = current(&mut g);
    let rgba4 = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
    sized(&mut g, 0, kgpu_stream::tex::RGBA4, GL_RGBA, GL_UNSIGNED_BYTE, 64);
    assert_ne!(create(&mut g, ctx, EGL_GL_TEXTURE_2D, rgba4, &[]), NO_HANDLE);
    flush(&mut g);
    let desc = ImageDesc { type_: GL_UNSIGNED_SHORT_4_4_4_4, ..RGBA_64 };
    let commands = commands_of(&g, kgpu);
    let made = |c: &Command| matches!(c, Command::ImageCreate(ImageCreate { desc: d, .. }) if *d == desc);
    assert!(commands.iter().any(made), "{commands:?}");
    // A cube map whose other face is R32F: that face would be kept.
    let float = texture(&mut g, GL_TEXTURE_CUBE_MAP, GL_LINEAR);
    unsafe {
        let (r32f, red) = (kgpu_stream::tex::R32F as GLint, kgpu_stream::tex::RED);
        tex_image_2d(&mut g, GL_TEXTURE_CUBE_MAP_POSITIVE_Y, 0, r32f, 64, 64, 0, red, GL_FLOAT, core::ptr::null())
    };
    refused(&mut g, ctx, CUBE_PX, float, &[], egl::EGL_BAD_MATCH);
    assert_eq!(diags().len(), 1);
    let source = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
    assert_ne!(create(&mut g, ctx, EGL_GL_TEXTURE_2D, source, &[]), NO_HANDLE);
    let shared = std::sync::Mutex::new(g);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
        sized(&mut g, 1, kgpu_stream::tex::R32F, kgpu_stream::tex::RED, GL_FLOAT, 32);
    }));
    assert!(r.is_err());
    assert_eq!(diags(), [String::from(
        "kandelo-gl: glTexImage2D: an EGLImage source's image of this OpenGL ES 3.0 sized format not implemented\n"
    )]);
    // Re-specifying the source's own image orphans it first, so any
    // format will do.
    let (mut g, _) = Gl::current_es3(4, 4);
    let (ctx, _) = current(&mut g);
    let source = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
    assert_ne!(create(&mut g, ctx, EGL_GL_TEXTURE_2D, source, &[]), NO_HANDLE);
    sized(&mut g, 0, kgpu_stream::tex::R32F, kgpu_stream::tex::RED, GL_FLOAT, 64);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let level = state(&mut g, |s| s.bound_texture(GL_TEXTURE_2D).level(0, 0)).unwrap().unwrap();
    assert_eq!(level.internalformat, kgpu_stream::tex::R32F);
    assert!(diags().is_empty());
}

#[test]
fn compressed_images_are_not_image_sources() {
    // The executor holds an ETC2 or EAC image decoded, with no GLES 2.0
    // pair to share it by: a texture holding one makes no image
    // (EGL_BAD_MATCH, one diagnostic), and while a texture is a source
    // it takes none.
    let (mut g, _) = Gl::current_es3(4, 4);
    let (ctx, _) = current(&mut g);
    let rgb8 = es3::GL_COMPRESSED_RGB8_ETC2;
    let compressed = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
    unsafe { compressed_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, rgb8, 4, 4, 0, 8, [0u8; 8].as_ptr()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    refused(&mut g, ctx, EGL_GL_TEXTURE_2D, compressed, &[], egl::EGL_BAD_MATCH);
    assert_eq!(diags().len(), 1);
    let source = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
    assert_ne!(create(&mut g, ctx, EGL_GL_TEXTURE_2D, source, &[]), NO_HANDLE);
    let shared = std::sync::Mutex::new(g);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
        unsafe { compressed_tex_image_2d(&mut *g, GL_TEXTURE_2D, 1, rgb8, 4, 4, 0, 8, [0u8; 8].as_ptr()) };
    }));
    assert!(r.is_err());
    assert_eq!(diags(), [String::from(
        "kandelo-gl: glCompressedTexImage2D: an EGLImage source's image of a compressed format not implemented\n"
    )]);
    // Re-specifying the source's own image orphans it first.
    let (mut g, _) = Gl::current_es3(4, 4);
    let (ctx, _) = current(&mut g);
    let source = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
    assert_ne!(create(&mut g, ctx, EGL_GL_TEXTURE_2D, source, &[]), NO_HANDLE);
    unsafe { compressed_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, rgb8, 4, 4, 0, 8, [0u8; 8].as_ptr()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let level = state(&mut g, |s| s.bound_texture(GL_TEXTURE_2D).level(0, 0)).unwrap().unwrap();
    assert_eq!(level.internalformat, rgb8);
    assert!(diags().is_empty());
}

#[test]
fn volume_textures_are_not_image_sources() {
    // EGL_KHR_gl_texture_3D_image is not offered, so EGL_GL_TEXTURE_3D
    // is not a target (EGL 1.5 §3.9.1: EGL_BAD_PARAMETER), and a 3D or
    // array texture named as a 2D one is the wrong kind of object for
    // its target, also EGL_BAD_PARAMETER.
    const EGL_GL_TEXTURE_3D: EGLint = 0x30B2;
    let (mut g, _) = Gl::current_es3(4, 4);
    let (ctx, _) = current(&mut g);
    for target in [es3::GL_TEXTURE_3D, es3::GL_TEXTURE_2D_ARRAY] {
        let mut name = 0;
        unsafe { gen_textures(&mut g, 1, &mut name) };
        state(&mut g, |s| s.bind_texture(target, name)).unwrap();
        let null = core::ptr::null();
        unsafe { tex_image_3d(&mut g, target, 0, GL_RGBA as GLint, 4, 4, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, null) };
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        refused(&mut g, ctx, EGL_GL_TEXTURE_2D, name, &[], egl::EGL_BAD_PARAMETER);
        refused(&mut g, ctx, EGL_GL_TEXTURE_3D, name, &[], egl::EGL_BAD_PARAMETER);
        let zoffset = [EGL_GL_TEXTURE_ZOFFSET as EGLAttrib, 1];
        refused(&mut g, ctx, EGL_GL_TEXTURE_3D, name, &zoffset, egl::EGL_BAD_PARAMETER);
    }
    assert!(diags().is_empty(), "{:?}", diags());
}

#[test]
fn level_ranges_and_immutable_storage_meet_images() {
    // An image's source and siblings share one WebGL texture, whose base
    // and maximum level would be every holder's, and a sibling samples
    // through a sampler object, which has neither: a texture with a level
    // range makes no image (EGL_BAD_MATCH, one diagnostic).
    let (mut g, _) = Gl::current_es3(4, 4);
    let (ctx, _) = current(&mut g);
    let ranged = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, es3::GL_TEXTURE_MAX_LEVEL, 3);
    refused(&mut g, ctx, EGL_GL_TEXTURE_2D, ranged, &[], egl::EGL_BAD_MATCH);
    assert_eq!(diags().len(), 1);
    // ES 3.0.6 §3.8.4: an immutable texture's images are never specified
    // again, so it becomes no sibling.
    let source = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
    let image = create(&mut g, ctx, EGL_GL_TEXTURE_2D, source, &[]);
    assert_ne!(image, NO_HANDLE);
    let mut names = [0; 2];
    unsafe { gen_textures(&mut g, 2, names.as_mut_ptr()) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, names[0])).unwrap();
    tex_storage_2d(&mut g, GL_TEXTURE_2D, 1, es3::GL_RGBA8, 4, 4);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    egl_image_target(&mut g, GL_TEXTURE_2D, image, false);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // A sibling's sampler keeps its maximum level of detail at 0, so the
    // sibling samples the image's level alone: a range of its own is not
    // modeled.
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, names[1])).unwrap();
    egl_image_target(&mut g, GL_TEXTURE_2D, image, false);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
    let shared = std::sync::Mutex::new(g);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tex_parameter_f(&mut &shared, GL_TEXTURE_2D, es3::GL_TEXTURE_MAX_LOD, 2.0)
    }));
    assert!(r.is_err());
    assert_eq!(diags(), [String::from(
        "kandelo-gl: glTexParameter: GL_TEXTURE_MIN_LOD or GL_TEXTURE_MAX_LOD of a GL-object EGLImage's sibling not \
         implemented\n"
    )]);
}

#[test]
fn a_texture_with_a_level_range_becoming_a_sibling_ends_the_process() {
    // Its sampler object could hold no base or maximum level.
    let (mut g, _) = Gl::current_es3(4, 4);
    let (ctx, _) = current(&mut g);
    let source = texture(&mut g, GL_TEXTURE_2D, GL_LINEAR);
    let image = create(&mut g, ctx, EGL_GL_TEXTURE_2D, source, &[]);
    assert_ne!(image, NO_HANDLE);
    let mut name = 0;
    unsafe { gen_textures(&mut g, 1, &mut name) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, name)).unwrap();
    tex_parameter_i(&mut g, GL_TEXTURE_2D, es3::GL_TEXTURE_BASE_LEVEL, 1);
    assert!(diags().is_empty());
    let shared = std::sync::Mutex::new(g);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        egl_image_target(&mut &shared, GL_TEXTURE_2D, image, false)
    }));
    assert!(r.is_err());
    assert_eq!(diags(), [String::from(
        "kandelo-gl: glEGLImageTargetTexture2DOES: an EGLImage sibling with GL_TEXTURE_BASE_LEVEL or \
         GL_TEXTURE_MAX_LEVEL not implemented\n"
    )]);
}
