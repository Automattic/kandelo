//! The OpenGL ES 2.0 model: per-context GL state, its command stream, and
//! the GLES2 entry points this skeleton defines.
//!
//! Ownership: GL state and errors live in the EGL context that is current
//! to the calling thread (`egl::Context::gl`), so they are per context
//! (GLES 2.0.25 §2.5), and the command buffer beside it (`cmdbuf`) holds
//! the records not yet submitted. Every function here reads the calling
//! thread's current context without the lock (`egl::current`), then works
//! on it under the driver lock through `Gpu`. With no current context, or
//! a lost one, a call does nothing and returns zero, NULL or
//! `GL_NO_ERROR` (plan review focus 1 and 5).
//!
//! Only `glReadPixels`, `glFinish` and the submission throttle wait, and
//! never under the lock (plan ruling S7): they encode and submit under it,
//! release it, wait through `Gpu::wait`, and take it again to apply the
//! result. The throttle (ruling F15, `cmdbuf`) waits in whichever call's
//! flush found the context past its retention limits (`call`). Every other
//! call makes no kgpu trip, except a flush: `glFlush`, or a record that
//! would overfill the stream.
//!
//! A valid GLES 2.0 enum the model does not cover yet ends the process
//! with `kandelo-gl: <function> <enum> not implemented` (`sys`), and a
//! function the model does not implement yet ends it with `kandelo-gl:
//! <function> not implemented` (`stubs`); neither answers a made-up value.

pub mod buffer;
#[cfg(test)]
mod buffer_tests;
pub mod cmdbuf;
pub mod listing;
#[cfg(test)]
mod listing_tests;
mod entry;
pub mod draw;
#[cfg(test)]
mod draw_tests;
pub mod format;
pub mod framebuffer;
pub mod program;
#[cfg(test)]
mod program_exec_tests;
#[cfg(test)]
mod program_tests;
#[cfg(test)]
mod framebuffer_tests;
pub mod state;
pub mod stubs;
pub mod texture;
#[cfg(test)]
mod tests;
pub mod uniform;
#[cfg(test)]
mod uniform_tests;
#[cfg(test)]
mod texture_tests;
#[cfg(test)]
mod image_tests;
#[cfg(test)]
mod gl_image_tests;

pub use cmdbuf::CommandBuffer;
pub use entry::*;
pub use state::State;
pub use stubs::*;
pub use buffer::{
    buffer_data, buffer_sub_data, delete_buffers, gen_buffers, get_buffer_parameter,
    is_buffer,
};
pub use framebuffer::{
    check_framebuffer_status, delete_framebuffers, delete_renderbuffers, framebuffer_renderbuffer,
    framebuffer_texture_2d, gen_framebuffers, gen_renderbuffers, get_framebuffer_attachment_parameter,
    get_renderbuffer_parameter, is_framebuffer, is_renderbuffer, renderbuffer_storage,
};
pub use program::{
    attach_shader, bind_attrib_location, compile_shader, create_program, create_shader, delete_program,
    delete_shader, detach_shader, get_active_attrib, get_active_uniform, get_attached_shaders, get_attrib_location,
    get_program, get_program_info_log, get_shader, get_shader_info_log, get_shader_source, get_uniform_location,
    is_program, is_shader, link_program, release_shader_compiler, shader_binary, shader_precision_format,
    shader_source, use_program, validate_program,
};
pub use uniform::{
    get_uniform_fv, get_uniform_iv, uniform_f, uniform_fv, uniform_i, uniform_iv, uniform_matrix_fv,
};
pub use texture::{
    compressed_tex_image_2d, compressed_tex_sub_image_2d, copy_tex_image_2d, copy_tex_sub_image_2d, delete_textures,
    gen_textures, generate_mipmap_target, get_tex_parameter, is_texture, tex_image_2d, tex_parameter_f,
    tex_parameter_i, tex_sub_image_2d,
};

use crate::egl::{self, Context, Driver};
use crate::kgpu::{Buffer, Device, KGPU_ACCESS_WRITE, KgpuDevice};
use alloc::vec::Vec;
use core::ffi::CStr;
use kgpu_stream::Command;

pub type GLenum = u32;
pub type GLbitfield = u32;
pub type GLuint = u32;
pub type GLint = i32;
pub type GLsizei = i32;
pub type GLfloat = f32;
pub type GLboolean = u8;
pub type GLubyte = u8;
/// `char`, signed on wasm32.
pub type GLchar = core::ffi::c_char;
/// `khronos_ssize_t` (`signed long int`).
pub type GLsizeiptr = isize;
/// `khronos_intptr_t` (`intptr_t`).
pub type GLintptr = isize;

pub const GL_TRUE: GLboolean = 1;
pub const GL_FALSE: GLboolean = 0;

macro_rules! gl_tokens {
    ($($name:ident = $value:expr;)*) => {
        $(pub const $name: GLenum = $value;)*
        /// Every token above with its value, checked against
        /// `libc/musl-overlay/include/GLES2/gl2.h` by the tests.
        #[cfg(test)]
        pub(crate) const HEADER_TOKENS: &[(&str, GLenum)] = &[$((stringify!($name), $value)),*];
    };
}

