//! Constant values (GLSL ES 1.00.17 §4.3.2, §5.10).
//!
//! A constant of a scalar, vector or matrix type is its components in
//! order (column-major for a matrix); a structure's constant is its
//! fields' components in declaration order. Arrays are never constant
//! (§4.3.2).

/// One component of a constant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value {
    Float(f32),
    Int(i32),
    Bool(bool),
}

impl Value {
    pub fn as_int(self) -> Option<i32> {
        match self {
            Value::Int(v) => Some(v),
            _ => None,
        }
    }
}
