//! The built-in functions of GLSL ES 1.00.17 Chapter 8.
//!
//! The table holds each function as §8 writes it: a template over
//! `genType` (float, vec2, vec3, vec4), `mat` (mat2, mat3, mat4), or the
//! vector types of the relational functions (§8.6), plus the concrete
//! texture lookups (§8.7). A call resolves to one instantiation, which a
//! [`Target::Builtin`](crate::ast::Target::Builtin) records as
//! [`BuiltinId`]: the template's index and the instantiated size.
//!
//! Resolution is an exact match on the argument types, with no
//! conversion (§6.1). §8.7's stage restrictions are part of the table:
//! the forms with `bias` exist only in the fragment language, and the
//! `Lod` forms only in the vertex language.
//!
//! The derivative functions of `GL_OES_standard_derivatives` (plan
//! ruling F4) are fragment-only templates that exist only while the
//! shader enables the extension ([`resolve_with`]).

use crate::Stage;
use crate::types::{Base, Scalar, Type};

/// A parameter or return type of a template.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum P {
    /// genType: float, vec2, vec3 or vec4 of the instantiated size.
    Gen,
    Float,
    Bool,
    Vec2,
    Vec3,
    Vec4,
    /// vec, ivec or bvec of the instantiated size (2 to 4), §8.6.
    Vec,
    IVec,
    BVec,
    /// mat of the instantiated size.
    Mat,
    Sampler2D,
    SamplerCube,
    /// GL_OES_EGL_image_external's `samplerExternalOES`.
    SamplerExternal,
}

/// One function of §8, possibly generic.
#[derive(Clone, Copy, Debug)]
pub struct Template {
    pub name: &'static str,
    pub ret: P,
    pub params: &'static [P],
    /// The only stage that has it, for §8.7's restricted forms.
    pub stage: Option<Stage>,
    /// It belongs to `GL_OES_standard_derivatives`.
    pub derivatives: bool,
}

/// One instantiation: `template * 8 + size`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltinId(pub u32);

impl BuiltinId {
    pub fn template(self) -> &'static Template {
        &BUILTINS[(self.0 / 8) as usize]
    }

    /// The instantiated size: 1 to 4 for genType, 2 to 4 for vectors and
    /// matrices, 0 for a function with no generic parameter.
    pub fn size(self) -> u8 {
        (self.0 % 8) as u8
    }

    pub fn ret(self) -> Type {
        instantiate(self.template().ret, self.size())
    }
}

const fn t(name: &'static str, ret: P, params: &'static [P]) -> Template {
    Template {
        name,
        ret,
        params,
        stage: None,
        derivatives: false,
    }
}

const fn only(stage: Stage, name: &'static str, ret: P, params: &'static [P]) -> Template {
    Template {
        name,
        ret,
        params,
        stage: Some(stage),
        derivatives: false,
    }
}

/// A function of `GL_OES_standard_derivatives`: fragment-only.
const fn derivative(name: &'static str) -> Template {
    Template {
        name,
        ret: Gen,
        params: &[Gen],
        stage: Some(Stage::Fragment),
        derivatives: true,
    }
}

use P::*;

const V: Stage = Stage::Vertex;
const F: Stage = Stage::Fragment;