gl_tokens! {
    GL_NO_ERROR = 0;
    GL_INVALID_ENUM = 0x0500;
    GL_INVALID_VALUE = 0x0501;
    GL_INVALID_OPERATION = 0x0502;
    GL_OUT_OF_MEMORY = 0x0505;
    GL_INVALID_FRAMEBUFFER_OPERATION = 0x0506;
    GL_VENDOR = 0x1F00;
    GL_RENDERER = 0x1F01;
    GL_VERSION = 0x1F02;
    GL_EXTENSIONS = 0x1F03;
    // GL_EXT_robustness.
    GL_GUILTY_CONTEXT_RESET_EXT = 0x8253;
    GL_INNOCENT_CONTEXT_RESET_EXT = 0x8254;
    GL_UNKNOWN_CONTEXT_RESET_EXT = 0x8255;
    GL_CONTEXT_ROBUST_ACCESS_EXT = 0x90F3;
    GL_RESET_NOTIFICATION_STRATEGY_EXT = 0x8256;
    GL_LOSE_CONTEXT_ON_RESET_EXT = 0x8252;
    GL_NO_RESET_NOTIFICATION_EXT = 0x8261;
    GL_SHADING_LANGUAGE_VERSION = 0x8B8C;
    GL_COLOR_BUFFER_BIT = 0x00004000;
    GL_DEPTH_BUFFER_BIT = 0x00000100;
    GL_STENCIL_BUFFER_BIT = 0x00000400;
    GL_ALPHA = 0x1906;
    GL_RGB = 0x1907;
    GL_RGBA = 0x1908;
    GL_LUMINANCE = 0x1909;
    GL_LUMINANCE_ALPHA = 0x190A;
    GL_UNSIGNED_BYTE = 0x1401;
    GL_UNSIGNED_SHORT_4_4_4_4 = 0x8033;
    GL_UNSIGNED_SHORT_5_5_5_1 = 0x8034;
    GL_UNSIGNED_SHORT_5_6_5 = 0x8363;
    // GL_OES_texture_half_float and GL_EXT_color_buffer_half_float.
    GL_HALF_FLOAT_OES = 0x8D61;
    GL_RGBA16F_EXT = 0x881A;
    GL_RGB16F_EXT = 0x881B;
    // GL_EXT_texture_rg, and its two half-float renderbuffers with
    // GL_EXT_color_buffer_half_float.
    GL_RED_EXT = 0x1903;
    GL_RG_EXT = 0x8227;
    GL_R8_EXT = 0x8229;
    GL_RG8_EXT = 0x822B;
    GL_R16F_EXT = 0x822D;
    GL_RG16F_EXT = 0x822F;
    GL_FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT = 0x8211;
    GL_UNSIGNED_NORMALIZED_EXT = 0x8C17;
    GL_VIEWPORT = 0x0BA2;
    GL_COLOR_CLEAR_VALUE = 0x0C22;
    GL_MAX_VIEWPORT_DIMS = 0x0D3A;
    GL_RED_BITS = 0x0D52;
    GL_GREEN_BITS = 0x0D53;
    GL_BLUE_BITS = 0x0D54;
    GL_ALPHA_BITS = 0x0D55;
    GL_DEPTH_BITS = 0x0D56;
    GL_STENCIL_BITS = 0x0D57;
    GL_IMPLEMENTATION_COLOR_READ_FORMAT = 0x8B9B;
    GL_IMPLEMENTATION_COLOR_READ_TYPE = 0x8B9A;
    GL_ARRAY_BUFFER_BINDING = 0x8894;
    GL_ELEMENT_ARRAY_BUFFER_BINDING = 0x8895;
    GL_DEPTH_RANGE = 0x0B70;
    GL_LINE_WIDTH = 0x0B21;
    GL_CULL_FACE = 0x0B44;
    GL_CULL_FACE_MODE = 0x0B45;
    GL_FRONT_FACE = 0x0B46;
    GL_POLYGON_OFFSET_FACTOR = 0x8038;
    GL_POLYGON_OFFSET_UNITS = 0x2A00;
    GL_POLYGON_OFFSET_FILL = 0x8037;
    GL_SAMPLE_ALPHA_TO_COVERAGE = 0x809E;
    GL_SAMPLE_COVERAGE = 0x80A0;
    GL_SAMPLE_COVERAGE_VALUE = 0x80AA;
    GL_SAMPLE_COVERAGE_INVERT = 0x80AB;
    GL_TEXTURE_BINDING_2D = 0x8069;
    GL_TEXTURE_BINDING_CUBE_MAP = 0x8514;
    GL_ACTIVE_TEXTURE = 0x84E0;
    GL_SCISSOR_TEST = 0x0C11;
    GL_SCISSOR_BOX = 0x0C10;
    GL_STENCIL_TEST = 0x0B90;
    GL_STENCIL_FUNC = 0x0B92;
    GL_STENCIL_VALUE_MASK = 0x0B93;
    GL_STENCIL_REF = 0x0B97;
    GL_STENCIL_FAIL = 0x0B94;
    GL_STENCIL_PASS_DEPTH_FAIL = 0x0B95;
    GL_STENCIL_PASS_DEPTH_PASS = 0x0B96;
    GL_STENCIL_BACK_FUNC = 0x8800;
    GL_STENCIL_BACK_VALUE_MASK = 0x8CA4;
    GL_STENCIL_BACK_REF = 0x8CA3;
    GL_STENCIL_BACK_FAIL = 0x8801;
    GL_STENCIL_BACK_PASS_DEPTH_FAIL = 0x8802;
    GL_STENCIL_BACK_PASS_DEPTH_PASS = 0x8803;
    GL_DEPTH_TEST = 0x0B71;
    GL_DEPTH_FUNC = 0x0B74;
    GL_BLEND = 0x0BE2;
    GL_BLEND_SRC_RGB = 0x80C9;
    GL_BLEND_SRC_ALPHA = 0x80CB;
    GL_BLEND_DST_RGB = 0x80C8;
    GL_BLEND_DST_ALPHA = 0x80CA;
    GL_BLEND_EQUATION_RGB = 0x8009;
    GL_BLEND_EQUATION_ALPHA = 0x883D;
    GL_BLEND_COLOR = 0x8005;
    GL_DITHER = 0x0BD0;
    GL_COLOR_WRITEMASK = 0x0C23;
    GL_DEPTH_WRITEMASK = 0x0B72;
    GL_STENCIL_WRITEMASK = 0x0B98;
    GL_STENCIL_BACK_WRITEMASK = 0x8CA5;
    GL_DEPTH_CLEAR_VALUE = 0x0B73;
    GL_STENCIL_CLEAR_VALUE = 0x0B91;
    GL_UNPACK_ALIGNMENT = 0x0CF5;
    GL_PACK_ALIGNMENT = 0x0D05;
    // GL_EXT_unpack_subimage.
    GL_UNPACK_ROW_LENGTH_EXT = 0x0CF2;
    GL_UNPACK_SKIP_ROWS_EXT = 0x0CF3;
    GL_UNPACK_SKIP_PIXELS_EXT = 0x0CF4;
    // GL_EXT_texture_format_BGRA8888 and GL_EXT_read_format_bgra.
    GL_BGRA_EXT = 0x80E1;
    GL_BGRA8_EXT = 0x93A1;
    GL_UNSIGNED_SHORT_4_4_4_4_REV_EXT = 0x8365;
    GL_UNSIGNED_SHORT_1_5_5_5_REV_EXT = 0x8366;
    // GL_KHR_robustness (its other tokens equal GL_EXT_robustness's).
    GL_CONTEXT_LOST_KHR = 0x0507;
    // GL_OES_EGL_image_external.
    GL_TEXTURE_EXTERNAL_OES = 0x8D65;
    GL_SAMPLER_EXTERNAL_OES = 0x8D66;
    GL_TEXTURE_BINDING_EXTERNAL_OES = 0x8D67;
    GL_REQUIRED_TEXTURE_IMAGE_UNITS_OES = 0x8D68;
    GL_CURRENT_PROGRAM = 0x8B8D;
    GL_GENERATE_MIPMAP_HINT = 0x8192;
    // GL_OES_standard_derivatives.
    GL_FRAGMENT_SHADER_DERIVATIVE_HINT_OES = 0x8B8B;
    GL_SUBPIXEL_BITS = 0x0D50;
    GL_MAX_TEXTURE_SIZE = 0x0D33;
    GL_MAX_CUBE_MAP_TEXTURE_SIZE = 0x851C;
    GL_ALIASED_POINT_SIZE_RANGE = 0x846D;
    GL_ALIASED_LINE_WIDTH_RANGE = 0x846E;
    GL_SAMPLE_BUFFERS = 0x80A8;
    GL_SAMPLES = 0x80A9;
    GL_COMPRESSED_TEXTURE_FORMATS = 0x86A3;
    GL_NUM_COMPRESSED_TEXTURE_FORMATS = 0x86A2;
    GL_SHADER_BINARY_FORMATS = 0x8DF8;
    GL_NUM_SHADER_BINARY_FORMATS = 0x8DF9;
    GL_SHADER_COMPILER = 0x8DFA;
    GL_MAX_VERTEX_ATTRIBS = 0x8869;
    GL_MAX_VERTEX_UNIFORM_VECTORS = 0x8DFB;
    GL_MAX_VARYING_VECTORS = 0x8DFC;
    GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS = 0x8B4D;
    GL_MAX_VERTEX_TEXTURE_IMAGE_UNITS = 0x8B4C;
    GL_MAX_TEXTURE_IMAGE_UNITS = 0x8872;
    GL_MAX_FRAGMENT_UNIFORM_VECTORS = 0x8DFD;
    GL_MAX_RENDERBUFFER_SIZE = 0x84E8;
    GL_RENDERBUFFER_BINDING = 0x8CA7;
    GL_FRAMEBUFFER_BINDING = 0x8CA6;
    GL_ZERO = 0;
    GL_ONE = 1;
    GL_SRC_COLOR = 0x0300;
    GL_ONE_MINUS_SRC_COLOR = 0x0301;
    GL_SRC_ALPHA = 0x0302;
    GL_ONE_MINUS_SRC_ALPHA = 0x0303;
    GL_DST_ALPHA = 0x0304;
    GL_ONE_MINUS_DST_ALPHA = 0x0305;
    GL_DST_COLOR = 0x0306;
    GL_ONE_MINUS_DST_COLOR = 0x0307;
    GL_SRC_ALPHA_SATURATE = 0x0308;
    GL_CONSTANT_COLOR = 0x8001;
    GL_ONE_MINUS_CONSTANT_COLOR = 0x8002;
    GL_CONSTANT_ALPHA = 0x8003;
    GL_ONE_MINUS_CONSTANT_ALPHA = 0x8004;
    GL_FUNC_ADD = 0x8006;
    GL_BLEND_EQUATION = 0x8009;
    GL_FUNC_SUBTRACT = 0x800A;
    GL_FUNC_REVERSE_SUBTRACT = 0x800B;
    GL_ARRAY_BUFFER = 0x8892;
    GL_ELEMENT_ARRAY_BUFFER = 0x8893;
    GL_STREAM_DRAW = 0x88E0;
    GL_STATIC_DRAW = 0x88E4;
    GL_DYNAMIC_DRAW = 0x88E8;
    GL_BUFFER_SIZE = 0x8764;
    GL_BUFFER_USAGE = 0x8765;
    GL_FRONT = 0x0404;
    GL_BACK = 0x0405;
    GL_FRONT_AND_BACK = 0x0408;
    GL_TEXTURE_2D = 0x0DE1;
    GL_TEXTURE_CUBE_MAP = 0x8513;
    GL_TEXTURE0 = 0x84C0;
    GL_CW = 0x0900;
    GL_CCW = 0x0901;
    GL_DONT_CARE = 0x1100;
    GL_FASTEST = 0x1101;
    GL_NICEST = 0x1102;
    GL_BYTE = 0x1400;
    GL_SHORT = 0x1402;
    GL_UNSIGNED_SHORT = 0x1403;
    GL_UNSIGNED_INT = 0x1405;
    GL_FLOAT = 0x1406;
    GL_FIXED = 0x140C;
    GL_NEVER = 0x0200;
    GL_LESS = 0x0201;
    GL_EQUAL = 0x0202;
    GL_LEQUAL = 0x0203;
    GL_GREATER = 0x0204;
    GL_NOTEQUAL = 0x0205;
    GL_GEQUAL = 0x0206;
    GL_ALWAYS = 0x0207;
    GL_KEEP = 0x1E00;
    GL_REPLACE = 0x1E01;
    GL_INCR = 0x1E02;
    GL_DECR = 0x1E03;
    GL_INVERT = 0x150A;
    GL_INCR_WRAP = 0x8507;
    GL_DECR_WRAP = 0x8508;
    GL_VERTEX_ATTRIB_ARRAY_ENABLED = 0x8622;
    GL_VERTEX_ATTRIB_ARRAY_SIZE = 0x8623;
    GL_VERTEX_ATTRIB_ARRAY_STRIDE = 0x8624;
    GL_VERTEX_ATTRIB_ARRAY_TYPE = 0x8625;
    GL_CURRENT_VERTEX_ATTRIB = 0x8626;
    GL_VERTEX_ATTRIB_ARRAY_NORMALIZED = 0x886A;
    GL_VERTEX_ATTRIB_ARRAY_POINTER = 0x8645;
    GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING = 0x889F;
    GL_FRAMEBUFFER = 0x8D40;
    GL_RENDERBUFFER = 0x8D41;
    GL_TEXTURE_CUBE_MAP_POSITIVE_X = 0x8515;
    GL_TEXTURE_CUBE_MAP_NEGATIVE_X = 0x8516;
    GL_TEXTURE_CUBE_MAP_POSITIVE_Y = 0x8517;
    GL_TEXTURE_CUBE_MAP_NEGATIVE_Y = 0x8518;
    GL_TEXTURE_CUBE_MAP_POSITIVE_Z = 0x8519;
    GL_TEXTURE_CUBE_MAP_NEGATIVE_Z = 0x851A;
    GL_TEXTURE_MAG_FILTER = 0x2800;
    GL_TEXTURE_MIN_FILTER = 0x2801;
    GL_TEXTURE_WRAP_S = 0x2802;
    GL_TEXTURE_WRAP_T = 0x2803;
    GL_NEAREST = 0x2600;
    GL_LINEAR = 0x2601;
    GL_NEAREST_MIPMAP_NEAREST = 0x2700;
    GL_LINEAR_MIPMAP_NEAREST = 0x2701;
    GL_NEAREST_MIPMAP_LINEAR = 0x2702;
    GL_LINEAR_MIPMAP_LINEAR = 0x2703;
    GL_REPEAT = 0x2901;
    GL_CLAMP_TO_EDGE = 0x812F;
    GL_MIRRORED_REPEAT = 0x8370;
    GL_NONE = 0;
    GL_TEXTURE = 0x1702;
    GL_RGBA4 = 0x8056;
    // GL_OES_rgb8_rgba8.
    GL_RGB8_OES = 0x8051;
    GL_RGBA8_OES = 0x8058;
    GL_RGB5_A1 = 0x8057;
    GL_RGB565 = 0x8D62;
    GL_DEPTH_COMPONENT16 = 0x81A5;
    GL_STENCIL_INDEX8 = 0x8D48;
    GL_RENDERBUFFER_WIDTH = 0x8D42;
    GL_RENDERBUFFER_HEIGHT = 0x8D43;
    GL_RENDERBUFFER_INTERNAL_FORMAT = 0x8D44;
    GL_RENDERBUFFER_RED_SIZE = 0x8D50;
    GL_RENDERBUFFER_GREEN_SIZE = 0x8D51;
    GL_RENDERBUFFER_BLUE_SIZE = 0x8D52;
    GL_RENDERBUFFER_ALPHA_SIZE = 0x8D53;
    GL_RENDERBUFFER_DEPTH_SIZE = 0x8D54;
    GL_RENDERBUFFER_STENCIL_SIZE = 0x8D55;
    GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE = 0x8CD0;
    GL_FRAMEBUFFER_ATTACHMENT_OBJECT_NAME = 0x8CD1;
    GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL = 0x8CD2;
    GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE = 0x8CD3;
    GL_COLOR_ATTACHMENT0 = 0x8CE0;
    GL_DEPTH_ATTACHMENT = 0x8D00;
    GL_STENCIL_ATTACHMENT = 0x8D20;
    GL_FRAMEBUFFER_COMPLETE = 0x8CD5;
    GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT = 0x8CD6;
    GL_FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT = 0x8CD7;
    GL_FRAMEBUFFER_INCOMPLETE_DIMENSIONS = 0x8CD9;
    GL_FRAMEBUFFER_UNSUPPORTED = 0x8CDD;
    // Shaders and programs (§2.10, §6.1.8).
    GL_FRAGMENT_SHADER = 0x8B30;
    GL_VERTEX_SHADER = 0x8B31;
    GL_SHADER_TYPE = 0x8B4F;
    GL_DELETE_STATUS = 0x8B80;
    GL_COMPILE_STATUS = 0x8B81;
    GL_LINK_STATUS = 0x8B82;
    GL_VALIDATE_STATUS = 0x8B83;
    GL_INFO_LOG_LENGTH = 0x8B84;
    GL_ATTACHED_SHADERS = 0x8B85;
    GL_ACTIVE_UNIFORMS = 0x8B86;
    GL_ACTIVE_UNIFORM_MAX_LENGTH = 0x8B87;
    GL_SHADER_SOURCE_LENGTH = 0x8B88;
    GL_ACTIVE_ATTRIBUTES = 0x8B89;
    GL_ACTIVE_ATTRIBUTE_MAX_LENGTH = 0x8B8A;
    GL_LOW_FLOAT = 0x8DF0;
    GL_MEDIUM_FLOAT = 0x8DF1;
    GL_HIGH_FLOAT = 0x8DF2;
    GL_LOW_INT = 0x8DF3;
    GL_MEDIUM_INT = 0x8DF4;
    GL_HIGH_INT = 0x8DF5;
    GL_INT = 0x1404;
    GL_FLOAT_VEC2 = 0x8B50;
    GL_FLOAT_VEC3 = 0x8B51;
    GL_FLOAT_VEC4 = 0x8B52;
    GL_INT_VEC2 = 0x8B53;
    GL_INT_VEC3 = 0x8B54;
    GL_INT_VEC4 = 0x8B55;
    GL_BOOL = 0x8B56;
    GL_BOOL_VEC2 = 0x8B57;
    GL_BOOL_VEC3 = 0x8B58;
    GL_BOOL_VEC4 = 0x8B59;
    GL_FLOAT_MAT2 = 0x8B5A;
    GL_FLOAT_MAT3 = 0x8B5B;
    GL_FLOAT_MAT4 = 0x8B5C;
    GL_SAMPLER_2D = 0x8B5E;
    GL_SAMPLER_CUBE = 0x8B60;
}

