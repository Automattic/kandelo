//! Program reflection (OpenGL ES 2.0.25 §2.10.4): the active attributes
//! and uniforms a linked program reports, their GL types, and the
//! location lookups by name.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use crate::ast::Precision;
use crate::types::{Base, Dim, Scalar, Type};

/// The GL type enums `glGetActiveAttrib` and `glGetActiveUniform` report.
pub mod gl {
    pub const INT: u32 = 0x1404;
    pub const FLOAT: u32 = 0x1406;
    pub const FLOAT_VEC2: u32 = 0x8B50;
    pub const FLOAT_VEC3: u32 = 0x8B51;
    pub const FLOAT_VEC4: u32 = 0x8B52;
    pub const INT_VEC2: u32 = 0x8B53;
    pub const INT_VEC3: u32 = 0x8B54;
    pub const INT_VEC4: u32 = 0x8B55;
    pub const BOOL: u32 = 0x8B56;
    pub const BOOL_VEC2: u32 = 0x8B57;
    pub const BOOL_VEC3: u32 = 0x8B58;
    pub const BOOL_VEC4: u32 = 0x8B59;
    pub const FLOAT_MAT2: u32 = 0x8B5A;
    pub const FLOAT_MAT3: u32 = 0x8B5B;
    pub const FLOAT_MAT4: u32 = 0x8B5C;
    pub const SAMPLER_2D: u32 = 0x8B5E;
    pub const SAMPLER_3D: u32 = 0x8B5F;
    pub const SAMPLER_CUBE: u32 = 0x8B60;
    pub const SAMPLER_2D_SHADOW: u32 = 0x8B62;
    pub const FLOAT_MAT2X3: u32 = 0x8B65;
    pub const FLOAT_MAT2X4: u32 = 0x8B66;
    pub const FLOAT_MAT3X2: u32 = 0x8B67;
    pub const FLOAT_MAT3X4: u32 = 0x8B68;
    pub const FLOAT_MAT4X2: u32 = 0x8B69;
    pub const FLOAT_MAT4X3: u32 = 0x8B6A;
    pub const SAMPLER_2D_ARRAY: u32 = 0x8DC1;
    pub const SAMPLER_2D_ARRAY_SHADOW: u32 = 0x8DC4;
    pub const SAMPLER_CUBE_SHADOW: u32 = 0x8DC5;
    pub const UNSIGNED_INT_VEC2: u32 = 0x8DC6;
    pub const UNSIGNED_INT_VEC3: u32 = 0x8DC7;
    pub const UNSIGNED_INT_VEC4: u32 = 0x8DC8;
    pub const INT_SAMPLER_2D: u32 = 0x8DCA;
    pub const INT_SAMPLER_3D: u32 = 0x8DCB;
    pub const INT_SAMPLER_CUBE: u32 = 0x8DCC;
    pub const INT_SAMPLER_2D_ARRAY: u32 = 0x8DCF;
    pub const UNSIGNED_INT_SAMPLER_2D: u32 = 0x8DD2;
    pub const UNSIGNED_INT_SAMPLER_3D: u32 = 0x8DD3;
    pub const UNSIGNED_INT_SAMPLER_CUBE: u32 = 0x8DD4;
    pub const UNSIGNED_INT_SAMPLER_2D_ARRAY: u32 = 0x8DD7;
    pub const UNSIGNED_INT: u32 = 0x1405;
    /// GL_OES_EGL_image_external.
    pub const SAMPLER_EXTERNAL_OES: u32 = 0x8D66;
}

/// Whether a GL type enum names a sampler type.
pub fn is_sampler(ty: u32) -> bool {
    matches!(
        ty,
        gl::SAMPLER_2D
            | gl::SAMPLER_3D
            | gl::SAMPLER_CUBE
            | gl::SAMPLER_2D_SHADOW
            | gl::SAMPLER_2D_ARRAY
            | gl::SAMPLER_2D_ARRAY_SHADOW
            | gl::SAMPLER_CUBE_SHADOW
            | gl::INT_SAMPLER_2D
            | gl::INT_SAMPLER_3D
            | gl::INT_SAMPLER_CUBE
            | gl::INT_SAMPLER_2D_ARRAY
            | gl::UNSIGNED_INT_SAMPLER_2D
            | gl::UNSIGNED_INT_SAMPLER_3D
            | gl::UNSIGNED_INT_SAMPLER_CUBE
            | gl::UNSIGNED_INT_SAMPLER_2D_ARRAY
            | gl::SAMPLER_EXTERNAL_OES
    )
}

