//! The types of GLSL ES 1.00 (GLSL ES 1.00.17 §4.1) and GLSL ES 3.00
//! (GLSL ES 3.00.6 §4.1).
//!
//! A [`Type`] is a small `Copy` value: a [`Base`] and, for an array, its
//! size. Neither language has implicit conversions (1.00 §5.8, §5.9; 3.00
//! §4.1.10 lists none), so two types are compatible exactly when they are
//! equal. Structures are compared by declaration, not by shape (§4.1.8,
//! 1.00 issue 10.8): [`Base::Struct`] holds the index of the declaration
//! in the unit's [`TypeTable`].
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
    /// GLSL ES 3.00's `uint`.
    Uint,
    Bool,
}

impl Scalar {
    /// The prefix of the scalar's vector type names (`ivec2`) and sampler
    /// names (`isampler2D`).
    pub fn prefix(self) -> &'static str {
        match self {
            Scalar::Float => "",
            Scalar::Int => "i",
            Scalar::Uint => "u",
            Scalar::Bool => "b",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Scalar::Float => "float",
            Scalar::Int => "int",
            Scalar::Uint => "uint",
            Scalar::Bool => "bool",
        }
    }
}

/// What a sampler samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Dim {
    D2,
    D3,
    Cube,
    D2Array,
    /// GL_OES_EGL_image_external's `samplerExternalOES`: a 2D image the
    /// driver decodes.
    External,
}

/// A sampler type (1.00 §4.1.7, 3.00 §4.1.7): what it samples, the
/// component type of what it returns (float for `sampler*`, int for
/// `isampler*`, uint for `usampler*`), and whether it compares depth.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sampler {
    pub dim: Dim,
    pub scalar: Scalar,
    pub shadow: bool,
}

impl Sampler {
    pub const fn new(dim: Dim, scalar: Scalar, shadow: bool) -> Sampler {
        Sampler { dim, scalar, shadow }
    }

    pub const S2D: Sampler = Sampler::new(Dim::D2, Scalar::Float, false);
    pub const CUBE: Sampler = Sampler::new(Dim::Cube, Scalar::Float, false);
    pub const EXTERNAL: Sampler = Sampler::new(Dim::External, Scalar::Float, false);

    /// Every sampler type, those of GLSL ES 1.00 first.
    pub const ALL: [Sampler; 16] = {
        use Dim::*;
        use Scalar::*;
        [
            Sampler::new(D2, Float, false),
            Sampler::new(Cube, Float, false),
            Sampler::new(External, Float, false),
            Sampler::new(D3, Float, false),
            Sampler::new(D2Array, Float, false),
            Sampler::new(D2, Float, true),
            Sampler::new(Cube, Float, true),
            Sampler::new(D2Array, Float, true),
            Sampler::new(D2, Int, false),
            Sampler::new(D3, Int, false),
            Sampler::new(Cube, Int, false),
            Sampler::new(D2Array, Int, false),
            Sampler::new(D2, Uint, false),
            Sampler::new(D3, Uint, false),
            Sampler::new(Cube, Uint, false),
            Sampler::new(D2Array, Uint, false),
        ]
    };

    /// The sampler's position in [`Sampler::ALL`].
    pub fn index(self) -> usize {
        Sampler::ALL
            .iter()
            .position(|s| *s == self)
            .expect("a sampler type")
    }

    /// The components of a texture coordinate, before any projection or
    /// depth reference: the array layer counts as one.
    pub fn coords(self) -> u8 {
        match self.dim {
            Dim::D2 | Dim::External => 2,
            Dim::D3 | Dim::Cube | Dim::D2Array => 3,
        }
    }

    /// The type as GLSL spells it.
    pub fn name(self) -> String {
        if self.dim == Dim::External {
            return String::from("samplerExternalOES");
        }
        let dim = match self.dim {
            Dim::D2 => "2D",
            Dim::D3 => "3D",
            Dim::Cube => "Cube",
            Dim::D2Array => "2DArray",
            Dim::External => unreachable!(),
        };
        let shadow = if self.shadow { "Shadow" } else { "" };
        format!("{}sampler{dim}{shadow}", self.scalar.prefix())
    }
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
    /// A float matrix of 2, 3 or 4 columns (first) of 2, 3 or 4 rows
    /// (second). GLSL ES 1.00 has only square ones.
    Matrix(u8, u8),
    Sampler(Sampler),
    Struct(StructId),
    /// The type of an expression whose checking already reported an
    /// error. It matches anything, so one mistake is reported once.
    Error,
}