pub const VENDOR: &CStr = c"Kandelo";
pub const RENDERER: &CStr = c"kandelo-gl (WebGL 2)";
/// §6.1.5: `OpenGL ES N.M <vendor-specific information>`.
pub const VERSION: &CStr = c"OpenGL ES 2.0 kandelo-gl";
/// §6.1.5: `OpenGL ES GLSL ES N.M <vendor-specific information>`.
pub const SHADING_LANGUAGE_VERSION: &CStr = c"OpenGL ES GLSL ES 1.00";
/// §6.1.5: the extensions, separated by spaces. `GL_OES_rgb8_rgba8`
/// makes RGB8 and RGBA8 renderbuffers, and RGB and RGBA textures of
/// bytes, color-renderable: WebGL 2 renders to both, and GLES 2 programs
/// that render to textures mostly use RGBA bytes (Ruling S16).
/// `GL_OES_standard_derivatives` gives fragment shaders `dFdx`, `dFdy` and
/// `fwidth`, core in the GLSL ES 3.00 the driver emits, and its hint
/// (slice 4b F4). `GL_EXT_robustness` reports a context reset and bounds
/// reads by the caller's buffer size (ruling G6); its robust buffer access
/// is WebGL 2's own. `GL_OES_EGL_image` makes a 2D texture or a
/// renderbuffer a sibling of an EGLImage's kgpu BO (slice 5 ruling G9).
/// `GL_OES_EGL_sync` says this client API supports EGL fence syncs
/// (`EGL_KHR_fence_sync`, slice 5 Task 5): `eglCreateSync` inserts a kgpu
/// fence into the current context's stream. It adds no GL entry point.
///
/// `GL_OES_texture_half_float` adds `GL_HALF_FLOAT_OES` images of all five
/// formats, and `GL_OES_texture_half_float_linear` lets them filter
/// linearly, which WebGL 2 does for every half-float image.
/// `GL_EXT_color_buffer_half_float` makes RGBA half-float textures and
/// `GL_RGBA16F_EXT` and `GL_RGB16F_EXT` renderbuffers color-renderable,
/// with floating-point clears, blending and reads (Rust GPU slice 6;
/// stream version 21). WebGL 2 renders to them with
/// `EXT_color_buffer_float`, which the executor requires of every renderer
/// (`kgpu_stream::REQUIRED_EXTENSIONS`). It cannot render to RGB16F, so a
/// framebuffer with a `GL_RGB16F_EXT` renderbuffer is
/// `GL_FRAMEBUFFER_UNSUPPORTED`, which §4.4.5 allows for any combination;
/// an RGB half-float texture is renderable at no attachment point (the
/// extension names only RGBA ones).
///
/// `GL_EXT_texture_rg` (Rust GPU slice 6 Task 4, stream version 22) adds
/// `GL_RED_EXT` and `GL_RG_EXT` images of bytes, and of half floats, and
/// the `GL_R8_EXT` and `GL_RG8_EXT` renderbuffers, all color-renderable;
/// with `GL_EXT_color_buffer_half_float` it adds the `GL_R16F_EXT` and
/// `GL_RG16F_EXT` renderbuffers too. WebGL 2 has each as a sized format
/// (`kgpu_stream::tex::internal_format`).
///
/// Rust GPU slice 7 Task 1 adds what wlroots' GLES2 renderer requires or
/// uses (ruling J3), each lowered in the driver, so no stream op changes:
///
/// - `GL_EXT_texture_format_BGRA8888`: `GL_BGRA_EXT` (and, revision 1.4,
///   `GL_BGRA8_EXT`) images of bytes, color-renderable as revision 1.3
///   makes them on ES 2.0, and `GL_BGRA_EXT`/`GL_BGRA8_EXT`
///   renderbuffers. WebGL 2 has no BGRA, so each is RGBA8 in the executor
///   and an upload's texels are swizzled in its staging copy
///   (`format::repack`). Model queries keep BGRA; reads and copies see the
///   RGBA8 storage.
/// - `GL_EXT_unpack_subimage`: `GL_UNPACK_ROW_LENGTH_EXT`,
///   `GL_UNPACK_SKIP_ROWS_EXT` and `GL_UNPACK_SKIP_PIXELS_EXT`, model
///   state applied in the same staging copy: the stream carries tight
///   rows.
/// - `GL_EXT_read_format_bgra`: `glReadPixels` of BGRA bytes and the two
///   reversed packed types, converted after the readback from the RGBA8
///   the executor reads.
/// - `GL_KHR_robustness` beside `GL_EXT_robustness` (Open decision 2):
///   the KHR-suffixed entry points, and `GL_CONTEXT_LOST_KHR` after a
///   loss of a context created with `EGL_LOSE_CONTEXT_ON_RESET`. wlroots
///   learns of a GPU reset only through `glGetGraphicsResetStatusKHR`,
///   which it loads once the strategy query answers
///   `GL_LOSE_CONTEXT_ON_RESET` (0x8252, EXT's value too).
///   `glGetnUniformuivKHR` is not defined: the extension removes it
///   without ES 3.0.
/// - `GL_OES_EGL_image_external`: the `GL_TEXTURE_EXTERNAL_OES` target
///   and GLSL's `samplerExternalOES`. WebGL 2 has no external textures,
///   and every image this driver makes is RGBA in one plane, so an
///   external texture is a 2D texture in the executor and the shader
///   translator emits `samplerExternalOES` as `sampler2D`. wlroots loads
///   `glEGLImageTargetTexture2DOES` only when this is listed, and without
///   it imports no client dma-buf at all.
///
/// `GL_OES_texture_npot` (Rust GPU slice 7 Task 7) removes ES 2.0's
/// power-of-two rules: images above level 0, `glGenerateMipmap` and
/// mipmap filters and repeating wraps take any size. WebGL 2 samples and
/// generates every size, so nothing is lowered. LÖVE needs it: it allocates
/// a mipmapped image's levels with `glTexImage2D` even for an NPOT image,
/// which ES 2.0 alone refuses, and BYTEPATH's assets are NPOT.
pub const EXTENSIONS: &CStr = c"GL_OES_rgb8_rgba8 GL_OES_standard_derivatives GL_EXT_robustness GL_OES_EGL_image \
GL_OES_EGL_sync GL_OES_texture_half_float GL_OES_texture_half_float_linear GL_EXT_color_buffer_half_float \
GL_EXT_texture_rg GL_EXT_texture_format_BGRA8888 GL_EXT_unpack_subimage GL_EXT_read_format_bgra GL_KHR_robustness \
GL_OES_EGL_image_external GL_OES_texture_npot";