/// The GL enum of a basic type (an array's element type); 0 for a
/// structure, void or the error type.
pub fn gl_type(ty: Type) -> u32 {
    use Dim::*;
    match ty.base {
        Base::Scalar(Scalar::Float) => gl::FLOAT,
        Base::Scalar(Scalar::Int) => gl::INT,
        Base::Scalar(Scalar::Uint) => gl::UNSIGNED_INT,
        Base::Scalar(Scalar::Bool) => gl::BOOL,
        Base::Vector(Scalar::Float, n) => gl::FLOAT_VEC2 + u32::from(n) - 2,
        Base::Vector(Scalar::Int, n) => gl::INT_VEC2 + u32::from(n) - 2,
        Base::Vector(Scalar::Uint, n) => gl::UNSIGNED_INT_VEC2 + u32::from(n) - 2,
        Base::Vector(Scalar::Bool, n) => gl::BOOL_VEC2 + u32::from(n) - 2,
        Base::Matrix(c, r) => match (c, r) {
            (2, 2) => gl::FLOAT_MAT2,
            (3, 3) => gl::FLOAT_MAT3,
            (4, 4) => gl::FLOAT_MAT4,
            (2, 3) => gl::FLOAT_MAT2X3,
            (2, 4) => gl::FLOAT_MAT2X4,
            (3, 2) => gl::FLOAT_MAT3X2,
            (3, 4) => gl::FLOAT_MAT3X4,
            (4, 2) => gl::FLOAT_MAT4X2,
            (4, 3) => gl::FLOAT_MAT4X3,
            _ => 0,
        },
        Base::Sampler(s) => match (s.scalar, s.dim, s.shadow) {
            (Scalar::Float, D2, false) => gl::SAMPLER_2D,
            (Scalar::Float, D3, false) => gl::SAMPLER_3D,
            (Scalar::Float, Cube, false) => gl::SAMPLER_CUBE,
            (Scalar::Float, D2Array, false) => gl::SAMPLER_2D_ARRAY,
            (Scalar::Float, External, _) => gl::SAMPLER_EXTERNAL_OES,
            (Scalar::Float, D2, true) => gl::SAMPLER_2D_SHADOW,
            (Scalar::Float, Cube, true) => gl::SAMPLER_CUBE_SHADOW,
            (Scalar::Float, D2Array, true) => gl::SAMPLER_2D_ARRAY_SHADOW,
            (Scalar::Int, D2, _) => gl::INT_SAMPLER_2D,
            (Scalar::Int, D3, _) => gl::INT_SAMPLER_3D,
            (Scalar::Int, Cube, _) => gl::INT_SAMPLER_CUBE,
            (Scalar::Int, D2Array, _) => gl::INT_SAMPLER_2D_ARRAY,
            (Scalar::Uint, D2, _) => gl::UNSIGNED_INT_SAMPLER_2D,
            (Scalar::Uint, D3, _) => gl::UNSIGNED_INT_SAMPLER_3D,
            (Scalar::Uint, Cube, _) => gl::UNSIGNED_INT_SAMPLER_CUBE,
            (Scalar::Uint, D2Array, _) => gl::UNSIGNED_INT_SAMPLER_2D_ARRAY,
            _ => 0,
        },
        Base::Struct(_) | Base::Void | Base::Error => 0,
    }
}
/// An active attribute (`glGetActiveAttrib`, `glGetAttribLocation`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveAttrib {
    pub name: String,
    /// The GL type enum.
    pub ty: u32,
    /// Always 1: ES 1.00 attributes are not arrays (§4.3.3).
    pub size: i32,
    /// The generic attribute index; a matrix takes it and the next
    /// columns - 1.
    pub location: i32,
}