impl Base {
    /// A basic type as GLSL spells it (`mat2x3` for a non-square matrix,
    /// `mat3` for a square one); `None` for void, structures and the
    /// error type.
    pub fn basic_name(self) -> Option<String> {
        Some(match self {
            Base::Scalar(s) => String::from(s.name()),
            Base::Vector(s, n) => format!("{}vec{n}", s.prefix()),
            Base::Matrix(c, r) if c == r => format!("mat{c}"),
            Base::Matrix(c, r) => format!("mat{c}x{r}"),
            Base::Sampler(s) => s.name(),
            Base::Void | Base::Struct(_) | Base::Error => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Type {
    pub base: Base,
    /// The size of an array (at least 1), or `None`. Arrays are
    /// one-dimensional and always sized once declared (§4.1.9).
    pub array: Option<u32>,
}

impl Type {
    pub const VOID: Type = Type::of(Base::Void);
    pub const FLOAT: Type = Type::of(Base::Scalar(Scalar::Float));
    pub const INT: Type = Type::of(Base::Scalar(Scalar::Int));
    pub const UINT: Type = Type::of(Base::Scalar(Scalar::Uint));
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

    /// A square matrix of `n` columns.
    pub const fn matrix(n: u8) -> Type {
        Type::of(Base::Matrix(n, n))
    }

    pub const fn matrix_of(cols: u8, rows: u8) -> Type {
        Type::of(Base::Matrix(cols, rows))
    }

    pub const fn sampler(s: Sampler) -> Type {
        Type::of(Base::Sampler(s))
    }

    pub fn basic(t: BasicType) -> Type {
        match t {
            BasicType::Void => Type::VOID,
            BasicType::Vector(s, n) => Type::vector(s, n),
            BasicType::Matrix(c, r) => Type::matrix_of(c, r),
            BasicType::Sampler(s) => Type::sampler(s),
        }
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
            Base::Matrix(..) => Some(Scalar::Float),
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
            Base::Matrix(c, r) => Some(u32::from(c) * u32::from(r)),
            _ => None,
        }
    }

    /// The type `[i]` selects from a vector (its component) or a matrix
    /// (its column), and how many there are.
    pub fn indexed(self) -> Option<(Type, u32)> {
        if self.is_array() {
            return None;
        }
        match self.base {
            Base::Vector(s, n) => Some((Type::scalar(s), u32::from(n))),
            Base::Matrix(c, r) => Some((Type::vector(Scalar::Float, r), u32::from(c))),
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
        !self.is_array() && matches!(self.base, Base::Matrix(..))
    }

    /// A float, int or uint scalar, vector or matrix.
    pub fn is_numeric(self) -> bool {
        matches!(
            self.scalar_type(),
            Some(Scalar::Float | Scalar::Int | Scalar::Uint)
        )
    }

    /// An int or uint scalar or vector.
    pub fn is_integer(self) -> bool {
        matches!(self.scalar_type(), Some(Scalar::Int | Scalar::Uint))
    }

    pub fn is_sampler(self) -> bool {
        matches!(self.base, Base::Sampler(_))
    }

    /// The default precision a value of the type takes when it has none
    /// of its own (§4.5.3; 3.00 §4.5.4): float-based types take float's,
    /// int- and uint-based types take int's, and each sampler type its
    /// own. Bool, void and structures take none.
    pub fn precision_class(self) -> Option<PrecisionClass> {
        match self.base {
            Base::Scalar(Scalar::Float) | Base::Vector(Scalar::Float, _) | Base::Matrix(..) => {
                Some(PrecisionClass::Float)
            }
            Base::Scalar(Scalar::Int | Scalar::Uint)
            | Base::Vector(Scalar::Int | Scalar::Uint, _) => Some(PrecisionClass::Int),
            Base::Sampler(s) => Some(PrecisionClass::Sampler(s)),
            _ => None,
        }
    }
}

/// The types a default precision statement names (§4.5.3; 3.00 §4.5.4):
/// float, int, and each sampler type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrecisionClass {
    Float,
    Int,
    Sampler(Sampler),
}

impl PrecisionClass {
    /// How many classes there are.
    pub const COUNT: usize = 2 + Sampler::ALL.len();

    pub fn index(self) -> usize {
        match self {
            PrecisionClass::Float => 0,
            PrecisionClass::Int => 1,
            PrecisionClass::Sampler(s) => 2 + s.index(),
        }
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
    /// The sampler leaves of one value, each element of an array of them
    /// counted: the swizzle codes a value of this type takes
    /// (`crate::emit::SWIZZLE_UNIFORMS`).
    pub samplers: u64,
    /// How deep structures nest in this one (saturating): 1 for one whose
    /// fields are of basic types, one more than its deepest structure
    /// field's otherwise, as WebGL counts it ("Maximum Nesting of
    /// Structures in GLSL Shaders").
    pub nesting: u32,
    /// Each field's first component within a value.
    offsets: Vec<u64>,
    /// Each field's first sampler leaf within a value.
    sampler_offsets: Vec<u64>,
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
            f.sampler_offsets.push(f.samplers);
            f.by_name.insert(field.name, i as u32);
            f.contains_array |= self.contains_array(field.ty);
            f.contains_sampler |= self.contains_sampler(field.ty);
            f.components = f.components.saturating_add(self.components(field.ty));
            f.leaves = f.leaves.saturating_add(self.leaves(field.ty));
            f.samplers = f.samplers.saturating_add(self.samplers(field.ty));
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

    /// The sampler leaves of a value of type `ty`, each array element
    /// counted (saturating), in the order [`Self::leaves`] counts leaves.
    pub fn samplers(&self, ty: Type) -> u64 {
        let one = match ty.base {
            Base::Struct(id) => self.facts(id).samplers,
            _ if ty.is_sampler() => 1,
            _ => 0,
        };
        one.saturating_mul(u64::from(ty.array.unwrap_or(1)))
    }

    /// The first sampler leaf of field `name` of structure `id` within a
    /// value of it.
    pub fn sampler_offset(&self, id: StructId, name: Symbol) -> Option<u64> {
        let facts = self.facts(id);
        let i = *facts.by_name.get(&name)? as usize;
        Some(facts.sampler_offsets[i])
    }

    /// The type as GLSL spells it, for diagnostics.
    pub fn name(&self, ty: Type, symbols: &Symbols) -> String {
        let base = match ty.base {
            Base::Void => String::from("void"),
            Base::Error => String::from("<error>"),
            Base::Scalar(_) | Base::Vector(..) | Base::Matrix(..) | Base::Sampler(_) => {
                ty.base.basic_name().expect("a basic type")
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
        assert!(Type::basic(BasicType::Vector(Scalar::Bool, 2)).scalar_type() == Some(Scalar::Bool));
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