const CLEAR_BITS: GLbitfield = GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT;

/// The driver state and the device, as the GL functions reach them: under
/// the driver lock, and a wait with the lock released.
pub trait Gpu {
    type Dev: Device;
    /// Runs `f` on the driver state under the driver lock.
    fn locked<R>(&mut self, f: impl FnOnce(&mut Driver, &mut Self::Dev) -> R) -> R;
    /// Waits, without the driver lock, until `seqno` on kgpu context
    /// `kgpu` retires. It waits forever: only a loss or a defect ends it
    /// early.
    fn wait(&mut self, kgpu: u32, seqno: u64) -> Result<(), i32>;
    /// As `wait`, for at most `timeout_ns` (negative: forever), answering
    /// `-ETIME` if that passes first (`eglClientWaitSync`).
    fn wait_timeout(&mut self, kgpu: u32, seqno: u64, timeout_ns: i64) -> Result<(), i32>;
    /// Waits, without the driver lock, until the `sync_file` `fd` is
    /// readable, for at most `timeout_ns` (`Device::fd_wait`).
    fn fd_wait(&mut self, fd: i32, timeout_ns: i64) -> Result<(), i32>;
    /// Runs `f` on the device without the driver lock: native hooks that
    /// may block or call back into the program (window releases, Task 9
    /// review M4).
    fn unlocked<R>(&mut self, f: impl FnOnce(&mut Self::Dev) -> R) -> R;
}

