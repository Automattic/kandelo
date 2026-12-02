//! Program reflection (OpenGL ES 2.0.25 §2.10.4): the active attributes
//! and uniforms a linked program reports, their GL types, and the
//! location lookups by name.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use crate::ast::Precision;
use crate::types::{Base, Scalar, Type};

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
    pub const SAMPLER_CUBE: u32 = 0x8B60;
    /// GL_OES_EGL_image_external.
    pub const SAMPLER_EXTERNAL_OES: u32 = 0x8D66;
}

/// The GL enum of a basic type (an array's element type); 0 for a
/// structure, void or the error type.
pub fn gl_type(ty: Type) -> u32 {
    match ty.base {
        Base::Scalar(Scalar::Float) => gl::FLOAT,
        Base::Scalar(Scalar::Int) => gl::INT,
        Base::Scalar(Scalar::Bool) => gl::BOOL,
        Base::Vector(Scalar::Float, n) => gl::FLOAT_VEC2 + u32::from(n) - 2,
        Base::Vector(Scalar::Int, n) => gl::INT_VEC2 + u32::from(n) - 2,
        Base::Vector(Scalar::Bool, n) => gl::BOOL_VEC2 + u32::from(n) - 2,
        Base::Matrix(n) => gl::FLOAT_MAT2 + u32::from(n) - 2,
        Base::Sampler2D => gl::SAMPLER_2D,
        Base::SamplerCube => gl::SAMPLER_CUBE,
        Base::SamplerExternal => gl::SAMPLER_EXTERNAL_OES,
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
