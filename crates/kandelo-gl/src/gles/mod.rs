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
mod buffer_es3_tests;
#[cfg(test)]
mod buffer_map_tests;
#[cfg(test)]
mod buffer_tests;
pub mod cmdbuf;
#[cfg(test)]
mod compressed_texture_tests;
pub mod es3;
pub mod es3_state;
pub mod etc;
pub mod feedback;
#[cfg(test)]
mod feedback_tests;
#[cfg(test)]
mod es3_state_tests;
#[cfg(test)]
mod draw_buffers_tests;
#[cfg(test)]
mod attachment_tests;
#[cfg(test)]
mod blit_tests;
#[cfg(test)]
mod reset_tests;
#[cfg(test)]
mod es3_texture_tests;
#[cfg(test)]
mod depth_stencil_upload_tests;
#[cfg(test)]
mod sized_copy_tests;
pub mod listing;
#[cfg(test)]
mod listing_tests;
mod entry;
pub mod draw;
#[cfg(test)]
mod draw_tests;
#[cfg(test)]
mod instancing_tests;
#[cfg(test)]
mod restart_tests;
#[cfg(test)]
mod pack_buffer_tests;
pub mod format;
pub mod framebuffer;
pub mod program;
pub mod query;
#[cfg(test)]
mod query_tests;
#[cfg(test)]
mod program_exec_tests;
#[cfg(test)]
mod program_tests;
#[cfg(test)]
mod framebuffer_tests;
pub mod sampler;
#[cfg(test)]
mod sampler_tests;
pub mod state;
pub mod stubs;
pub mod sync;
#[cfg(test)]
mod sync_tests;
pub mod texture;
#[cfg(test)]
mod tests;
pub mod uniform;
pub mod uniform_block;
#[cfg(test)]
mod uniform_block_tests;
#[cfg(test)]
mod uniform_tests;
pub mod vertex_array;
#[cfg(test)]
mod vertex_array_tests;
#[cfg(test)]
mod texture_tests;
#[cfg(test)]
mod transform_feedback_tests;
#[cfg(test)]
mod image_tests;
#[cfg(test)]
mod gl_image_tests;

pub use cmdbuf::CommandBuffer;
pub use entry::*;
pub use state::State;
pub use stubs::*;
pub use buffer::{
    buffer_data, buffer_sub_data, copy_buffer_sub_data, delete_buffers, flush_mapped_buffer_range, gen_buffers,
    get_buffer_parameter, get_buffer_parameter64, get_buffer_pointer, is_buffer, map_buffer_range, unmap_buffer,
};
pub use framebuffer::{
    check_framebuffer_status, delete_framebuffers, delete_renderbuffers, framebuffer_renderbuffer,
    framebuffer_texture_2d, framebuffer_texture_layer, gen_framebuffers, gen_renderbuffers,
    get_framebuffer_attachment_parameter,
    get_internalformativ, get_renderbuffer_parameter, is_framebuffer, is_renderbuffer, renderbuffer_storage,
    renderbuffer_storage_multisample,
};
pub use program::{
    attach_shader, bind_attrib_location, compile_shader, create_program, create_shader, delete_program,
    delete_shader, detach_shader, get_active_attrib, get_active_uniform, get_attached_shaders, get_attrib_location,
    get_frag_data_location,
    get_program, get_program_info_log, get_shader, get_shader_info_log, get_shader_source, get_uniform_location,
    is_program, is_shader, link_program, release_shader_compiler, shader_binary, shader_precision_format,
    shader_source, use_program, validate_program,
};
pub use program::{get_transform_feedback_varying, transform_feedback_varyings};
pub use uniform_block::{
    get_active_uniform_block_name, get_active_uniform_blockiv, get_active_uniformsiv, get_uniform_block_index,
    get_uniform_indices, uniform_block_binding,
};
pub use uniform::{
    get_uniform_fv, get_uniform_iv, get_uniform_uiv, uniform_f, uniform_fv, uniform_i, uniform_iv, uniform_matrix_fv,
    uniform_matrix_nm_fv, uniform_ui, uniform_uiv,
};
pub use vertex_array::{
    bind_buffer, bind_vertex_array, delete_vertex_arrays, gen_vertex_arrays, get_vertex_attrib_i, is_vertex_array,
    vertex_attrib_divisor, vertex_attrib_i, vertex_attrib_i_pointer, vertex_attrib_i_v, vertex_attrib_pointer,
};
pub use texture::{
    compressed_tex_image_2d, compressed_tex_image_3d, compressed_tex_sub_image_2d, compressed_tex_sub_image_3d,
    copy_tex_image_2d, copy_tex_sub_image_2d, copy_tex_sub_image_3d, delete_textures, gen_textures,
    generate_mipmap_target, get_tex_parameter, is_texture, tex_image_2d, tex_image_3d, tex_parameter_f, tex_parameter_i,
    tex_storage_2d, tex_storage_3d, tex_sub_image_2d, tex_sub_image_3d,
};

use crate::egl::{self, Context, Driver};
use crate::kgpu::{Buffer, Device, KGPU_ACCESS_WRITE, KgpuDevice};
use alloc::vec::Vec;
use core::ffi::{CStr, c_void};
use kgpu_stream::{ClearBuffer, Command, fb};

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
/// `khronos_int64_t` and `khronos_uint64_t` (GLES 3.0).
pub type GLint64 = i64;
pub type GLuint64 = u64;
/// `struct __GLsync *` (GLES 3.0): an opaque handle the driver names.
pub type GLsync = *mut c_void;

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
/// ES 3.0.6 §6.1.6: the same forms, for an ES 3.0 context.
pub const VERSION_ES3: &CStr = c"OpenGL ES 3.0 kandelo-gl";
pub const SHADING_LANGUAGE_VERSION_ES3: &CStr = c"OpenGL ES GLSL ES 3.00";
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
/// The same extensions one by one, for `glGetStringi` (ES 3.0 §6.1.6).
/// `EXTENSIONS` is kept as one literal because a `CStr` cannot be joined at
/// compile time; `extension_list_is_the_extension_string` keeps the two
/// equal.
pub const EXTENSION_LIST: &[&CStr] = &[
    c"GL_OES_rgb8_rgba8",
    c"GL_OES_standard_derivatives",
    c"GL_EXT_robustness",
    c"GL_OES_EGL_image",
    c"GL_OES_EGL_sync",
    c"GL_OES_texture_half_float",
    c"GL_OES_texture_half_float_linear",
    c"GL_EXT_color_buffer_half_float",
    c"GL_EXT_texture_rg",
    c"GL_EXT_texture_format_BGRA8888",
    c"GL_EXT_unpack_subimage",
    c"GL_EXT_read_format_bgra",
    c"GL_KHR_robustness",
    c"GL_OES_EGL_image_external",
    c"GL_OES_texture_npot",
];
pub const EXTENSIONS: &CStr = c"GL_OES_rgb8_rgba8 GL_OES_standard_derivatives GL_EXT_robustness GL_OES_EGL_image \
GL_OES_EGL_sync GL_OES_texture_half_float GL_OES_texture_half_float_linear GL_EXT_color_buffer_half_float \
GL_EXT_texture_rg GL_EXT_texture_format_BGRA8888 GL_EXT_unpack_subimage GL_EXT_read_format_bgra GL_KHR_robustness \
GL_OES_EGL_image_external GL_OES_texture_npot";