/// The process's driver state behind the global lock, and the real device.
pub struct Global;

impl Gpu for Global {
    type Dev = KgpuDevice;
    fn locked<R>(&mut self, f: impl FnOnce(&mut Driver, &mut KgpuDevice) -> R) -> R {
        egl::with_driver_locked(f)
    }
    fn wait(&mut self, kgpu: u32, seqno: u64) -> Result<(), i32> {
        KgpuDevice.wait(kgpu, seqno, -1)
    }
    fn wait_timeout(&mut self, kgpu: u32, seqno: u64, timeout_ns: i64) -> Result<(), i32> {
        KgpuDevice.wait(kgpu, seqno, timeout_ns)
    }
    fn fd_wait(&mut self, fd: i32, timeout_ns: i64) -> Result<(), i32> {
        KgpuDevice.fd_wait(fd, timeout_ns)
    }
    fn unlocked<R>(&mut self, f: impl FnOnce(&mut KgpuDevice) -> R) -> R {
        f(&mut KgpuDevice)
    }
}

/// Runs one EGL or GL call: `f` under the driver lock, then, with the lock
/// released, the submission throttle armed on the calling thread's current
/// context, as the call found it or leaves it (ruling F15, `cmdbuf`,
/// `egl::Driver::take_throttles`): one blocking wait per throttled
/// context, after which
/// the lock is taken again to release what retired. A failed wait releases
/// nothing and reports nothing; the context's next submit or wait owns the
/// loss and its diagnostic, as a failed poll did before. Last, still
/// without the lock, the window leases the call let go of are released
/// (`egl::native::release_requested`, Task 9 review M4). A GL entry does
/// not retry a release left pending; `call_egl` does (Task 10 review M3).
pub fn call<G: Gpu, R>(g: &mut G, f: impl FnOnce(&mut Driver, &mut G::Dev) -> R) -> R {
    call_at(g, f, false)
}

/// `call` for an EGL entry, which also retries pending releases.
pub fn call_egl<G: Gpu, R>(g: &mut G, f: impl FnOnce(&mut Driver, &mut G::Dev) -> R) -> R {
    call_at(g, f, true)
}

fn call_at<G: Gpu, R>(g: &mut G, f: impl FnOnce(&mut Driver, &mut G::Dev) -> R, egl: bool) -> R {
    let (out, armed) = g.locked(|drv, dev| {
        let before = drv.current_handle();
        let out = f(drv, dev);
        (out, drv.take_throttles(before))
    });
    for (kgpu, seqno) in armed {
        if g.wait(kgpu, seqno).is_ok() {
            g.locked(|drv, _| drv.retire_throttled(kgpu, seqno));
        }
    }
    g.unlocked(|dev| egl::native::release_requested(dev, egl));
    out
}

