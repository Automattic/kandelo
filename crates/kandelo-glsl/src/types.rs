//! The types of GLSL ES 1.00 (GLSL ES 1.00.17 §4.1).
//!
//! A [`Type`] is a small `Copy` value: a [`Base`] and, for an array, its
//! size. ES 1.00 has no implicit conversions (§4.1.10 of later versions
//! does not exist here; §5.8, §5.9), so two types are compatible exactly
//! when they are equal. Structures are compared by declaration, not by
//! shape (§4.1.8, issue 10.8): [`Base::Struct`] holds the index of the
//! declaration in the unit's [`TypeTable`].
//!
//! Every expression of a checked unit records its type as a
//! [`TypeId`](crate::ast::TypeId), an index into the unit's interned
//! table, so the annotation costs four bytes (it fits in padding of
//! [`crate::ast::Expr`]).

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::ast::{BasicType, Precision, TypeId};
use crate::source::SourceLoc;
use crate::symbol::{Symbol, Symbols};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scalar {
    Float,
    Int,
    Bool,
}

/// An index into [`TypeTable::structs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StructId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Base {
    Void,
    Scalar(Scalar),
    /// A vector of 2, 3 or 4 components.
    Vector(Scalar, u8),
    /// A square float matrix of 2, 3 or 4 columns.
    Matrix(u8),
    Sampler2D,
    SamplerCube,
    Struct(StructId),
    /// The type of an expression whose checking already reported an
    /// error. It matches anything, so one mistake is reported once.
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Type {
    pub base: Base,
    /// The size of an array (at least 1), or `None`. Arrays are
    /// one-dimensional and always sized (§4.1.9).
    pub array: Option<u32>,
}

impl Type {
    pub const VOID: Type = Type::of(Base::Void);
    pub const FLOAT: Type = Type::of(Base::Scalar(Scalar::Float));
    pub const INT: Type = Type::of(Base::Scalar(Scalar::Int));
    pub const BOOL: Type = Type::of(Base::Scalar(Scalar::Bool));
    pub const ERROR: Type = Type::of(Base::Error);

    pub const fn of(base: Base) -> Type {
        Type { base, array: None }
    }

    pub const fn scalar(s: Scalar) -> Type {
        Type::of(Base::Scalar(s))
    }

    /// A scalar for `n == 1`, otherwise a vector.
    pub const fn vector(s: Scalar, n: u8) -> Type {
        if n == 1 {
            Type::scalar(s)
        } else {
            Type::of(Base::Vector(s, n))
        }
    }

    pub const fn matrix(n: u8) -> Type {
        Type::of(Base::Matrix(n))
    }

    pub fn basic(t: BasicType) -> Type {
        use BasicType as B;
        let (s, n) = match t {
            B::Void => return Type::VOID,
            B::Sampler2D => return Type::of(Base::Sampler2D),
            B::SamplerCube => return Type::of(Base::SamplerCube),
            B::Mat2 => return Type::matrix(2),
            B::Mat3 => return Type::matrix(3),
            B::Mat4 => return Type::matrix(4),
            B::Float => (Scalar::Float, 1),
            B::Vec2 => (Scalar::Float, 2),
            B::Vec3 => (Scalar::Float, 3),
            B::Vec4 => (Scalar::Float, 4),
            B::Int => (Scalar::Int, 1),
            B::IVec2 => (Scalar::Int, 2),
            B::IVec3 => (Scalar::Int, 3),
            B::IVec4 => (Scalar::Int, 4),
            B::Bool => (Scalar::Bool, 1),
            B::BVec2 => (Scalar::Bool, 2),
            B::BVec3 => (Scalar::Bool, 3),
            B::BVec4 => (Scalar::Bool, 4),
        };
        Type::vector(s, n)
    }

    pub fn is_error(self) -> bool {
        self.base == Base::Error
    }

    pub fn is_array(self) -> bool {
        self.array.is_some()
    }

    /// The element type of an array, or the type itself.
    pub fn element(self) -> Type {
        Type::of(self.base)
    }