/// An OpenGL ES 3.0 context's extensions: `EXTENSION_LIST` without
/// `GL_EXT_color_buffer_half_float`, then `GL_EXT_color_buffer_float`,
/// which is an ES 3.0 extension (it needs ES 3.0's sized float formats).
/// In ES 3.0 the half-float extension would add only RGB16F rendering to
/// what the float one gives, and WebGL 2 cannot render to RGB16F; ES 3.0
/// conformance holds a context that lists it to rendering RGB16F, so an
/// ES 3.0 context does not list it and RGB16F is renderable at no
/// attachment point there. An ES 2.0 context keeps it, for RGBA16F
/// rendering, and answers an RGB16F framebuffer
/// `GL_FRAMEBUFFER_UNSUPPORTED` (`framebuffer` module docs). The float
/// extension makes the R16F, RG16F, RGBA16F,
/// R32F, RG32F, RGBA32F and R11F_G11F_B10F formats color-renderable, as
/// textures and as renderbuffers (`framebuffer::sized_renderable`).
/// WebGL 2 renders to each with its own `EXT_color_buffer_float`, which
/// the executor requires (`kgpu_stream::REQUIRED_EXTENSIONS`). Blending
/// into a 32-bit float buffer needs `GL_EXT_float_blend`, which is not
/// exposed: such a draw's result is undefined, WebGL 2 refuses it, and
/// the driver skips it (`draw::check_draw`). `EXTENSIONS_ES3` is the
/// same list as one string.
pub const EXTENSION_LIST_ES3: &[&CStr] = &[
    c"GL_OES_rgb8_rgba8",
    c"GL_OES_standard_derivatives",
    c"GL_EXT_robustness",
    c"GL_OES_EGL_image",
    c"GL_OES_EGL_sync",
    c"GL_OES_texture_half_float",
    c"GL_OES_texture_half_float_linear",
    c"GL_EXT_texture_rg",
    c"GL_EXT_texture_format_BGRA8888",
    c"GL_EXT_unpack_subimage",
    c"GL_EXT_read_format_bgra",
    c"GL_KHR_robustness",
    c"GL_OES_EGL_image_external",
    c"GL_OES_texture_npot",
    c"GL_EXT_color_buffer_float",
];
pub const EXTENSIONS_ES3: &CStr = c"GL_OES_rgb8_rgba8 GL_OES_standard_derivatives GL_EXT_robustness GL_OES_EGL_image \
GL_OES_EGL_sync GL_OES_texture_half_float GL_OES_texture_half_float_linear \
GL_EXT_texture_rg GL_EXT_texture_format_BGRA8888 GL_EXT_unpack_subimage GL_EXT_read_format_bgra GL_KHR_robustness \
GL_OES_EGL_image_external GL_OES_texture_npot GL_EXT_color_buffer_float";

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
    call_at(g, f, false, true)
}

/// `call` for an EGL entry, which also retries pending releases.
pub fn call_egl<G: Gpu, R>(g: &mut G, f: impl FnOnce(&mut Driver, &mut G::Dev) -> R) -> R {
    call_at(g, f, true, true)
}

/// `call`, waiting on the submission throttle only if `throttle`. A call
/// that must never block (a zero-timeout `glClientWaitSync`) leaves an
/// armed throttle on its context, whose next call on this thread waits
/// for it, as a zero-timeout `eglClientWaitSync` does.
fn call_at<G: Gpu, R>(g: &mut G, f: impl FnOnce(&mut Driver, &mut G::Dev) -> R, egl: bool, throttle: bool) -> R {
    let (out, armed) = g.locked(|drv, dev| {
        let before = drv.current_handle();
        let out = f(drv, dev);
        (out, if throttle { drv.take_throttles(before) } else { Vec::new() })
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
    with_driver_context(g, true, |drv, r, dev| f(drv.context_mut(r).expect("checked live"), dev))
}

/// `with_context` for a call that also needs the driver beside its
/// context: `f` gets the driver and the reference of the live current
/// context. Without `throttle` the call never waits on the submission
/// throttle (`call_at`).
pub(crate) fn with_driver_context<G: Gpu, R>(
    g: &mut G,
    throttle: bool,
    f: impl FnOnce(&mut Driver, egl::ContextRef, &mut G::Dev) -> R,
) -> Option<R> {
    let (_, r) = egl::current()?;
    let locked = |drv: &mut Driver, dev: &mut G::Dev| {
        let c = drv.context_mut(r)?;
        if c.is_lost() {
            // GL_KHR_robustness: the call is GL_CONTEXT_LOST_KHR.
            c.gl.context_lost();
            return None;
        }
        let before = c.cmds.submissions();
        let out = f(drv, r, dev);
        let c = drv.context_mut(r).expect("a call keeps its current context");
        let unmodeled = (c.gl.take_unmodeled_enum(), c.gl.take_unmodeled_case());
        drv.settle_siblings(dev, r);
        if let Some(call) = drv.context_mut(r).filter(|c| c.cmds.submissions() != before).map(|c| c.call) {
            drv.poll_retiring(dev, call);
        }
        Some((out, unmodeled))
    };
    let (out, unmodeled) = call_at(g, locked, false, throttle)?;
    // After the lock is released, as for an unmodeled function.
    match unmodeled {
        (Some(value), _) => crate::sys::es3_enum_not_implemented(value),
        (None, Some(what)) => crate::not_implemented(&what),
        (None, None) => Some(out),
    }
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
        GL_VERSION => Some(match c.gl.api() {
            state::Api::Es2 => VERSION,
            state::Api::Es3 => VERSION_ES3,
        }),
        GL_SHADING_LANGUAGE_VERSION => Some(match c.gl.api() {
            state::Api::Es2 => SHADING_LANGUAGE_VERSION,
            state::Api::Es3 => SHADING_LANGUAGE_VERSION_ES3,
        }),
        GL_EXTENSIONS => Some(match c.gl.api() {
            state::Api::Es2 => EXTENSIONS,
            state::Api::Es3 => EXTENSIONS_ES3,
        }),
        _ => {
            c.gl.set_error(GL_INVALID_ENUM);
            None
        }
    })
    .flatten()
}