/// Runs `f` under the lock on the calling thread's current context, if it
/// has one and it is not lost. A call that submitted also polls the
/// destroyed contexts still retiring (`egl::Driver::poll_retiring`); one
/// that did not, such as every query, makes no kgpu call for them.
fn with_context<G: Gpu, R>(g: &mut G, f: impl FnOnce(&mut Context, &mut G::Dev) -> R) -> Option<R> {
    let (_, r) = egl::current()?;
    call(g, |drv, dev| {
        let c = drv.context_mut(r)?;
        if c.is_lost() {
            // GL_KHR_robustness: the call is GL_CONTEXT_LOST_KHR.
            c.gl.context_lost();
            return None;
        }
        let before = c.cmds.submissions();
        let out = f(c, dev);
        drv.settle_siblings(dev, r);
        if let Some(call) = drv.context_mut(r).filter(|c| c.cmds.submissions() != before).map(|c| c.call) {
            drv.poll_retiring(dev, call);
        }
        Some(out)
    })
}

/// `glGetGraphicsResetStatusEXT` (EXT_robustness) and
/// `glGetGraphicsResetStatusKHR` (KHR_robustness): the reset the current
/// context was lost to, reported once. It answers from the model, with no
/// kgpu call, and works on a lost context, which every other call skips.
/// No current context answers `GL_NO_ERROR`.
pub fn graphics_reset_status(g: &mut impl Gpu) -> GLenum {
    let Some((_, r)) = egl::current() else { return GL_NO_ERROR };
    call(g, |drv, _| drv.context_mut(r).map(|c| c.gl.take_reset_status())).unwrap_or(GL_NO_ERROR)
}

/// `glGetError`. It works on a lost context too (`GL_KHR_robustness`
/// §2.3.1rob: "GetError and GetGraphicsResetStatus behave normally"), so
/// it reports `GL_CONTEXT_LOST_KHR` there, and makes no kgpu call.
pub fn get_error(g: &mut impl Gpu) -> GLenum {
    let Some((_, r)) = egl::current() else { return GL_NO_ERROR };
    call(g, |drv, _| drv.context_mut(r).map(|c| c.gl.take_error())).unwrap_or(GL_NO_ERROR)
}

/// `glGetString`.
pub fn get_string(g: &mut impl Gpu, name: GLenum) -> Option<&'static CStr> {
    with_context(g, |c, _| match name {
        GL_VENDOR => Some(VENDOR),
        GL_RENDERER => Some(RENDERER),
        GL_VERSION => Some(VERSION),
        GL_SHADING_LANGUAGE_VERSION => Some(SHADING_LANGUAGE_VERSION),
        GL_EXTENSIONS => Some(EXTENSIONS),
        _ => {
            c.gl.set_error(GL_INVALID_ENUM);
            None
        }
    })
    .flatten()
}

/// `glGetBooleanv`, `glGetIntegerv` and `glGetFloatv` before conversion:
/// the value of `pname`, or `None` after recording `GL_INVALID_ENUM`.
pub fn get(g: &mut impl Gpu, pname: GLenum) -> Option<state::Value> {
    with_context(g, |c, _| {
        let value = c.gl.query(pname);
        if value.is_none() {
            c.gl.set_error(GL_INVALID_ENUM);
        }
        value
    })
    .flatten()
}

/// Runs `f` on the calling thread's current GL state, for the calls that
/// only set or query state: they make no kgpu call (plan constraint
/// "never wait unless the GPU must answer").
pub fn state<G: Gpu, R>(g: &mut G, f: impl FnOnce(&mut State) -> R) -> Option<R> {
    with_context(g, |c, _| f(&mut c.gl))
}

/// `glVertexAttrib{1234}fv`: `n` components from `v`; the missing ones
/// are 0, 0, 1 (§2.7).
///
/// # Safety
/// `v` is NULL or readable for `n` floats.
pub unsafe fn vertex_attrib_v(g: &mut impl Gpu, index: GLuint, n: usize, v: *const GLfloat) {
    state(g, |s| {
        // GLES leaves a NULL array undefined; the driver never reads
        // through one (a Kandelo choice, as glReadPixels').
        if v.is_null() {
            return s.set_error(GL_INVALID_VALUE);
        }
        let mut value = [0.0, 0.0, 0.0, 1.0];
        for (i, slot) in value.iter_mut().enumerate().take(n) {
            // SAFETY: the caller's array holds n floats.
            *slot = unsafe { v.add(i).read_unaligned() };
        }
        s.vertex_attrib(index, value);
    });
}

/// `glViewport`.
pub fn viewport(g: &mut impl Gpu, x: GLint, y: GLint, w: GLsizei, h: GLsizei) {
    with_context(g, |c, dev| {
        c.gl.set_viewport(x, y, w, h);
        c.sync_gl(dev, "glViewport");
    });
}

/// `glClearColor`.
pub fn clear_color(g: &mut impl Gpu, r: GLfloat, gr: GLfloat, b: GLfloat, a: GLfloat) {
    with_context(g, |c, dev| {
        c.gl.set_clear_color(r, gr, b, a);
        c.sync_gl(dev, "glClearColor");
    });
}

/// `glClear` (§4.2.3).
pub fn clear(g: &mut impl Gpu, mask: GLbitfield) {
    // A Wayland window's frame is reserved first, without the driver
    // lock (slice 5 Task 10, `egl::window::reserve_present`).
    crate::egl::window::reserve_present(g);
    with_context(g, |c, dev| {
        if mask & !CLEAR_BITS != 0 {
            return c.gl.set_error(GL_INVALID_VALUE);
        }
        // §4.4.5: a surfaceless context's framebuffer is incomplete
        // (EGL_KHR_surfaceless_context), as is an incomplete framebuffer
        // object, and Clear writes to it.
        if !c.gl.framebuffer_complete() {
            return c.gl.set_error(GL_INVALID_FRAMEBUFFER_OPERATION);
        }
        // A window's frame is reserved at its first color use; with no
        // free slot the clear is skipped (slice 5 ruling G9).
        if !c.color_ready(dev) {
            return;
        }
        let target = match c.gl.sync_target() {
            Ok(target) => target,
            Err(error) => return c.gl.set_error(error),
        };
        c.sync_gl(dev, "glClear");
        if let Some(set_state) = c.gl.sync_clear_state() {
            c.push(dev, "glClear", set_state);
        }
        for command in target {
            c.push(dev, "glClear", command);
        }
        c.push(dev, "glClear", Command::Clear { mask });
    });
}

/// `glFlush`: submits what is queued, without waiting.
pub fn flush(g: &mut impl Gpu) {
    with_context(g, |c, dev| {
        let _ = c.flush(dev, "glFlush");
    });
}