    pub fn array_of(self, size: u32) -> Type {
        Type {
            base: self.base,
            array: Some(size),
        }
    }

    /// The component type of a scalar, vector or matrix (not an array).
    pub fn scalar_type(self) -> Option<Scalar> {
        if self.is_array() {
            return None;
        }
        match self.base {
            Base::Scalar(s) | Base::Vector(s, _) => Some(s),
            Base::Matrix(_) => Some(Scalar::Float),
            _ => None,
        }
    }

    /// The number of scalar components of a scalar, vector or matrix.
    pub fn components(self) -> Option<u32> {
        if self.is_array() {
            return None;
        }
        match self.base {
            Base::Scalar(_) => Some(1),
            Base::Vector(_, n) => Some(u32::from(n)),
            Base::Matrix(n) => Some(u32::from(n) * u32::from(n)),
            _ => None,
        }
    }

    pub fn is_scalar(self) -> bool {
        !self.is_array() && matches!(self.base, Base::Scalar(_))
    }

    pub fn is_vector(self) -> bool {
        !self.is_array() && matches!(self.base, Base::Vector(..))
    }

    pub fn is_matrix(self) -> bool {
        !self.is_array() && matches!(self.base, Base::Matrix(_))
    }

    /// A float or int scalar, vector or matrix.
    pub fn is_numeric(self) -> bool {
        matches!(self.scalar_type(), Some(Scalar::Float | Scalar::Int))
    }

    pub fn is_sampler(self) -> bool {
        matches!(self.base, Base::Sampler2D | Base::SamplerCube)
    }

    /// Whether the type takes a precision qualifier (§4.5.2, §4.5.3):
    /// float- and int-based types and samplers; not bool, void or
    /// structures.
    pub fn precision_class(self) -> Option<PrecisionClass> {
        match self.base {
            Base::Scalar(Scalar::Float) | Base::Vector(Scalar::Float, _) | Base::Matrix(_) => {
                Some(PrecisionClass::Float)
            }
            Base::Scalar(Scalar::Int) | Base::Vector(Scalar::Int, _) => Some(PrecisionClass::Int),
            Base::Sampler2D => Some(PrecisionClass::Sampler2D),
            Base::SamplerCube => Some(PrecisionClass::SamplerCube),
            _ => None,
        }
    }
}

/// The types a default precision statement names (§4.5.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrecisionClass {
    Float,
    Int,
    Sampler2D,
    SamplerCube,
}

impl PrecisionClass {
    pub const ALL: [PrecisionClass; 4] = [
        PrecisionClass::Float,
        PrecisionClass::Int,
        PrecisionClass::Sampler2D,
        PrecisionClass::SamplerCube,
    ];

    pub fn index(self) -> usize {
        self as usize
    }
}

/// A structure declaration (§4.1.8).
#[derive(Clone, Debug, PartialEq)]
pub struct StructDef {
    /// `None` for an anonymous structure.
    pub name: Option<Symbol>,
    pub fields: Vec<Field>,
    pub loc: SourceLoc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub name: Symbol,
    pub ty: Type,
    /// The field's precision, explicit or from the default in scope; `None`
    /// for a type without one.
    pub precision: Option<Precision>,
}

/// The structures of a unit and the interned types of its expressions.
#[derive(Clone, Debug, Default)]
pub struct TypeTable {
    pub structs: Vec<StructDef>,
    interned: Vec<Type>,
    index: BTreeMap<Type, TypeId>,
}