/// `glGetStringi` (ES 3.0 §6.1.6): extension `index`, the only indexed
/// string. Out of range is `GL_INVALID_VALUE`.
pub fn get_string_i(g: &mut impl Gpu, name: GLenum, index: GLuint) -> Option<&'static CStr> {
    with_context(g, |c, _| {
        if !require_es3(c) {
            return None;
        }
        if name != GL_EXTENSIONS {
            c.gl.set_error(GL_INVALID_ENUM);
            return None;
        }
        let found = EXTENSION_LIST_ES3.get(index as usize).copied();
        if found.is_none() {
            c.gl.set_error(GL_INVALID_VALUE);
        }
        found
    })
    .flatten()
}

/// Whether context `c` runs OpenGL ES 3.0. An ES 3.0 entry point called
/// on an ES 2.0 context records `GL_INVALID_OPERATION` and does nothing:
/// ES 2.0 does not define the call, and this is what an ES 2.0 program
/// observes from the libraries that serve both versions (Mesa's choice).
pub fn require_es3(c: &mut Context) -> bool {
    match c.gl.api() {
        state::Api::Es3 => true,
        state::Api::Es2 => {
            c.gl.set_error(GL_INVALID_OPERATION);
            false
        }
    }
}

/// `glGetBooleanv`, `glGetIntegerv` and `glGetFloatv` before conversion:
/// the value of `pname`, or `None` after recording `GL_INVALID_ENUM`.
pub fn get(g: &mut impl Gpu, pname: GLenum) -> Option<state::Value> {
    with_context(g, |c, _| query(&mut c.gl, pname)).flatten()
}

/// `pname`'s value, or `None` after recording the error.
fn query(gl: &mut State, pname: GLenum) -> Option<state::Value> {
    if let Some(error) = gl.query_error(pname) {
        gl.set_error(error);
        return None;
    }
    let value = gl.query(pname);
    if value.is_none() {
        gl.unknown_enum(pname);
    }
    value
}

/// `glGetInteger64v` (ES 3.0.6 §6.1.2) before conversion: `get` in an
/// ES 3.0 context; an ES 2.0 context, which has no such call, records
/// `GL_INVALID_OPERATION`.
pub fn get_es3(g: &mut impl Gpu, pname: GLenum) -> Option<state::Value> {
    with_context(g, |c, _| {
        if !require_es3(c) {
            return None;
        }
        query(&mut c.gl, pname)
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
    // lock (`egl::window::reserve_present`).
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
        // ES 3.0.6 §3.1: GL_RASTERIZER_DISCARD makes Clear do nothing.
        if c.gl.rasterizer_discard() {
            return;
        }
        // ES 3.0.6 §4.2.3: Clear leaves an integer color buffer undefined,
        // and WebGL 2 refuses a clear with one drawn. Each other drawn
        // color buffer is cleared alone (`ClearBuffer`), and the integer
        // ones keep what they hold.
        let colors = c.gl.draw_colors();
        use framebuffer::ColorClass;
        let integer = |c: &framebuffer::Color| matches!(c.class, ColorClass::Int | ColorClass::Uint);
        let split = mask & GL_COLOR_BUFFER_BIT != 0 && colors.iter().flatten().any(integer);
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
        if !split {
            c.push(dev, "glClear", Command::Clear { mask });
            return;
        }
        let value = c.gl.clear_color().map(f32::to_bits);
        for (i, color) in colors.iter().enumerate() {
            if color.is_some_and(|color| !integer(&color)) {
                let clear = color_clear(i as i32, fb::CLEAR_FLOAT, value);
                c.push(dev, "glClear", Command::ClearBuffer(clear));
            }
        }
        if mask & !GL_COLOR_BUFFER_BIT != 0 {
            c.push(dev, "glClear", Command::Clear { mask: mask & !GL_COLOR_BUFFER_BIT });
        }
    });
}

/// A `glClearBuffer*` value (ES 3.0.6 §4.2.3).
#[derive(Clone, Copy, Debug)]
pub enum ClearValue {
    Float([f32; 4]),
    Int([i32; 4]),
    Uint([u32; 4]),
    Depth(f32),
    Stencil(i32),
    DepthStencil(f32, i32),
}

