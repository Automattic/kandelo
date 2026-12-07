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
    /// GL_OES_EGL_image_external's `samplerExternalOES`.
    SamplerExternal,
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
            B::SamplerExternalOes => return Type::of(Base::SamplerExternal),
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
        matches!(self.base, Base::Sampler2D | Base::SamplerCube | Base::SamplerExternal)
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
            Base::SamplerExternal => Some(PrecisionClass::SamplerExternal),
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
    /// GL_OES_EGL_image_external: `precision lowp samplerExternalOES` is
    /// predeclared in both languages.
    SamplerExternal,
}

impl PrecisionClass {
    pub const ALL: [PrecisionClass; 5] = [
        PrecisionClass::Float,
        PrecisionClass::Int,
        PrecisionClass::Sampler2D,
        PrecisionClass::SamplerCube,
        PrecisionClass::SamplerExternal,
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

/// What [`TypeTable::add_struct`] computes once about a structure, so no
/// later question about it walks its nested structures. A field refers
/// only to structures declared before it, whose facts already exist, so
/// each is O(fields) to compute. Counts saturate: a few hundred bytes of
/// nested declarations name types of 2^60 components.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StructFacts {
    /// A field is or contains an array.
    pub contains_array: bool,
    /// A field is or contains a sampler.
    pub contains_sampler: bool,
    /// The scalar components of one value, in field order.
    pub components: u64,
    /// The basic-typed leaves of one value, each element of an array of
    /// them counted: the uniform locations a uniform of this type takes.
    pub leaves: u64,
    /// How deep structures nest in this one (saturating): 1 for one whose
    /// fields are of basic types, one more than its deepest structure
    /// field's otherwise, as WebGL counts it ("Maximum Nesting of
    /// Structures in GLSL Shaders").
    pub nesting: u32,
    /// Each field's first component within a value.
    offsets: Vec<u64>,
    /// Each field's index, by name.
    by_name: BTreeMap<Symbol, u32>,
}

/// The structures of a unit and the interned types of its expressions.
#[derive(Clone, Debug, Default)]
pub struct TypeTable {
    pub structs: Vec<StructDef>,
    facts: Vec<StructFacts>,
    interned: Vec<Type>,
    index: BTreeMap<Type, TypeId>,
}

impl TypeTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a structure whose field names are distinct, and computes its
    /// [`StructFacts`].
    pub fn add_struct(&mut self, def: StructDef) -> StructId {
        let mut f = StructFacts {
            nesting: 1,
            ..StructFacts::default()
        };
        for (i, field) in def.fields.iter().enumerate() {
            if let Base::Struct(id) = field.ty.base {
                f.nesting = f.nesting.max(self.facts(id).nesting.saturating_add(1));
            }
            f.offsets.push(f.components);
            f.by_name.insert(field.name, i as u32);
            f.contains_array |= self.contains_array(field.ty);
            f.contains_sampler |= self.contains_sampler(field.ty);
            f.components = f.components.saturating_add(self.components(field.ty));
            f.leaves = f.leaves.saturating_add(self.leaves(field.ty));
        }
        self.structs.push(def);
        self.facts.push(f);
        StructId(self.structs.len() as u32 - 1)
    }

    pub fn get_struct(&self, id: StructId) -> &StructDef {
        &self.structs[id.0 as usize]
    }

    pub fn facts(&self, id: StructId) -> &StructFacts {
        &self.facts[id.0 as usize]
    }

    /// The field of structure `id` named `name`: its index, its first
    /// component within a value, and its declaration.
    pub fn field(&self, id: StructId, name: Symbol) -> Option<(usize, u64, &Field)> {
        let facts = self.facts(id);
        let i = *facts.by_name.get(&name)? as usize;
        Some((i, facts.offsets[i], &self.get_struct(id).fields[i]))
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
        ty.is_array() || matches!(ty.base, Base::Struct(id) if self.facts(id).contains_array)
    }

    /// Whether `ty` is or contains a sampler.
    pub fn contains_sampler(&self, ty: Type) -> bool {
        ty.is_sampler() || matches!(ty.base, Base::Struct(id) if self.facts(id).contains_sampler)
    }

    /// The scalar components of a value of type `ty` (saturating).
    pub fn components(&self, ty: Type) -> u64 {
        let one = match ty.base {
            Base::Struct(id) => self.facts(id).components,
            _ => u64::from(ty.element().components().unwrap_or(0)),
        };
        one.saturating_mul(u64::from(ty.array.unwrap_or(1)))
    }

    /// The basic-typed leaves of a value of type `ty`, each array element
    /// counted (saturating): the uniform locations it takes.
    pub fn leaves(&self, ty: Type) -> u64 {
        let one = match ty.base {
            Base::Struct(id) => self.facts(id).leaves,
            Base::Void | Base::Error => 0,
            _ => 1,
        };
        one.saturating_mul(u64::from(ty.array.unwrap_or(1)))
    }

    /// The type as GLSL spells it, for diagnostics.
    pub fn name(&self, ty: Type, symbols: &Symbols) -> String {
        let base = match ty.base {
            Base::Void => String::from("void"),
            Base::Error => String::from("<error>"),
            Base::Sampler2D => String::from("sampler2D"),
            Base::SamplerCube => String::from("samplerCube"),
            Base::SamplerExternal => String::from("samplerExternalOES"),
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