/// One active uniform as `glGetActiveUniform` reports it: a basic-typed
/// leaf of a declared uniform, an array of them reported once as
/// `name[0]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveUniform {
    pub name: String,
    /// The GL type enum.
    pub ty: u32,
    /// The array size, or 1.
    pub size: i32,
    /// The location of element 0; element `i` is at `location_base + i`.
    /// -1 for built-in uniform state (`gl_DepthRange`, §7.5), which has no
    /// location (§2.10.4: names starting with `gl_` return -1).
    pub location_base: i32,
    /// The declared precision; `None` for bool types.
    pub precision: Option<Precision>,
    /// `name` ends in `[0]` because the leaf is an array.
    pub is_array: bool,
    /// For a uniform block member, where it is in its block's buffer;
    /// `None` for a uniform of the default block.
    pub block: Option<BlockPlace>,
}

/// Where a uniform block member's values are in the buffer its block reads
/// (OpenGL ES 3.0.6 §2.12.6, "Standard Uniform Block Layout"), in bytes, as
/// `glGetActiveUniformsiv` reports them (§6.1.12).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockPlace {
    /// The active block's index; a member of a block array names the
    /// block of element 0, as every element has the same members.
    pub block: u32,
    pub offset: u32,
    /// 0 for a member that is not an array.
    pub array_stride: u32,
    /// 0 for a member that is not a matrix.
    pub matrix_stride: u32,
    /// A matrix stored by rows; false for any other type.
    pub row_major: bool,
}

/// An active uniform block (OpenGL ES 3.0.6 §2.12.6), as
/// `glGetActiveUniformBlockiv` and `glGetActiveUniformBlockName` report it.
/// Each element of a block array is a block of its own, `B[i]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveBlock {
    pub name: String,
    /// `GL_UNIFORM_BLOCK_DATA_SIZE`: the bytes its `std140` layout takes,
    /// which the buffer range a draw reads it from must hold.
    pub data_size: u32,
    /// The indices of its members among the active uniforms, in order.
    pub uniforms: Vec<u32>,
    /// The vertex and the fragment shader each find it active.
    pub vertex: bool,
    pub fragment: bool,
}

/// Name lookup for the active uniforms (§2.10.4).
#[derive(Clone, Debug, Default)]
pub struct UniformNames {
    /// Each array leaf by its name without the final `[0]`, and each
    /// other leaf by its name.
    by_name: BTreeMap<String, usize>,
}

impl UniformNames {
    pub fn new(uniforms: &[ActiveUniform]) -> Self {
        let mut by_name = BTreeMap::new();
        for (i, u) in uniforms.iter().enumerate() {
            if u.location_base < 0 {
                continue;
            }
            let key = match u.name.strip_suffix("[0]") {
                Some(base) if u.is_array => base,
                _ => u.name.as_str(),
            };
            by_name.insert(String::from(key), i);
        }
        UniformNames { by_name }
    }

    /// `glGetUniformLocation` (§2.10.4): a leaf's name, or an array leaf's
    /// name alone, with `[0]` or with `[i]` for an element in range. The
    /// index is a decimal number without sign, white space or leading
    /// zeros. Structures, arrays of them, components and `gl_` names have
    /// no location: -1.
    pub fn location(&self, uniforms: &[ActiveUniform], name: &str) -> i32 {
        if name.starts_with("gl_") {
            return -1;
        }
        if let Some(&i) = self.by_name.get(name) {
            // The name itself: a plain leaf, or an array's first element.
            return uniforms[i].location_base;
        }
        let Some(open) = name.strip_suffix(']').and_then(|n| n.rfind('[')) else {
            return -1;
        };
        let (base, digits) = (&name[..open], &name[open + 1..name.len() - 1]);
        let canonical = !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
            && (digits == "0" || !digits.starts_with('0'));
        let Some(&i) = self.by_name.get(base).filter(|_| canonical) else {
            return -1;
        };
        let u = &uniforms[i];
        match digits.parse::<i32>() {
            Ok(k) if u.is_array && k < u.size => u.location_base + k,
            _ => -1,
        }
    }
}

/// Generic attribute indices bound to more than one active attribute
/// (§2.10.4 "aliasing", allowed; recorded for the executor).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttribAlias {
    pub location: u32,
    /// The active attributes using it, in declaration order.
    pub names: Vec<String>,
}