/// `glClearBuffer{iv,uiv,fv,fi}` (ES 3.0.6 §4.2.3) in an ES 3.0 context:
/// one buffer of the draw framebuffer. `value` is `None` for a `buffer`
/// the call does not take (`GL_INVALID_ENUM`, before `drawbuffer` is
/// checked, as dEQP's negative API tests order them). Color draw buffer
/// `drawbuffer` is cleared under the scissor, the color mask and dither,
/// as Clear clears it; depth and stencil under their write masks.
///
/// What ES 3.0 leaves undefined and WebGL 2 refuses is not sent: a value
/// whose kind is not the color buffer's (float for fixed- and
/// floating-point buffers, ints and unsigned ints for integer ones). The
/// buffer keeps what it holds.
pub fn clear_buffer(g: &mut impl Gpu, call: &'static str, drawbuffer: GLint, value: Option<ClearValue>) {
    crate::egl::window::reserve_present(g);
    with_context(g, |c, dev| {
        if !require_es3(c) {
            return;
        }
        let Some(value) = value else { return c.gl.set_error(GL_INVALID_ENUM) };
        let color = matches!(value, ClearValue::Float(_) | ClearValue::Int(_) | ClearValue::Uint(_));
        // Color names a draw buffer; depth, stencil and depth-stencil
        // name draw buffer 0 only.
        let draws = if color { state::DRAW_BUFFERS as GLint } else { 1 };
        if !(0..draws).contains(&drawbuffer) {
            return c.gl.set_error(GL_INVALID_VALUE);
        }
        if !c.gl.framebuffer_complete() {
            return c.gl.set_error(GL_INVALID_FRAMEBUFFER_OPERATION);
        }
        // ES 3.0.6 §3.1: GL_RASTERIZER_DISCARD discards ClearBuffer too.
        if c.gl.rasterizer_discard() {
            return;
        }
        let clear = match value {
            ClearValue::Float(_) | ClearValue::Int(_) | ClearValue::Uint(_) if color => {
                use framebuffer::ColorClass;
                // GL_NONE, or a point with no image: nothing to clear.
                let Some(target) = c.gl.draw_colors()[drawbuffer as usize] else { return };
                let (kind, words) = match (value, target.class) {
                    (ClearValue::Float(v), ColorClass::Fixed | ColorClass::Float) => {
                        (fb::CLEAR_FLOAT, v.map(f32::to_bits))
                    }
                    (ClearValue::Int(v), ColorClass::Int) => (fb::CLEAR_INT, v.map(|x| x as u32)),
                    (ClearValue::Uint(v), ColorClass::Uint) => (fb::CLEAR_UINT, v),
                    _ => {
                        if c.gl.first_report(state::REPORT_CLEAR_KIND) {
                            crate::diag(format_args!(
                                "{call}: draw buffer {drawbuffer}'s color buffer holds another kind of value; \
                                 the clear, undefined in OpenGL ES 3.0, is skipped"
                            ));
                        }
                        return;
                    }
                };
                color_clear(drawbuffer, kind, words)
            }
            ClearValue::Float(_) | ClearValue::Int(_) | ClearValue::Uint(_) => unreachable!("a color value"),
            // §4.2.3: the depth value is clamped to [0, 1]; NaN is taken as
            // 0, as glClearDepthf's is (a Kandelo choice GLES leaves open).
            ClearValue::Depth(d) => depth_stencil_clear(fb::CLEAR_DEPTH, clamp_depth(d), 0),
            ClearValue::Stencil(s) => depth_stencil_clear(fb::CLEAR_STENCIL, 0.0, s),
            ClearValue::DepthStencil(d, s) => depth_stencil_clear(fb::CLEAR_DEPTH_STENCIL, clamp_depth(d), s),
        };
        if !c.color_ready(dev) {
            return;
        }
        let target = match c.gl.sync_target() {
            Ok(target) => target,
            Err(error) => return c.gl.set_error(error),
        };
        c.sync_gl(dev, call);
        if let Some(set_state) = c.gl.sync_clear_state() {
            c.push(dev, call, set_state);
        }
        for command in target {
            c.push(dev, call, command);
        }
        c.push(dev, call, Command::ClearBuffer(clear));
    });
}

/// A depth clear value in [0, 1], NaN as 0.
fn clamp_depth(d: f32) -> f32 {
    if d.is_nan() { 0.0 } else { d.clamp(0.0, 1.0) }
}

/// The `ClearBuffer` record that clears color draw buffer `drawbuffer` to
/// `value`, of kind `kind` (`fb::CLEAR_FLOAT`, `_INT` or `_UINT`).
fn color_clear(drawbuffer: i32, kind: u32, value: [u32; 4]) -> ClearBuffer {
    ClearBuffer { buffer: fb::CLEAR_COLOR, drawbuffer, kind, value, depth: 0.0, stencil: 0 }
}

/// The `ClearBuffer` record that clears `buffer` (`fb::CLEAR_DEPTH`,
/// `_STENCIL` or `_DEPTH_STENCIL`) to `depth` and `stencil`.
fn depth_stencil_clear(buffer: u32, depth: f32, stencil: i32) -> ClearBuffer {
    ClearBuffer { buffer, drawbuffer: 0, kind: fb::CLEAR_FLOAT, value: [0; 4], depth, stencil }
}

/// `glBlitFramebuffer` (ES 3.0.6 §4.3.3) in an ES 3.0 context: the read
/// framebuffer's read buffer and its depth and stencil buffers to the
/// draw framebuffer's draw buffers, depth and stencil, under the scissor
/// test. The driver decides every §4.3.3 error; the executor gets one
/// `BlitFramebuffer` naming both framebuffers, with each rectangle at
/// storage y in a window. A buffer missing on either side is ignored.
///
/// WebGL 2 refuses a blit whose read and draw buffers are one image,
/// which ES 3.0 allows with the rectangles apart and leaves undefined
/// where they overlap: the executor copies the read framebuffer into
/// scratch images first and blits that copy, so either way the blit
/// reads the image as it was before it.
pub fn blit_framebuffer(g: &mut impl Gpu, src: [GLint; 4], dst: [GLint; 4], mask: GLbitfield, filter: GLenum) {
    crate::egl::window::reserve_present(g);
    with_context(g, |c, dev| {
        if !require_es3(c) {
            return;
        }
        if let Err(error) = blit(c, dev, src, dst, mask, filter) {
            c.gl.set_error(error);
        }
    });
}