pub static BUILTINS: &[Template] = &[
    // §8.1 Angle and trigonometry.
    t("radians", Gen, &[Gen]),
    t("degrees", Gen, &[Gen]),
    t("sin", Gen, &[Gen]),
    t("cos", Gen, &[Gen]),
    t("tan", Gen, &[Gen]),
    t("asin", Gen, &[Gen]),
    t("acos", Gen, &[Gen]),
    t("atan", Gen, &[Gen, Gen]),
    t("atan", Gen, &[Gen]),
    // §8.2 Exponential.
    t("pow", Gen, &[Gen, Gen]),
    t("exp", Gen, &[Gen]),
    t("log", Gen, &[Gen]),
    t("exp2", Gen, &[Gen]),
    t("log2", Gen, &[Gen]),
    t("sqrt", Gen, &[Gen]),
    t("inversesqrt", Gen, &[Gen]),
    // §8.3 Common.
    t("abs", Gen, &[Gen]),
    t("sign", Gen, &[Gen]),
    t("floor", Gen, &[Gen]),
    t("ceil", Gen, &[Gen]),
    t("fract", Gen, &[Gen]),
    t("mod", Gen, &[Gen, Float]),
    t("mod", Gen, &[Gen, Gen]),
    t("min", Gen, &[Gen, Gen]),
    t("min", Gen, &[Gen, Float]),
    t("max", Gen, &[Gen, Gen]),
    t("max", Gen, &[Gen, Float]),
    t("clamp", Gen, &[Gen, Gen, Gen]),
    t("clamp", Gen, &[Gen, Float, Float]),
    t("mix", Gen, &[Gen, Gen, Gen]),
    t("mix", Gen, &[Gen, Gen, Float]),
    t("step", Gen, &[Gen, Gen]),
    t("step", Gen, &[Float, Gen]),
    t("smoothstep", Gen, &[Gen, Gen, Gen]),
    t("smoothstep", Gen, &[Float, Float, Gen]),
    // §8.4 Geometric.
    t("length", Float, &[Gen]),
    t("distance", Float, &[Gen, Gen]),
    t("dot", Float, &[Gen, Gen]),
    t("cross", Vec3, &[Vec3, Vec3]),
    t("normalize", Gen, &[Gen]),
    t("faceforward", Gen, &[Gen, Gen, Gen]),
    t("reflect", Gen, &[Gen, Gen]),
    t("refract", Gen, &[Gen, Gen, Float]),
    // §8.5 Matrix.
    t("matrixCompMult", Mat, &[Mat, Mat]),
    // §8.6 Vector relational.
    t("lessThan", BVec, &[Vec, Vec]),
    t("lessThan", BVec, &[IVec, IVec]),
    t("lessThanEqual", BVec, &[Vec, Vec]),
    t("lessThanEqual", BVec, &[IVec, IVec]),
    t("greaterThan", BVec, &[Vec, Vec]),
    t("greaterThan", BVec, &[IVec, IVec]),
    t("greaterThanEqual", BVec, &[Vec, Vec]),
    t("greaterThanEqual", BVec, &[IVec, IVec]),
    t("equal", BVec, &[Vec, Vec]),
    t("equal", BVec, &[IVec, IVec]),
    t("equal", BVec, &[BVec, BVec]),
    t("notEqual", BVec, &[Vec, Vec]),
    t("notEqual", BVec, &[IVec, IVec]),
    t("notEqual", BVec, &[BVec, BVec]),
    t("any", Bool, &[BVec]),
    t("all", Bool, &[BVec]),
    t("not", BVec, &[BVec]),
    // §8.7 Texture lookup.
    t("texture2D", Vec4, &[Sampler2D, Vec2]),
    only(F, "texture2D", Vec4, &[Sampler2D, Vec2, Float]),
    t("texture2DProj", Vec4, &[Sampler2D, Vec3]),
    only(F, "texture2DProj", Vec4, &[Sampler2D, Vec3, Float]),
    t("texture2DProj", Vec4, &[Sampler2D, Vec4]),
    only(F, "texture2DProj", Vec4, &[Sampler2D, Vec4, Float]),
    only(V, "texture2DLod", Vec4, &[Sampler2D, Vec2, Float]),
    only(V, "texture2DProjLod", Vec4, &[Sampler2D, Vec3, Float]),
    only(V, "texture2DProjLod", Vec4, &[Sampler2D, Vec4, Float]),
    // GL_OES_EGL_image_external's changes to §8.7: the three without bias
    // or LOD, in both languages. The type exists only where the extension
    // is enabled, so these resolve only there.
    t("texture2D", Vec4, &[SamplerExternal, Vec2]),
    t("texture2DProj", Vec4, &[SamplerExternal, Vec3]),
    t("texture2DProj", Vec4, &[SamplerExternal, Vec4]),
    t("textureCube", Vec4, &[SamplerCube, Vec3]),
    only(F, "textureCube", Vec4, &[SamplerCube, Vec3, Float]),
    only(V, "textureCubeLod", Vec4, &[SamplerCube, Vec3, Float]),
    // GL_OES_standard_derivatives.
    derivative("dFdx"),
    derivative("dFdy"),
    derivative("fwidth"),
];