/// `glFinish`: submits what is queued and waits, without the lock, for
/// the context's last submission.
pub fn finish(g: &mut impl Gpu) {
    let target = with_context(g, |c, dev| {
        c.flush(dev, "glFinish").ok()?;
        // The wait below is on this context's last submission, which
        // retires the one the throttle would wait for too: one wait, not
        // two (Task 2 review M2).
        let _ = c.cmds.take_throttle();
        Some((c.kgpu_context(), c.cmds.last_seqno()?))
    })
    .flatten();
    if let Some((kgpu, seqno)) = target {
        let result = g.wait(kgpu, seqno);
        apply_wait(g, "glFinish", seqno, result);
    }
}

/// Takes the lock again after a wait on `seqno`: a successful one releases
/// the streams of every submission it retired (`CommandBuffer::retire`); a
/// failed one loses the context with one diagnostic (`-EIO` is the
/// renderer's loss; `-ETIMEDOUT` cannot occur with an infinite timeout, so
/// it, like any other errno, is a defect).
fn apply_wait(g: &mut impl Gpu, call: &'static str, seqno: u64, result: Result<(), i32>) -> bool {
    match result {
        Ok(()) => {
            with_context(g, |c, _| {
                c.cmds.retire(seqno);
                if c.cmds.last_seqno() == Some(seqno) {
                    let submissions = c.cmds.submissions();
                    c.gl.programs().confirm_sent(submissions);
                }
            });
            true
        }
        Err(errno) => {
            with_context(g, |c, dev| c.fail(dev, call, "wait", errno));
            false
        }
    }
}

/// A `glReadPixels` submitted under the lock and waited for after it.
struct PendingRead {
    kgpu: u32,
    seqno: u64,
    /// The read covers only part of the request, needs row padding or
    /// another pixel pair: the clipped rectangle is read as RGBA8 into this
    /// staging buffer and packed into place after the wait.
    staging: Option<(Vec<u8>, Clip)>,
    /// The caller's row stride, `GL_PACK_ALIGNMENT`-aligned.
    stride: usize,
    /// The requested pair and its bytes per pixel.
    format: GLenum,
    type_: GLenum,
    bpp: usize,
    /// The target was a window surface: the staged rows are reversed.
    flipped: bool,
    /// The color buffer is floating point: the staging holds RGBA floats
    /// (16 bytes a pixel), not RGBA8 (`GL_EXT_color_buffer_half_float`).
    float: bool,
}