fn blit(
    c: &mut Context,
    dev: &mut impl Device,
    src: [GLint; 4],
    dst: [GLint; 4],
    mask: GLbitfield,
    filter: GLenum,
) -> Result<(), GLenum> {
    use framebuffer::{ColorClass, DEPTH_POINT, Renderable, STENCIL_POINT};
    const CALL: &str = "glBlitFramebuffer";
    if mask & !CLEAR_BITS != 0 {
        return Err(GL_INVALID_VALUE);
    }
    if filter != GL_NEAREST && filter != GL_LINEAR {
        return Err(GL_INVALID_ENUM);
    }
    if mask & (GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT) != 0 && filter == GL_LINEAR {
        return Err(GL_INVALID_OPERATION);
    }
    let gl = &c.gl;
    if !gl.read_framebuffer_complete() || !gl.framebuffer_complete() {
        return Err(GL_INVALID_FRAMEBUFFER_OPERATION);
    }
    let (read_fb, draw_fb) = (gl.read_framebuffer_binding(), gl.framebuffer_binding());
    // Each buffer `mask` names that both sides have: its bit, the buffer
    // read and the buffers written.
    let mut pairs = Vec::new();
    if mask & GL_COLOR_BUFFER_BIT != 0
        && let Some(read) = gl.blit_read_color()
    {
        let draws = gl.blit_draw_colors();
        if !draws.is_empty() {
            pairs.push((GL_COLOR_BUFFER_BIT, read, draws));
        }
    }
    for (bit, point) in [(GL_DEPTH_BUFFER_BIT, DEPTH_POINT), (GL_STENCIL_BUFFER_BIT, STENCIL_POINT)] {
        if mask & bit != 0
            && let (Some(read), Some(draw)) = (gl.blit_buffer(read_fb, point), gl.blit_buffer(draw_fb, point))
        {
            pairs.push((bit, read, alloc::vec![draw]));
        }
    }
    let color = |b: &state::BlitBuffer| match b.renderable {
        Renderable::Color(c) => Some(c),
        _ => None,
    };
    // Fixed point and floating point go together; signed and unsigned
    // integers each only with themselves.
    let group = |class| match class {
        ColorClass::Fixed | ColorClass::Float => 0,
        ColorClass::Int => 1,
        ColorClass::Uint => 2,
    };
    for (bit, read, draws) in &pairs {
        if *bit == GL_COLOR_BUFFER_BIT {
            let class = color(read).expect("a color buffer").class;
            if draws.iter().filter_map(color).any(|d| group(d.class) != group(class)) {
                return Err(GL_INVALID_OPERATION);
            }
            if filter == GL_LINEAR && group(class) != 0 {
                return Err(GL_INVALID_OPERATION);
            }
        } else if draws.iter().any(|d| d.renderable != read.renderable) {
            return Err(GL_INVALID_OPERATION);
        }
    }
    // Multisampled framebuffers: only resolving into a single-sampled
    // one of the same format, rectangle for rectangle.
    if gl.samples_of(draw_fb).unwrap_or(0) > 0 {
        return Err(GL_INVALID_OPERATION);
    }
    let resolving = gl.samples_of(read_fb).unwrap_or(0) > 0;
    if resolving {
        let format = |b: &state::BlitBuffer| match b.renderable {
            Renderable::Color(c) => Renderable::Color(framebuffer::Color { format: 0, type_: 0, es2: false, ..c }),
            r => r,
        };
        if src != dst || pairs.iter().any(|(_, read, draws)| draws.iter().any(|d| format(d) != format(read))) {
            return Err(GL_INVALID_OPERATION);
        }
    }
    let within_one_image = pairs.iter().any(|(_, read, draws)| draws.iter().any(|d| d.image.same(&read.image)));
    let mask = pairs.iter().fold(0, |m, (bit, _, _)| m | bit);
    if mask == 0 {
        return Ok(());
    }
    // A window's frame is reserved at its first color use, read or
    // written; with no free slot the blit is skipped.
    if !c.color_ready(dev) || !c.read_color_ready(dev) {
        return Ok(());
    }
    let mut commands = Vec::new();
    let read = c.gl.sync_named(read_fb, &mut commands)?;
    let draw = c.gl.sync_named(draw_fb, &mut commands)?;
    // A window is stored top row first: its rectangle's edges are at
    // storage y.
    let storage = |flip: Option<i32>, r: [i32; 4]| match flip {
        Some(h) => [r[0], h.saturating_sub(r[1]), r[2], h.saturating_sub(r[3])],
        None => r,
    };
    let src = storage(c.gl.read_flip_height(), src);
    let dst = storage(c.gl.flip_height(), dst);
    // A resolve's rectangles are the same in GL coordinates, and a window
    // is never a resolve's destination (it would be multisampled or the
    // source), so a resolve whose source or destination is a window
    // stores one rectangle the other way up. The mirror is a second step:
    // the executor resolves into single-sampled images first and flips
    // that copy.
    // Within one image the copy is the whole read framebuffer, so a
    // LINEAR blit samples beyond its rectangle's edges what it would have.
    let (w, h) = c.gl.size_of(read_fb).expect("a complete framebuffer has a size");
    let resolve = if within_one_image {
        c.gl.blit_copy(mask, w, h)
    } else if resolving && src != dst {
        // A rectangle wholly outside reads nothing either way, so at least
        // one pixel is kept.
        c.gl.blit_copy(mask, src[0].max(src[2]).clamp(1, w), src[1].max(src[3]).clamp(1, h))
    } else {
        kgpu_stream::BlitResolve::default()
    };
    let named = |bit: GLbitfield, format: GLenum| mask & bit == 0 || format != 0;
    if resolve != kgpu_stream::BlitResolve::default()
        && !(named(GL_COLOR_BUFFER_BIT, resolve.color)
            && named(GL_DEPTH_BUFFER_BIT, resolve.depth)
            && named(GL_STENCIL_BUFFER_BIT, resolve.stencil))
    {
        return Err(c.gl.not_implemented(CALL, "a blit within one image of a format no renderbuffer holds"));
    }
    // The scissor applies to a blit (§4.3.3).
    if let Some(set_state) = c.gl.sync_clear_state() {
        c.push(dev, CALL, set_state);
    }
    for command in commands {
        c.push(dev, CALL, command);
    }
    let blit = kgpu_stream::BlitFramebuffer { read, draw, src, dst, mask, filter, resolve };
    c.push(dev, CALL, Command::BlitFramebuffer(blit));
    Ok(())
}