/// The concrete type of `p` at `size`.
pub fn instantiate(p: P, size: u8) -> Type {
    match p {
        Gen => Type::vector(Scalar::Float, size),
        Float => Type::FLOAT,
        Bool => Type::BOOL,
        Vec2 => Type::vector(Scalar::Float, 2),
        Vec3 => Type::vector(Scalar::Float, 3),
        Vec4 => Type::vector(Scalar::Float, 4),
        Vec => Type::vector(Scalar::Float, size),
        IVec => Type::vector(Scalar::Int, size),
        BVec => Type::vector(Scalar::Bool, size),
        Mat => Type::matrix(size),
        Sampler2D => Type::of(Base::Sampler2D),
        SamplerCube => Type::of(Base::SamplerCube),
        SamplerExternal => Type::of(Base::SamplerExternal),
    }
}

/// The sizes a template instantiates at.
fn sizes(t: &Template) -> core::ops::RangeInclusive<u8> {
    let generic = |p: &P| matches!(p, Gen | Vec | IVec | BVec | Mat);
    if t.params.iter().any(|p| *p == Gen) {
        1..=4
    } else if t.params.iter().any(generic) {
        2..=4
    } else {
        0..=0
    }
}

/// Whether any built-in function, in any stage, has this name.
pub fn is_builtin_name(name: &str) -> bool {
    BUILTINS.iter().any(|t| t.name == name)
}

/// The outcome of looking a call up among the built-ins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup {
    Found(BuiltinId),
    /// The overload exists only in the other stage (§8.7).
    WrongStage(BuiltinId, Stage),
    /// Built-ins of this name exist, but none takes these arguments.
    NoMatch,
    /// No built-in has this name.
    NoName,
}

/// The built-in `name(args)` resolves to in `stage`, with no extension
/// enabled.
pub fn resolve(stage: Stage, name: &str, args: &[Type]) -> Lookup {
    resolve_with(stage, false, name, args)
}

/// The built-in `name(args)` resolves to in `stage`; `derivatives` says
/// whether the shader enables `GL_OES_standard_derivatives`. Without it
/// the extension's functions do not exist, so a shader may declare its
/// own of their names.
pub fn resolve_with(stage: Stage, derivatives: bool, name: &str, args: &[Type]) -> Lookup {
    let mut named = false;
    let mut other_stage = None;
    for (i, t) in BUILTINS.iter().enumerate() {
        if t.name != name || (t.derivatives && !derivatives) {
            continue;
        }
        named = true;
        if t.params.len() != args.len() {
            continue;
        }
        for size in sizes(t) {
            if t.params
                .iter()
                .zip(args)
                .all(|(p, a)| instantiate(*p, size) == *a)
            {
                let id = BuiltinId(i as u32 * 8 + u32::from(size));
                match t.stage {
                    Some(s) if s != stage => other_stage = Some((id, s)),
                    _ => return Lookup::Found(id),
                }
            }
        }
    }
    match (named, other_stage) {
        (_, Some((id, s))) => Lookup::WrongStage(id, s),
        (true, None) => Lookup::NoMatch,
        (false, None) => Lookup::NoName,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution() {
        let v3 = Type::vector(Scalar::Float, 3);
        let Lookup::Found(id) = resolve(V, "mod", &[v3, Type::FLOAT]) else {
            panic!()
        };
        assert_eq!((id.template().name, id.size(), id.ret()), ("mod", 3, v3));
        assert_eq!(resolve(V, "mod", &[v3, Type::INT]), Lookup::NoMatch);
        assert_eq!(resolve(V, "dFdx", &[Type::FLOAT]), Lookup::NoName);
        let s = Type::of(Base::Sampler2D);
        let v2 = Type::vector(Scalar::Float, 2);
        assert!(matches!(
            resolve(V, "texture2D", &[s, v2, Type::FLOAT]),
            Lookup::WrongStage(_, Stage::Fragment)
        ));
        assert!(matches!(
            resolve(F, "texture2DLod", &[s, v2, Type::FLOAT]),
            Lookup::WrongStage(_, Stage::Vertex)
        ));
        let b2 = Type::vector(Scalar::Bool, 2);
        let Lookup::Found(any) = resolve(F, "any", &[b2]) else {
            panic!()
        };
        assert_eq!(any.ret(), Type::BOOL);
        assert!(is_builtin_name("textureCubeLod") && !is_builtin_name("texture"));
    }
}