impl TypeTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_struct(&mut self, def: StructDef) -> StructId {
        self.structs.push(def);
        StructId(self.structs.len() as u32 - 1)
    }

    pub fn get_struct(&self, id: StructId) -> &StructDef {
        &self.structs[id.0 as usize]
    }

    pub fn intern(&mut self, ty: Type) -> TypeId {
        if let Some(id) = self.index.get(&ty) {
            return *id;
        }
        let id = TypeId(self.interned.len() as u32);
        self.interned.push(ty);
        self.index.insert(ty, id);
        id
    }

    /// The type an expression recorded; [`Type::ERROR`] for one the
    /// checker never typed.
    pub fn get(&self, id: TypeId) -> Type {
        self.interned
            .get(id.0 as usize)
            .copied()
            .unwrap_or(Type::ERROR)
    }

    /// Whether `ty` is or contains (through structure fields, at any
    /// depth) an array.
    pub fn contains_array(&self, ty: Type) -> bool {
        ty.is_array() || self.fields_any(ty, |t| t.is_array())
    }

    /// Whether `ty` is or contains a sampler.
    pub fn contains_sampler(&self, ty: Type) -> bool {
        ty.is_sampler() || self.fields_any(ty, |t| t.is_sampler())
    }

    /// Whether any type reachable through `ty`'s structure fields
    /// satisfies `f`. Structure nesting is bounded by the parser, and a
    /// field's structure is always declared earlier, so the walk ends.
    fn fields_any(&self, ty: Type, f: impl Fn(Type) -> bool + Copy) -> bool {
        let Base::Struct(id) = ty.base else {
            return false;
        };
        let mut stack = Vec::from([id]);
        while let Some(id) = stack.pop() {
            for field in &self.get_struct(id).fields {
                if f(field.ty) {
                    return true;
                }
                if let Base::Struct(inner) = field.ty.base {
                    stack.push(inner);
                }
            }
        }
        false
    }

    /// The type as GLSL spells it, for diagnostics.
    pub fn name(&self, ty: Type, symbols: &Symbols) -> String {
        let base = match ty.base {
            Base::Void => String::from("void"),
            Base::Error => String::from("<error>"),
            Base::Sampler2D => String::from("sampler2D"),
            Base::SamplerCube => String::from("samplerCube"),
            Base::Matrix(n) => format!("mat{n}"),
            Base::Scalar(Scalar::Float) => String::from("float"),
            Base::Scalar(Scalar::Int) => String::from("int"),
            Base::Scalar(Scalar::Bool) => String::from("bool"),
            Base::Vector(s, n) => {
                let p = match s {
                    Scalar::Float => "",
                    Scalar::Int => "i",
                    Scalar::Bool => "b",
                };
                format!("{p}vec{n}")
            }
            Base::Struct(id) => match self.get_struct(id).name {
                Some(name) => format!("struct {}", &symbols[name]),
                None => String::from("anonymous struct"),
            },
        };
        match ty.array {
            Some(n) => format!("{base}[{n}]"),
            None => base,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_properties() {
        let v3 = Type::vector(Scalar::Float, 3);
        assert_eq!(v3.components(), Some(3));
        assert_eq!(Type::matrix(4).components(), Some(16));
        assert_eq!(Type::vector(Scalar::Int, 1), Type::INT);
        assert!(Type::basic(BasicType::BVec2).scalar_type() == Some(Scalar::Bool));
        assert!(!Type::BOOL.is_numeric());
        assert_eq!(v3.array_of(2).components(), None);
        assert_eq!(Type::BOOL.precision_class(), None);
        assert_eq!(
            Type::matrix(2).precision_class(),
            Some(PrecisionClass::Float)
        );
        let mut t = TypeTable::new();
        let a = t.intern(v3);
        assert_eq!(t.intern(v3), a);
        assert_eq!(t.get(a), v3);
        assert_eq!(t.get(TypeId::NONE), Type::ERROR);
        let s = t.add_struct(StructDef {
            name: None,
            fields: Vec::from([Field {
                name: Symbol::of_punct(crate::pp::token::Punct::Dot),
                ty: Type::FLOAT.array_of(2),
                precision: None,
            }]),
            loc: SourceLoc::default(),
        });
        let outer = t.add_struct(StructDef {
            name: None,
            fields: Vec::from([Field {
                name: Symbol::of_punct(crate::pp::token::Punct::Dot),
                ty: Type::of(Base::Struct(s)),
                precision: None,
            }]),
            loc: SourceLoc::default(),
        });
        assert!(t.contains_array(Type::of(Base::Struct(outer))));
        assert!(!t.contains_sampler(Type::of(Base::Struct(outer))));
    }
}