/// `glInvalidateFramebuffer` and `glInvalidateSubFramebuffer` (ES 3.0.6
/// §4.5) in an ES 3.0 context: `rect` is the sub-rectangle, `None` for
/// the whole framebuffer. Invalidation of a complete framebuffer goes to
/// the executor, which passes it on to WebGL 2 as the hint it is; an
/// incomplete one has nothing to invalidate.
///
/// # Safety
/// `attachments` is readable for `n` values, or NULL with `n` 0.
pub unsafe fn invalidate_framebuffer(
    g: &mut impl Gpu,
    target: GLenum,
    n: GLsizei,
    attachments: *const GLenum,
    rect: Option<[GLint; 4]>,
) {
    use es3::{GL_COLOR, GL_DEPTH, GL_DRAW_FRAMEBUFFER, GL_READ_FRAMEBUFFER, GL_STENCIL};
    const CALL: &str = "glInvalidateFramebuffer";
    with_context(g, |c, dev| {
        if !require_es3(c) {
            return;
        }
        let result = (|| {
            let name = match target {
                GL_FRAMEBUFFER | GL_DRAW_FRAMEBUFFER => c.gl.framebuffer_binding(),
                GL_READ_FRAMEBUFFER => c.gl.read_framebuffer_binding(),
                _ => return Err(GL_INVALID_ENUM),
            };
            // A NULL array is undefined in ES 3.0; the driver never reads
            // through one (a Kandelo choice, as glGenFramebuffers').
            if n < 0 || (attachments.is_null() && n > 0) {
                return Err(GL_INVALID_VALUE);
            }
            // The points as `InvalidateFramebuffer` numbers them: the
            // surface's color, depth and stencil, or `fb::ATTACHMENTS`.
            let mut points = 0u32;
            for i in 0..n as usize {
                // SAFETY: the caller's array holds n values.
                let a = unsafe { attachments.add(i).read_unaligned() };
                let color = a.wrapping_sub(GL_COLOR_ATTACHMENT0);
                points |= match (name, a) {
                    (0, GL_COLOR) => 1,
                    (0, GL_DEPTH) => 2,
                    (0, GL_STENCIL) => 4,
                    (0, _) => return Err(GL_INVALID_ENUM),
                    (_, GL_DEPTH_ATTACHMENT) => 1 << framebuffer::DEPTH_POINT,
                    (_, GL_STENCIL_ATTACHMENT) => 1 << framebuffer::STENCIL_POINT,
                    (_, es3::GL_DEPTH_STENCIL_ATTACHMENT) => {
                        1 << framebuffer::DEPTH_POINT | 1 << framebuffer::STENCIL_POINT
                    }
                    // Table 4.3's names reach GL_COLOR_ATTACHMENT31.
                    _ if (color as usize) < state::COLOR_ATTACHMENTS => 1 << framebuffer::color_point(color as usize),
                    _ if color < 32 => return Err(GL_INVALID_OPERATION),
                    _ => return Err(GL_INVALID_ENUM),
                };
            }
            if rect.is_some_and(|[_, _, w, h]| w < 0 || h < 0) {
                return Err(GL_INVALID_VALUE);
            }
            if points == 0 || c.gl.framebuffer_status_of(name) != GL_FRAMEBUFFER_COMPLETE {
                return Ok(());
            }
            let (w, h) = c.gl.framebuffer_size(name).expect("a complete framebuffer has a size");
            let [x, y, w, h] = rect.unwrap_or([0, 0, w, h]);
            let flip = if name == 0 { c.gl.window_height() } else { None };
            let y = state::flip_y(flip, y, h);
            let mut commands = Vec::new();
            let framebuffer = c.gl.sync_named(name, &mut commands)?;
            for command in commands {
                c.push(dev, CALL, command);
            }
            let invalidate = kgpu_stream::InvalidateFramebuffer { framebuffer, attachments: points, x, y, w, h };
            c.push(dev, CALL, Command::InvalidateFramebuffer(invalidate));
            Ok(())
        })();
        if let Err(error) = result {
            c.gl.set_error(error);
        }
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
            with_context(g, |c, _| c.note_retired(seqno));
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
    /// Where the requested rectangle's first pixel lies past `pixels`, and
    /// the caller's row stride (`format::client_layout` under the pack
    /// state).
    start: usize,
    stride: usize,
    /// The requested pair and its bytes per pixel.
    format: GLenum,
    type_: GLenum,
    bpp: usize,
    /// The target was a window surface: the staged rows are reversed.
    flipped: bool,
    /// The executor's read type (`kgpu_stream::fb::read_pixel_bytes`):
    /// RGBA8 bytes, RGBA floats from a floating-point buffer
    /// (`GL_EXT_color_buffer_half_float`), or (ES 3.0) RGBA ints or
    /// unsigned ints, or packed RGB10_A2 words, read as they are requested.
    read_type: u32,
    /// The pixel pack buffer the packed rows go to, by name, with `pixels`
    /// its byte offset, or `None` for client memory at `pixels`.
    pack: Option<GLuint>,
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
/// With a pixel pack buffer bound in an ES 3.0 context (ES 3.0.6 §4.3.2),
/// `pixels` is an offset into its store, and the read pair, RGBA bytes
/// or, from a floating-point buffer, RGBA floats, goes there on the GPU
/// with no wait (`ReadPixelsToBuffer`, rows placed and flipped by the
/// executor). Any other pair is read and packed as above, after a wait,
/// and its clipped rows are uploaded as `glBufferSubData` would: only the
/// driver can pack them. Either way the store changed where the driver's
/// shadow cannot see it, so the shadow is dropped (`buffer::Buffer`).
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
    // lock (`egl::window::reserve_present`).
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
        // An ES 3.0 context takes the formats and types of ES 3.0.6 Tables
        // 3.4 and 3.5 too.
        let is_es3 = gl.api() == state::Api::Es3;
        if !(kgpu_stream::tex::FORMATS.contains(&format)
            || format == GL_BGRA_EXT
            || (is_es3 && kgpu_stream::tex::ES3_FORMATS.contains(&format)))
            || !(kgpu_stream::tex::TYPES.contains(&type_)
                || type_ == GL_FLOAT
                || format::is_bgra_read_type(type_)
                || (is_es3 && kgpu_stream::tex::ES3_TYPES.contains(&type_)))
        {
            gl.set_error(GL_INVALID_ENUM);
            return None;
        }
        // §4.4.5: reading an incomplete framebuffer (surfaceless, or an
        // incomplete object); ES 3.0 reads the read framebuffer.
        let Some((target_w, target_h)) = gl.read_target_size().filter(|_| gl.read_framebuffer_complete()) else {
            gl.set_error(GL_INVALID_FRAMEBUFFER_OPERATION);
            return None;
        };
        // ES 3.0.6 §4.3.2: a multisampled framebuffer is resolved by a
        // blit, never read.
        if gl.read_multisampled() {
            gl.set_error(GL_INVALID_OPERATION);
            return None;
        }
        // A complete framebuffer object without a color buffer has nothing
        // to read: WebGL 2 refuses it, and ES 3.0 says GL_INVALID_OPERATION,
        // as for a read buffer that selects no image (ES 3.0.6 §4.3.2.1).
        // §4.3.1: an allowable pair other than the two is unsupported.
        if !gl.read_buffer_has_image() {
            gl.set_error(GL_INVALID_OPERATION);
            return None;
        }
        let Some(color) = gl.read_color() else {
            gl.set_error(GL_INVALID_OPERATION);
            return None;
        };
        // GL_EXT_color_buffer_half_float §4.3.1 and ES 3.0.6 §4.3.2: the
        // first pair is RGBA bytes for a fixed-point buffer, RGBA floats
        // for a floating-point one, and RGBA_INTEGER ints or unsigned ints
        // for a signed or unsigned integer one; the second is the
        // buffer's own (`framebuffer::Color`: for a half-float buffer RGBA
        // half floats, for RGB10_A2 its packed words).
        use framebuffer::ColorClass;
        let float = color.class == ColorClass::Float;
        let first = match color.class {
            ColorClass::Fixed => (GL_RGBA, GL_UNSIGNED_BYTE),
            ColorClass::Float => (GL_RGBA, GL_FLOAT),
            ColorClass::Int => (es3::GL_RGBA_INTEGER, GL_INT),
            ColorClass::Uint => (es3::GL_RGBA_INTEGER, GL_UNSIGNED_INT),
        };
        let own = (color.format, color.type_);
        // The executor reads RGBA bytes from any fixed-point buffer, RGBA
        // floats from a floating-point one, and the integer and packed
        // pairs as they are (`fb::read_pixel_bytes`).
        let read_type = match color.class {
            ColorClass::Int => GL_INT,
            ColorClass::Uint => GL_UNSIGNED_INT,
            ColorClass::Float => GL_FLOAT,
            ColorClass::Fixed if (format, type_) == own && type_ == es3::GL_UNSIGNED_INT_2_10_10_10_REV => type_,
            ColorClass::Fixed => GL_UNSIGNED_BYTE,
        };
        // The requested pair is the one the executor reads: no packing.
        let direct = (format, type_) == (kgpu_stream::fb::read_format(read_type), read_type);
        // GL_EXT_read_format_bgra: its three pairs read any fixed-point
        // color buffer, converted here from the RGBA8 the executor reads
        // (slice 7 ruling J3). The extension names them as pairs an
        // implementation may choose; like Mesa, the driver accepts them
        // whatever it chose, since reading them never needs the GPU's
        // help and wlroots reads XRGB8888 output as BGRA bytes.
        let bgra = !float && format == GL_BGRA_EXT && (type_ == GL_UNSIGNED_BYTE || format::is_bgra_read_type(type_));
        if (format, type_) != first && (format, type_) != own && !bgra {
            gl.set_error(GL_INVALID_OPERATION);
            return None;
        }
        if width == 0 || height == 0 {
            return None;
        }
        let bpp = if direct || type_ == GL_FLOAT {
            kgpu_stream::fb::read_pixel_bytes(type_).expect("a read type") as usize
        } else if bgra {
            if type_ == GL_UNSIGNED_BYTE { 4 } else { 2 }
        } else {
            kgpu_stream::tex::bytes_per_pixel(format, type_).expect("an accepted pair") as usize
        };
        let pack = match gl.api() {
            state::Api::Es3 => gl.buffer_binding(es3::GL_PIXEL_PACK_BUFFER).filter(|&b| b != 0),
            state::Api::Es2 => None,
        };
        // ES 3.0.6 §4.3.2 places the rows as §3.7.1 reads an upload's,
        // under the pack state: rows of GL_PACK_ROW_LENGTH pixels (the
        // width when 0) padded to the alignment, the first one
        // GL_PACK_SKIP_ROWS rows and GL_PACK_SKIP_PIXELS pixels in. For a
        // pack buffer `pixels` is an offset, not an address.
        let base = if pack.is_some() { 0 } else { pixels as usize };
        let Some(layout) = format::client_layout(width as usize, height as usize, bpp, gl.pack(), base) else {
            // No buffer can hold the range: a pack buffer's store is too
            // small (§4.3.2), and client memory takes the error below.
            gl.set_error(if pack.is_some() { GL_INVALID_OPERATION } else { GL_INVALID_VALUE });
            return None;
        };
        let (start, stride, row) = (layout.start as u64, layout.stride as u64, layout.row as u64);
        let len = start + stride * (height as u64 - 1) + row;
        // EXT_robustness: a read past the caller's buffer writes nothing.
        if let Some(size) = buf_size
            && (size < 0 || (size as u64) < len)
        {
            gl.set_error(if size < 0 { GL_INVALID_VALUE } else { GL_INVALID_OPERATION });
            return None;
        }
        if let Some(name) = pack {
            // ES 3.0.6 §4.3.2: the offset is a whole number of the type's
            // units (the accepted types are bytes, floats and 16-bit
            // packings), and the rows fit the store, which is not mapped.
            let unit = match type_ {
                GL_UNSIGNED_BYTE => 1,
                GL_FLOAT | GL_INT | GL_UNSIGNED_INT | es3::GL_UNSIGNED_INT_2_10_10_10_REV => 4,
                _ => 2,
            };
            let buffer = gl.buffer(name);
            let offset = pixels as usize as u64;
            if buffer.mapped() || offset % unit != 0 || offset + len > u64::from(buffer.size) {
                gl.set_error(GL_INVALID_OPERATION);
                return None;
            }
        } else if pixels.is_null() {
            // Kandelo's choice, since GLES leaves it undefined: the driver
            // never hands the kernel address 0. `client_layout` refused a
            // range no wasm32 buffer can have.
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
        let src_bpp = kgpu_stream::fb::read_pixel_bytes(read_type).expect("a read type") as usize;
        // A window surface is stored top row first (slice 5 ruling G9): its
        // rectangle is read at storage y and always staged, and the rows
        // are reversed as they are packed.
        let flipped = gl.read_flip_height().is_some();
        let storage_y = gl.read_storage_y(clip.y, clip.h);
        // The read pair needs no packing: the executor writes it into a
        // pack buffer as it reads it, rows at least a row apart (rows
        // GL_PACK_ROW_LENGTH makes overlap are packed by the driver).
        if let Some(name) = pack
            && direct
            && stride >= clip.w as u64 * bpp as u64
        {
            let start =
                pixels as usize as u64 + start + (clip.y - y) as u64 * stride + (clip.x - x) as u64 * bpp as u64;
            let exec = gl.buffer(name).exec().expect("a store with a size has an executor buffer");
            let command = kgpu_stream::ReadPixelsToBuffer {
                x: clip.x,
                y: storage_y,
                w: clip.w,
                h: clip.h,
                type_: read_type,
                buffer: exec,
                offset: start as u32,
                stride: stride as u32,
                flip: flipped,
            };
            if !c.read_color_resolved(dev) {
                return None;
            }
            let sync = match c.gl.sync_read_target() {
                Ok(sync) => sync,
                Err(error) => {
                    c.gl.set_error(error);
                    return None;
                }
            };
            for command in sync {
                c.push(dev, "glReadPixels", command);
            }
            c.push(dev, "glReadPixels", Command::ReadPixelsToBuffer(command));
            c.gl.buffer_and_names(name).0.gpu_wrote();
            return None;
        }
        let (target, staging) = if pack.is_none()
            && direct
            && !flipped
            && (clip.x, clip.y, clip.w, clip.h) == (x, y, width, height)
            && stride == row
        {
            (Buffer::memory(pixels as usize as u64 + start, (len - start) as u32, KGPU_ACCESS_WRITE), None)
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
        if !c.read_color_resolved(dev) {
            return None;
        }
        let gl = &mut c.gl;
        // Last, since it records what it returns as sent.
        let sync = match gl.sync_read_target() {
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
        if let Err(errno) = c.cmds.record_read_pixels(dev, (clip.x, storage_y, clip.w, clip.h), read_type, target) {
            c.fail(dev, "glReadPixels", "submit", errno);
            return None;
        }
        let seqno = c.flush(dev, "glReadPixels").ok()??;
        // The read waits for `seqno`, which retires the throttled
        // submission too (as `finish`).
        let _ = c.cmds.take_throttle();
        let (start, stride) = (start as usize, stride as usize);
        Some(PendingRead {
            kgpu: c.kgpu_context(),
            seqno,
            staging,
            start,
            stride,
            format,
            type_,
            bpp,
            flipped,
            read_type,
            pack,
        })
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
        let src_bpp = kgpu_stream::fb::read_pixel_bytes(read.read_type).expect("a read type") as usize;
        let row = clip.w as usize * src_bpp;
        let out_row = clip.w as usize * read.bpp;
        // For a pack buffer, the clipped rows packed tight, in GL order,
        // to upload once packed.
        let mut packed = Vec::new();
        if read.pack.is_some() {
            let Some(mut bytes) = format::staging(clip.h as usize * out_row) else {
                with_context(g, |c, _| c.gl.set_error(GL_OUT_OF_MEMORY));
                return;
            };
            bytes.resize(clip.h as usize * out_row, 0);
            packed = bytes;
        }
        for j in 0..clip.h as usize {
            // Flipped, staging row j is GL row clip.y + clip.h - 1 - j.
            let gl_row = if read.flipped { clip.h as usize - 1 - j } else { j };
            let dst_row = (clip.y - y) as usize + gl_row;
            let offset = read.start + dst_row * read.stride + (clip.x - x) as usize * read.bpp;
            let dst = if read.pack.is_some() {
                &mut packed[gl_row * out_row..(gl_row + 1) * out_row]
            } else {
                // SAFETY: the caller's buffer holds height rows of `stride`
                // bytes (the last one width * bpp) from `start`, and the
                // clipped rectangle lies inside the requested one. Each
                // row's slice ends before the next is made, so rows that
                // GL_PACK_ROW_LENGTH makes overlap never alias.
                unsafe { core::slice::from_raw_parts_mut(pixels.add(offset), out_row) }
            };
            let src = &staging[j * row..(j + 1) * row];
            // The requested pair as read (integers and packed words among
            // them): copied as it is.
            if (read.format, read.type_) == (kgpu_stream::fb::read_format(read.read_type), read.read_type) {
                dst.copy_from_slice(src);
                continue;
            }
            if read.read_type == GL_FLOAT {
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
        if let Some(name) = read.pack {
            let start =
                pixels as usize + read.start + (clip.y - y) as usize * read.stride + (clip.x - x) as usize * read.bpp;
            upload_packed_rows(g, name, start, read.stride, out_row, packed);
        }
    }
}

/// The packed rows of a `glReadPixels` into pack buffer `name`, `row`
/// bytes each in GL order, uploaded to its store with the first at byte
/// `start` and each next one `stride` bytes on: as one upload when the
/// rows are contiguous, else one per row, so the bytes between rows keep
/// what they hold. The driver's copies follow (`buffer::write_store`).
fn upload_packed_rows(g: &mut impl Gpu, name: GLuint, start: usize, stride: usize, row: usize, packed: Vec<u8>) {
    with_context(g, |c, dev| {
        if stride == row {
            buffer::write_store(c, dev, "glReadPixels", name, start as u32, packed);
            return;
        }
        for (j, bytes) in packed.chunks_exact(row).enumerate() {
            let copy = c.stage(dev, || {
                let mut out = format::staging(row)?;
                out.extend_from_slice(bytes);
                Some(out)
            });
            match copy {
                Ok(copy) => buffer::write_store(c, dev, "glReadPixels", name, (start + j * stride) as u32, copy),
                Err(error) => return c.gl.set_error(error),
            }
        }
    });
}