/// The part of a read that lies inside the surface.
#[derive(Clone, Copy)]
struct Clip {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

/// The errno of a wait on a context the renderer lost; the kernel has
/// retired the context's work by then.
const EIO: i32 = 5;

/// The largest pixel buffer a read or an upload may name: its byte length
/// must fit a kgpu buffer's `u32` length (a wasm32 buffer's) and a Rust
/// slice.
pub(crate) const MAX_READ_BYTES: u64 = if (u32::MAX as u64) < (isize::MAX as u64) { u32::MAX as u64 } else { isize::MAX as u64 };

/// `glReadPixels` (§4.3.1), from the bound framebuffer's color buffer.
/// Two pairs are accepted: RGBA/UNSIGNED_BYTE and the color buffer's own
/// (`GL_IMPLEMENTATION_COLOR_READ_FORMAT`/`TYPE`). The executor always
/// reads RGBA8 in tight rows, which WebGL 2 takes from every color buffer;
/// a read that needs another pair, row padding (`GL_PACK_ALIGNMENT`) or
/// clipping is read into a staging buffer and packed into place.
///
/// # Safety
/// `pixels` is NULL or writable for `height` rows of `width` pixels of
/// `format`/`type_`, each but the last padded to `GL_PACK_ALIGNMENT`, as
/// GLES requires of the caller.
pub unsafe fn read_pixels(
    g: &mut impl Gpu,
    x: GLint,
    y: GLint,
    width: GLsizei,
    height: GLsizei,
    format: GLenum,
    type_: GLenum,
    pixels: *mut u8,
) {
    unsafe { read_pixels_bounded(g, x, y, width, height, format, type_, None, pixels) }
}

/// `glReadnPixelsEXT` (EXT_robustness): `glReadPixels` into a buffer of
/// `buf_size` bytes. A read that needs more is `GL_INVALID_OPERATION` and
/// writes nothing.
///
/// # Safety
/// `pixels` is NULL or writable for `buf_size` bytes.
#[allow(clippy::too_many_arguments)]
pub unsafe fn readn_pixels(
    g: &mut impl Gpu,
    x: GLint,
    y: GLint,
    width: GLsizei,
    height: GLsizei,
    format: GLenum,
    type_: GLenum,
    buf_size: GLsizei,
    pixels: *mut u8,
) {
    unsafe { read_pixels_bounded(g, x, y, width, height, format, type_, Some(buf_size), pixels) }
}

#[allow(clippy::too_many_arguments)]
unsafe fn read_pixels_bounded(
    g: &mut impl Gpu,
    x: GLint,
    y: GLint,
    width: GLsizei,
    height: GLsizei,
    format: GLenum,
    type_: GLenum,
    buf_size: Option<GLsizei>,
    pixels: *mut u8,
) {
    // A Wayland window's frame is reserved first, without the driver
    // lock (slice 5 Task 10, `egl::window::reserve_present`).
    crate::egl::window::reserve_present(g);
    let pending = with_context(g, |c, dev| -> Option<PendingRead> {
        let gl = &mut c.gl;
        if width < 0 || height < 0 {
            gl.set_error(GL_INVALID_VALUE);
            return None;
        }
        // §2.5, §3.6.2: the formats and types of Tables 3.2 and 3.4 are
        // allowable enums (LUMINANCE and LUMINANCE_ALPHA included, Ruling
        // S14), and so is FLOAT (`GL_EXT_color_buffer_half_float` §4.3.1),
        // and GL_EXT_read_format_bgra's BGRA_EXT and two REV types; any
        // other is GL_INVALID_ENUM.
        if !(kgpu_stream::tex::FORMATS.contains(&format) || format == GL_BGRA_EXT)
            || !(kgpu_stream::tex::TYPES.contains(&type_) || type_ == GL_FLOAT || format::is_bgra_read_type(type_))
        {
            gl.set_error(GL_INVALID_ENUM);
            return None;
        }
        // §4.4.5: reading an incomplete framebuffer (surfaceless, or an
        // incomplete object).
        let Some((target_w, target_h)) = gl.target_size().filter(|_| gl.framebuffer_complete()) else {
            gl.set_error(GL_INVALID_FRAMEBUFFER_OPERATION);
            return None;
        };
        // A complete framebuffer object without a color buffer has nothing
        // to read: WebGL 2 refuses it, and ES 3.0 says GL_INVALID_OPERATION.
        // §4.3.1: an allowable pair other than the two is unsupported.
        let Some(color) = gl.read_color() else {
            gl.set_error(GL_INVALID_OPERATION);
            return None;
        };
        // GL_EXT_color_buffer_half_float §4.3.1: the first pair is RGBA
        // bytes for a fixed-point buffer and RGBA floats for a
        // floating-point one; the second is the buffer's own (for a
        // floating-point buffer, RGBA half floats).
        let float = color.1 == GL_HALF_FLOAT_OES;
        let first = if float { (GL_RGBA, GL_FLOAT) } else { (GL_RGBA, GL_UNSIGNED_BYTE) };
        // GL_EXT_read_format_bgra: its three pairs read any fixed-point
        // color buffer, converted here from the RGBA8 the executor reads
        // (slice 7 ruling J3). The extension names them as pairs an
        // implementation may choose; like Mesa, the driver accepts them
        // whatever it chose, since reading them never needs the GPU's
        // help and wlroots reads XRGB8888 output as BGRA bytes.
        let bgra = !float && format == GL_BGRA_EXT && (type_ == GL_UNSIGNED_BYTE || format::is_bgra_read_type(type_));
        if (format, type_) != first && (format, type_) != color && !bgra {
            gl.set_error(GL_INVALID_OPERATION);
            return None;
        }
        if width == 0 || height == 0 {
            return None;
        }
        let bpp = if type_ == GL_FLOAT {
            16
        } else if bgra {
            if type_ == GL_UNSIGNED_BYTE { 4 } else { 2 }
        } else {
            kgpu_stream::tex::bytes_per_pixel(format, type_).expect("an accepted pair") as usize
        };
        // Kandelo choices, since GLES leaves both undefined: the driver
        // never hands the kernel address 0, nor a range no wasm32 buffer
        // can have.
        let row = width as u64 * bpp as u64;
        let stride = row.next_multiple_of(gl.pack_alignment() as u64);
        let len = stride * (height as u64 - 1) + row;
        // EXT_robustness: a read past the caller's buffer writes nothing.
        if let Some(size) = buf_size
            && (size < 0 || (size as u64) < len)
        {
            gl.set_error(if size < 0 { GL_INVALID_VALUE } else { GL_INVALID_OPERATION });
            return None;
        }
        if pixels.is_null() || len > MAX_READ_BYTES {
            gl.set_error(GL_INVALID_VALUE);
            return None;
        }
        // Pixels outside the framebuffer are undefined (§4.3.1) and stay as
        // they are. For the default framebuffer the EGL size bounds the
        // read, not the storage: a 0x0 pbuffer has 1x1 storage outside the
        // surface.
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (i64::from(x) + i64::from(width)).min(i64::from(target_w)) as i32;
        let y1 = (i64::from(y) + i64::from(height)).min(i64::from(target_h)) as i32;
        if x0 >= x1 || y0 >= y1 {
            return None;
        }
        let clip = Clip { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
        let bytes = (format, type_) == (GL_RGBA, GL_UNSIGNED_BYTE) && !float;
        let src_bpp = if float { 16 } else { 4 };
        // A window surface is stored top row first (slice 5 ruling G9): its
        // rectangle is read at storage y and always staged, and the rows
        // are reversed as they are packed.
        let flipped = gl.flip_height().is_some();
        let storage_y = gl.storage_y(clip.y, clip.h);
        let (target, staging) = if bytes && !flipped && (clip.x, clip.y, clip.w, clip.h) == (x, y, width, height) && stride == row {
            (Buffer::memory(pixels as usize as u64, len as u32, KGPU_ACCESS_WRITE), None)
        } else {
            let mut staging = Vec::new();
            let staging_len = clip.w as usize * clip.h as usize * src_bpp;
            if staging.try_reserve_exact(staging_len).is_err() {
                gl.set_error(GL_OUT_OF_MEMORY);
                return None;
            }
            staging.resize(staging_len, 0);
            let target =
                Buffer::memory(staging.as_mut_ptr() as usize as u64, staging_len as u32, KGPU_ACCESS_WRITE);
            (target, Some((staging, clip)))
        };
        // A window's frame is reserved at its first color use; with no
        // free slot the read is skipped (slice 5 ruling G9).
        if !c.color_ready(dev) {
            return None;
        }
        let gl = &mut c.gl;
        // Last, since it records what it returns as sent.
        let sync = match gl.sync_target() {
            Ok(sync) => sync,
            Err(error) => {
                gl.set_error(error);
                return None;
            }
        };
        for command in sync {
            c.push(dev, "glReadPixels", command);
        }
        c.call = "glReadPixels";
        let read_type = if float { GL_FLOAT } else { GL_UNSIGNED_BYTE };
        if let Err(errno) = c.cmds.record_read_pixels(dev, (clip.x, storage_y, clip.w, clip.h), read_type, target) {
            c.fail(dev, "glReadPixels", "submit", errno);
            return None;
        }
        let seqno = c.flush(dev, "glReadPixels").ok()??;
        // The read waits for `seqno`, which retires the throttled
        // submission too (as `finish`).
        let _ = c.cmds.take_throttle();
        Some(PendingRead { kgpu: c.kgpu_context(), seqno, staging, stride: stride as usize, format, type_, bpp, flipped, float })
    })
    .flatten();
    let Some(read) = pending else { return };
    let result = g.wait(read.kgpu, read.seqno);
    let done = apply_wait(g, "glReadPixels", read.seqno, result);
    if !done {
        // After -EIO the kernel has retired the context's work. Any other
        // failure leaves the readback possibly in flight, so the GPU may
        // still write the staging buffer: it is leaked, never freed.
        if result != Err(-EIO)
            && let Some((staging, _)) = read.staging
        {
            core::mem::forget(staging);
        }
        return;
    }
    if let Some((staging, clip)) = read.staging {
        let src_bpp = if read.float { 16 } else { 4 };
        let row = clip.w as usize * src_bpp;
        for j in 0..clip.h as usize {
            // Flipped, staging row j is GL row clip.y + clip.h - 1 - j.
            let gl_row = if read.flipped { clip.h as usize - 1 - j } else { j };
            let dst_row = (clip.y - y) as usize + gl_row;
            let offset = dst_row * read.stride + (clip.x - x) as usize * read.bpp;
            // SAFETY: the caller's buffer holds height rows of `stride`
            // bytes (the last one width * bpp), and the clipped rectangle
            // lies inside the requested one.
            let dst = unsafe { core::slice::from_raw_parts_mut(pixels.add(offset), clip.w as usize * read.bpp) };
            let src = &staging[j * row..(j + 1) * row];
            if read.float {
                // Floating point is not modified (§4.3.1): RGBA floats as
                // they are, or rounded to the nearest half.
                for (px, out) in src.chunks_exact(16).zip(dst.chunks_exact_mut(read.bpp)) {
                    if read.type_ == GL_FLOAT {
                        out.copy_from_slice(px);
                    } else {
                        for (c, half) in px.chunks_exact(4).zip(out.chunks_exact_mut(2)) {
                            let v = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                            half.copy_from_slice(&kgpu_stream::tex::f32_to_half(v).to_le_bytes());
                        }
                    }
                }
                continue;
            }
            for (px, out) in src.chunks_exact(4).zip(dst.chunks_exact_mut(read.bpp)) {
                if read.format == GL_BGRA_EXT {
                    format::pack_bgra(px, read.type_, out);
                } else {
                    format::pack_rgba8(px, read.format, read.type_, out);
                }
            }
        }
    }
}
