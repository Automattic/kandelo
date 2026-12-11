//! The built-in functions of GLSL ES 1.00.17 Chapter 8 and GLSL ES
//! 3.00.6 Chapter 8.
//!
//! The table holds each function as the chapters write it: a template
//! over a generic type (`genType` and its int, uint and bool forms, the
//! vector types of the relational functions, the matrix types, or the
//! `g` prefix of the sampler types), plus the concrete forms. A call
//! resolves to one instantiation, which a
//! [`Target::Builtin`](crate::ast::Target::Builtin) records as
//! [`BuiltinId`]: the template's index and the instantiation's code.
//!
//! Resolution is an exact match on the argument types, with no
//! conversion (§6.1). Each template says which language versions have
//! it: GLSL ES 3.00 drops 1.00's `texture2D` family for `texture` and its
//! relatives, and makes the derivative functions core. The stage
//! restrictions are part of the table: the forms with `bias` exist only
//! in the fragment language, 1.00's `Lod` forms only in the vertex
//! language.
//!
//! In GLSL ES 1.00 the derivative functions belong to
//! `GL_OES_standard_derivatives` and exist only while the shader enables
//! the extension ([`resolve_with`]).

use crate::types::{Dim, Sampler, Scalar, Type};
use crate::{Stage, Version};

/// A parameter or return type of a template.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum P {
    /// genType, genIType, genUType, genBType: a float, int, uint or bool
    /// scalar or vector of the instantiated size (1 to 4).
    Gen,
    GenI,
    GenU,
    GenB,
    /// vec, ivec, uvec or bvec of the instantiated size (2 to 4).
    Vec,
    IVec,
    UVec,
    BVec,
    Float,
    Int,
    Uint,
    Bool,
    Vec2,
    Vec3,
    Vec4,
    IVec2,
    IVec3,
    /// The instantiated matrix shape: `Mat` is C columns by R rows,
    /// `MatT` its transpose; `RowsVec` has R components (a column of
    /// `Mat`) and `ColsVec` C (a row).
    Mat,
    MatT,
    RowsVec,
    ColsVec,
    /// A square matrix of the instantiated size (2 to 4).
    SqMat,
    /// The `g` prefix (§8.8): a sampler of this dimension, and the gvec4
    /// it returns, of float, int or uint by the instantiation.
    GSampler(Dim),
    GVec4,
    /// One sampler type.
    S(Sampler),
}

/// The language versions a template belongs to.
const V1: u8 = 1;
const V3: u8 = 2;

/// One function of Chapter 8, possibly generic.
#[derive(Clone, Copy, Debug)]
pub struct Template {
    pub name: &'static str,
    pub ret: P,
    pub params: &'static [P],
    /// The only stage that has it, for the stage-restricted forms.
    pub stage: Option<Stage>,
    /// In GLSL ES 1.00, it belongs to `GL_OES_standard_derivatives`.
    pub derivatives: bool,
    /// The versions that have it ([`V1`], [`V3`]).
    versions: u8,
    /// Bit `i` set: parameter `i` is an `out` parameter.
    pub out: u8,
    /// The parameter that must be a constant expression in the texel
    /// offset range (§8.8's `offset`).
    pub offset: Option<u8>,
    /// Its last parameter is a level-of-detail `bias` (§8.8).
    pub bias: bool,
}

impl Template {
    const fn new(name: &'static str, ret: P, params: &'static [P]) -> Template {
        Template {
            name,
            ret,
            params,
            stage: None,
            derivatives: false,
            versions: V1 | V3,
            out: 0,
            offset: None,
            bias: false,
        }
    }

    /// GLSL ES 1.00 only.
    const fn v1(mut self) -> Template {
        self.versions = V1;
        self
    }

    /// GLSL ES 3.00 only.
    const fn v3(mut self) -> Template {
        self.versions = V3;
        self
    }

    const fn only(mut self, stage: Stage) -> Template {
        self.stage = Some(stage);
        self
    }

    /// The fragment-only form with a trailing `bias`.
    const fn bias(mut self) -> Template {
        self.bias = true;
        self.only(Stage::Fragment)
    }

    const fn out(mut self, param: u8) -> Template {
        self.out |= 1 << param;
        self
    }

    const fn offset(mut self, param: u8) -> Template {
        self.offset = Some(param);
        self
    }

    pub fn in_version(&self, version: Version) -> bool {
        let bit = match version {
            Version::V100 => V1,
            Version::V300 => V3,
        };
        self.versions & bit != 0
    }

    /// A texture lookup (§8.7 of 1.00, §8.8 of 3.00): never a constant
    /// expression.
    pub fn is_texture(&self) -> bool {
        self.name.starts_with("texture") || self.name.starts_with("texel")
    }

    /// Whether parameter `i` is an `out` parameter.
    pub fn is_out(&self, i: usize) -> bool {
        i < 8 && self.out & (1 << i) != 0
    }
}

/// One instantiation: `template * 16 + code`, the code as [`codes`]
/// describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltinId(pub u32);

impl BuiltinId {
    pub fn template(self) -> &'static Template {
        &BUILTINS[(self.0 / 16) as usize]
    }

    /// The instantiation's code: a size for the generic scalar, vector
    /// and square-matrix templates, a matrix shape ([`shape`]) for the
    /// matrix templates, a component type (0 float, 1 int, 2 uint) for
    /// the `g` sampler templates, and 0 for a function with no generic
    /// parameter.
    pub fn code(self) -> u8 {
        (self.0 % 16) as u8
    }

    pub fn ret(self) -> Type {
        instantiate(self.template().ret, self.code())
    }

    /// The parameter types of this instantiation.
    pub fn param(self, i: usize) -> Type {
        instantiate(self.template().params[i], self.code())
    }
}

const fn t(name: &'static str, ret: P, params: &'static [P]) -> Template {
    Template::new(name, ret, params)
}

use P::*;

const V: Stage = Stage::Vertex;
const F: Stage = Stage::Fragment;

const S2D: P = GSampler(Dim::D2);
const S3D: P = GSampler(Dim::D3);
const SCUBE: P = GSampler(Dim::Cube);
const SARRAY: P = GSampler(Dim::D2Array);
const SHADOW2D: P = S(Sampler::new(Dim::D2, Scalar::Float, true));
const SHADOWCUBE: P = S(Sampler::new(Dim::Cube, Scalar::Float, true));
const SHADOWARRAY: P = S(Sampler::new(Dim::D2Array, Scalar::Float, true));

pub static BUILTINS: &[Template] = &[
    // Angle and trigonometry (§8.1).
    t("radians", Gen, &[Gen]),
    t("degrees", Gen, &[Gen]),
    t("sin", Gen, &[Gen]),
    t("cos", Gen, &[Gen]),
    t("tan", Gen, &[Gen]),
    t("asin", Gen, &[Gen]),
    t("acos", Gen, &[Gen]),
    t("atan", Gen, &[Gen, Gen]),
    t("atan", Gen, &[Gen]),
    t("sinh", Gen, &[Gen]).v3(),
    t("cosh", Gen, &[Gen]).v3(),
    t("tanh", Gen, &[Gen]).v3(),
    t("asinh", Gen, &[Gen]).v3(),
    t("acosh", Gen, &[Gen]).v3(),
    t("atanh", Gen, &[Gen]).v3(),
    // Exponential (§8.2).
    t("pow", Gen, &[Gen, Gen]),
    t("exp", Gen, &[Gen]),
    t("log", Gen, &[Gen]),
    t("exp2", Gen, &[Gen]),
    t("log2", Gen, &[Gen]),
    t("sqrt", Gen, &[Gen]),
    t("inversesqrt", Gen, &[Gen]),
    // Common (§8.3).
    t("abs", Gen, &[Gen]),
    t("abs", GenI, &[GenI]).v3(),
    t("sign", Gen, &[Gen]),
    t("sign", GenI, &[GenI]).v3(),
    t("floor", Gen, &[Gen]),
    t("trunc", Gen, &[Gen]).v3(),
    t("round", Gen, &[Gen]).v3(),
    t("roundEven", Gen, &[Gen]).v3(),
    t("ceil", Gen, &[Gen]),
    t("fract", Gen, &[Gen]),
    t("mod", Gen, &[Gen, Float]),
    t("mod", Gen, &[Gen, Gen]),
    t("modf", Gen, &[Gen, Gen]).v3().out(1),
    t("min", Gen, &[Gen, Gen]),
    t("min", Gen, &[Gen, Float]),
    t("min", GenI, &[GenI, GenI]).v3(),
    t("min", GenI, &[GenI, Int]).v3(),
    t("min", GenU, &[GenU, GenU]).v3(),
    t("min", GenU, &[GenU, Uint]).v3(),
    t("max", Gen, &[Gen, Gen]),
    t("max", Gen, &[Gen, Float]),
    t("max", GenI, &[GenI, GenI]).v3(),
    t("max", GenI, &[GenI, Int]).v3(),
    t("max", GenU, &[GenU, GenU]).v3(),
    t("max", GenU, &[GenU, Uint]).v3(),
    t("clamp", Gen, &[Gen, Gen, Gen]),
    t("clamp", Gen, &[Gen, Float, Float]),
    t("clamp", GenI, &[GenI, GenI, GenI]).v3(),
    t("clamp", GenI, &[GenI, Int, Int]).v3(),
    t("clamp", GenU, &[GenU, GenU, GenU]).v3(),
    t("clamp", GenU, &[GenU, Uint, Uint]).v3(),
    t("mix", Gen, &[Gen, Gen, Gen]),
    t("mix", Gen, &[Gen, Gen, Float]),
    t("mix", Gen, &[Gen, Gen, GenB]).v3(),
    t("step", Gen, &[Gen, Gen]),
    t("step", Gen, &[Float, Gen]),
    t("smoothstep", Gen, &[Gen, Gen, Gen]),
    t("smoothstep", Gen, &[Float, Float, Gen]),
    t("isnan", GenB, &[Gen]).v3(),
    t("isinf", GenB, &[Gen]).v3(),
    t("floatBitsToInt", GenI, &[Gen]).v3(),
    t("floatBitsToUint", GenU, &[Gen]).v3(),
    t("intBitsToFloat", Gen, &[GenI]).v3(),
    t("uintBitsToFloat", Gen, &[GenU]).v3(),
    // Floating-point pack and unpack (§8.4 of 3.00).
    t("packSnorm2x16", Uint, &[Vec2]).v3(),
    t("unpackSnorm2x16", Vec2, &[Uint]).v3(),
    t("packUnorm2x16", Uint, &[Vec2]).v3(),
    t("unpackUnorm2x16", Vec2, &[Uint]).v3(),
    t("packHalf2x16", Uint, &[Vec2]).v3(),
    t("unpackHalf2x16", Vec2, &[Uint]).v3(),
    // Geometric.
    t("length", Float, &[Gen]),
    t("distance", Float, &[Gen, Gen]),
    t("dot", Float, &[Gen, Gen]),
    t("cross", Vec3, &[Vec3, Vec3]),
    t("normalize", Gen, &[Gen]),
    t("faceforward", Gen, &[Gen, Gen, Gen]),
    t("reflect", Gen, &[Gen, Gen]),
    t("refract", Gen, &[Gen, Gen, Float]),
    // Matrix. A GLSL ES 1.00 shader has only square matrices.
    t("matrixCompMult", Mat, &[Mat, Mat]),
    t("outerProduct", Mat, &[RowsVec, ColsVec]).v3(),
    t("transpose", MatT, &[Mat]).v3(),
    t("determinant", Float, &[SqMat]).v3(),
    t("inverse", SqMat, &[SqMat]).v3(),
    // Vector relational.
    t("lessThan", BVec, &[Vec, Vec]),
    t("lessThan", BVec, &[IVec, IVec]),
    t("lessThan", BVec, &[UVec, UVec]).v3(),
    t("lessThanEqual", BVec, &[Vec, Vec]),
    t("lessThanEqual", BVec, &[IVec, IVec]),
    t("lessThanEqual", BVec, &[UVec, UVec]).v3(),
    t("greaterThan", BVec, &[Vec, Vec]),
    t("greaterThan", BVec, &[IVec, IVec]),
    t("greaterThan", BVec, &[UVec, UVec]).v3(),
    t("greaterThanEqual", BVec, &[Vec, Vec]),
    t("greaterThanEqual", BVec, &[IVec, IVec]),
    t("greaterThanEqual", BVec, &[UVec, UVec]).v3(),
    t("equal", BVec, &[Vec, Vec]),
    t("equal", BVec, &[IVec, IVec]),
    t("equal", BVec, &[UVec, UVec]).v3(),
    t("equal", BVec, &[BVec, BVec]),
    t("notEqual", BVec, &[Vec, Vec]),
    t("notEqual", BVec, &[IVec, IVec]),
    t("notEqual", BVec, &[UVec, UVec]).v3(),
    t("notEqual", BVec, &[BVec, BVec]),
    t("any", Bool, &[BVec]),
    t("all", Bool, &[BVec]),
    t("not", BVec, &[BVec]),
    // GLSL ES 1.00's texture lookups (§8.7).
    t("texture2D", Vec4, &[S(Sampler::S2D), Vec2]).v1(),
    t("texture2D", Vec4, &[S(Sampler::S2D), Vec2, Float])
        .v1()
        .bias(),
    t("texture2DProj", Vec4, &[S(Sampler::S2D), Vec3]).v1(),
    t("texture2DProj", Vec4, &[S(Sampler::S2D), Vec3, Float])
        .v1()
        .bias(),
    t("texture2DProj", Vec4, &[S(Sampler::S2D), Vec4]).v1(),
    t("texture2DProj", Vec4, &[S(Sampler::S2D), Vec4, Float])
        .v1()
        .bias(),
    t("texture2DLod", Vec4, &[S(Sampler::S2D), Vec2, Float])
        .v1()
        .only(V),
    t("texture2DProjLod", Vec4, &[S(Sampler::S2D), Vec3, Float])
        .v1()
        .only(V),
    t("texture2DProjLod", Vec4, &[S(Sampler::S2D), Vec4, Float])
        .v1()
        .only(V),
    // GL_OES_EGL_image_external's changes to §8.7: the three without bias
    // or LOD, in both languages. The type exists only where the extension
    // is enabled, so these resolve only there.
    t("texture2D", Vec4, &[S(Sampler::EXTERNAL), Vec2]).v1(),
    t("texture2DProj", Vec4, &[S(Sampler::EXTERNAL), Vec3]).v1(),
    t("texture2DProj", Vec4, &[S(Sampler::EXTERNAL), Vec4]).v1(),
    t("textureCube", Vec4, &[S(Sampler::CUBE), Vec3]).v1(),
    t("textureCube", Vec4, &[S(Sampler::CUBE), Vec3, Float])
        .v1()
        .bias(),
    t("textureCubeLod", Vec4, &[S(Sampler::CUBE), Vec3, Float])
        .v1()
        .only(V),
    // GLSL ES 3.00's texture lookups (§8.8).
    t("textureSize", IVec2, &[S2D, Int]).v3(),
    t("textureSize", IVec3, &[S3D, Int]).v3(),
    t("textureSize", IVec2, &[SCUBE, Int]).v3(),
    t("textureSize", IVec2, &[SHADOW2D, Int]).v3(),
    t("textureSize", IVec2, &[SHADOWCUBE, Int]).v3(),
    t("textureSize", IVec3, &[SARRAY, Int]).v3(),
    t("textureSize", IVec3, &[SHADOWARRAY, Int]).v3(),
    t("texture", GVec4, &[S2D, Vec2]).v3(),
    t("texture", GVec4, &[S2D, Vec2, Float]).v3().bias(),
    t("texture", GVec4, &[S3D, Vec3]).v3(),
    t("texture", GVec4, &[S3D, Vec3, Float]).v3().bias(),
    t("texture", GVec4, &[SCUBE, Vec3]).v3(),
    t("texture", GVec4, &[SCUBE, Vec3, Float]).v3().bias(),
    t("texture", Float, &[SHADOW2D, Vec3]).v3(),
    t("texture", Float, &[SHADOW2D, Vec3, Float]).v3().bias(),
    t("texture", Float, &[SHADOWCUBE, Vec4]).v3(),
    t("texture", Float, &[SHADOWCUBE, Vec4, Float]).v3().bias(),
    t("texture", GVec4, &[SARRAY, Vec3]).v3(),
    t("texture", GVec4, &[SARRAY, Vec3, Float]).v3().bias(),
    t("texture", Float, &[SHADOWARRAY, Vec4]).v3(),
    t("textureProj", GVec4, &[S2D, Vec3]).v3(),
    t("textureProj", GVec4, &[S2D, Vec3, Float]).v3().bias(),
    t("textureProj", GVec4, &[S2D, Vec4]).v3(),
    t("textureProj", GVec4, &[S2D, Vec4, Float]).v3().bias(),
    t("textureProj", GVec4, &[S3D, Vec4]).v3(),
    t("textureProj", GVec4, &[S3D, Vec4, Float]).v3().bias(),
    t("textureProj", Float, &[SHADOW2D, Vec4]).v3(),
    t("textureProj", Float, &[SHADOW2D, Vec4, Float])
        .v3()
        .bias(),
    t("textureLod", GVec4, &[S2D, Vec2, Float]).v3(),
    t("textureLod", GVec4, &[S3D, Vec3, Float]).v3(),
    t("textureLod", GVec4, &[SCUBE, Vec3, Float]).v3(),
    t("textureLod", Float, &[SHADOW2D, Vec3, Float]).v3(),
    t("textureLod", GVec4, &[SARRAY, Vec3, Float]).v3(),
    t("textureOffset", GVec4, &[S2D, Vec2, IVec2])
        .v3()
        .offset(2),
    t("textureOffset", GVec4, &[S2D, Vec2, IVec2, Float])
        .v3()
        .offset(2)
        .bias(),
    t("textureOffset", GVec4, &[S3D, Vec3, IVec3])
        .v3()
        .offset(2),
    t("textureOffset", GVec4, &[S3D, Vec3, IVec3, Float])
        .v3()
        .offset(2)
        .bias(),
    t("textureOffset", Float, &[SHADOW2D, Vec3, IVec2])
        .v3()
        .offset(2),
    t("textureOffset", Float, &[SHADOW2D, Vec3, IVec2, Float])
        .v3()
        .offset(2)
        .bias(),
    t("textureOffset", GVec4, &[SARRAY, Vec3, IVec2])
        .v3()
        .offset(2),
    t("textureOffset", GVec4, &[SARRAY, Vec3, IVec2, Float])
        .v3()
        .offset(2)
        .bias(),
    t("texelFetch", GVec4, &[S2D, IVec2, Int]).v3(),
    t("texelFetch", GVec4, &[S3D, IVec3, Int]).v3(),
    t("texelFetch", GVec4, &[SARRAY, IVec3, Int]).v3(),
    t("texelFetchOffset", GVec4, &[S2D, IVec2, Int, IVec2])
        .v3()
        .offset(3),
    t("texelFetchOffset", GVec4, &[S3D, IVec3, Int, IVec3])
        .v3()
        .offset(3),
    t("texelFetchOffset", GVec4, &[SARRAY, IVec3, Int, IVec2])
        .v3()
        .offset(3),
    t("textureProjOffset", GVec4, &[S2D, Vec3, IVec2])
        .v3()
        .offset(2),
    t("textureProjOffset", GVec4, &[S2D, Vec3, IVec2, Float])
        .v3()
        .offset(2)
        .bias(),
    t("textureProjOffset", GVec4, &[S2D, Vec4, IVec2])
        .v3()
        .offset(2),
    t("textureProjOffset", GVec4, &[S2D, Vec4, IVec2, Float])
        .v3()
        .offset(2)
        .bias(),
    t("textureProjOffset", GVec4, &[S3D, Vec4, IVec3])
        .v3()
        .offset(2),
    t("textureProjOffset", GVec4, &[S3D, Vec4, IVec3, Float])
        .v3()
        .offset(2)
        .bias(),
    t("textureProjOffset", Float, &[SHADOW2D, Vec4, IVec2])
        .v3()
        .offset(2),
    t("textureProjOffset", Float, &[SHADOW2D, Vec4, IVec2, Float])
        .v3()
        .offset(2)
        .bias(),
    t("textureLodOffset", GVec4, &[S2D, Vec2, Float, IVec2])
        .v3()
        .offset(3),
    t("textureLodOffset", GVec4, &[S3D, Vec3, Float, IVec3])
        .v3()
        .offset(3),
    t("textureLodOffset", Float, &[SHADOW2D, Vec3, Float, IVec2])
        .v3()
        .offset(3),
    t("textureLodOffset", GVec4, &[SARRAY, Vec3, Float, IVec2])
        .v3()
        .offset(3),
    t("textureProjLod", GVec4, &[S2D, Vec3, Float]).v3(),
    t("textureProjLod", GVec4, &[S2D, Vec4, Float]).v3(),
    t("textureProjLod", GVec4, &[S3D, Vec4, Float]).v3(),
    t("textureProjLod", Float, &[SHADOW2D, Vec4, Float]).v3(),
    t("textureProjLodOffset", GVec4, &[S2D, Vec3, Float, IVec2])
        .v3()
        .offset(3),
    t("textureProjLodOffset", GVec4, &[S2D, Vec4, Float, IVec2])
        .v3()
        .offset(3),
    t("textureProjLodOffset", GVec4, &[S3D, Vec4, Float, IVec3])
        .v3()
        .offset(3),
    t(
        "textureProjLodOffset",
        Float,
        &[SHADOW2D, Vec4, Float, IVec2],
    )
    .v3()
    .offset(3),
    t("textureGrad", GVec4, &[S2D, Vec2, Vec2, Vec2]).v3(),
    t("textureGrad", GVec4, &[S3D, Vec3, Vec3, Vec3]).v3(),
    t("textureGrad", GVec4, &[SCUBE, Vec3, Vec3, Vec3]).v3(),
    t("textureGrad", Float, &[SHADOW2D, Vec3, Vec2, Vec2]).v3(),
    t("textureGrad", Float, &[SHADOWCUBE, Vec4, Vec3, Vec3]).v3(),
    t("textureGrad", GVec4, &[SARRAY, Vec3, Vec2, Vec2]).v3(),
    t("textureGrad", Float, &[SHADOWARRAY, Vec4, Vec2, Vec2]).v3(),
    t("textureGradOffset", GVec4, &[S2D, Vec2, Vec2, Vec2, IVec2])
        .v3()
        .offset(4),
    t("textureGradOffset", GVec4, &[S3D, Vec3, Vec3, Vec3, IVec3])
        .v3()
        .offset(4),
    t(
        "textureGradOffset",
        Float,
        &[SHADOW2D, Vec3, Vec2, Vec2, IVec2],
    )
    .v3()
    .offset(4),
    t(
        "textureGradOffset",
        GVec4,
        &[SARRAY, Vec3, Vec2, Vec2, IVec2],
    )
    .v3()
    .offset(4),
    t(
        "textureGradOffset",
        Float,
        &[SHADOWARRAY, Vec4, Vec2, Vec2, IVec2],
    )
    .v3()
    .offset(4),
    t("textureProjGrad", GVec4, &[S2D, Vec3, Vec2, Vec2]).v3(),
    t("textureProjGrad", GVec4, &[S2D, Vec4, Vec2, Vec2]).v3(),
    t("textureProjGrad", GVec4, &[S3D, Vec4, Vec3, Vec3]).v3(),
    t("textureProjGrad", Float, &[SHADOW2D, Vec4, Vec2, Vec2]).v3(),
    t(
        "textureProjGradOffset",
        GVec4,
        &[S2D, Vec3, Vec2, Vec2, IVec2],
    )
    .v3()
    .offset(4),
    t(
        "textureProjGradOffset",
        GVec4,
        &[S2D, Vec4, Vec2, Vec2, IVec2],
    )
    .v3()
    .offset(4),
    t(
        "textureProjGradOffset",
        GVec4,
        &[S3D, Vec4, Vec3, Vec3, IVec3],
    )
    .v3()
    .offset(4),
    t(
        "textureProjGradOffset",
        Float,
        &[SHADOW2D, Vec4, Vec2, Vec2, IVec2],
    )
    .v3()
    .offset(4),
    // Derivatives: GL_OES_standard_derivatives in 1.00 (§8.8 of 1.00's
    // extension), core in 3.00 (§8.9); fragment only in both.
    derivative("dFdx").v1(),
    derivative("dFdy").v1(),
    derivative("fwidth").v1(),
    t("dFdx", Gen, &[Gen]).v3().only(F),
    t("dFdy", Gen, &[Gen]).v3().only(F),
    t("fwidth", Gen, &[Gen]).v3().only(F),
];

/// A function of `GL_OES_standard_derivatives`: fragment-only.
const fn derivative(name: &'static str) -> Template {
    let mut t = Template::new(name, Gen, &[Gen]).only(F);
    t.derivatives = true;
    t
}

/// The scalar of a `g` instantiation code.
fn g_scalar(code: u8) -> Scalar {
    match code {
        1 => Scalar::Int,
        2 => Scalar::Uint,
        _ => Scalar::Float,
    }
}

/// The matrix shape (columns, rows) of a matrix instantiation code, 1
/// to 9: `1 + (columns - 2) * 3 + (rows - 2)`.
pub fn shape(code: u8) -> (u8, u8) {
    let c = code.saturating_sub(1);
    (2 + c / 3, 2 + c % 3)
}

/// The concrete type of `p` at instantiation `code`.
pub fn instantiate(p: P, code: u8) -> Type {
    let (cols, rows) = shape(code);
    match p {
        Gen | Vec => Type::vector(Scalar::Float, code),
        GenI | IVec => Type::vector(Scalar::Int, code),
        GenU | UVec => Type::vector(Scalar::Uint, code),
        GenB | BVec => Type::vector(Scalar::Bool, code),
        Float => Type::FLOAT,
        Int => Type::INT,
        Uint => Type::UINT,
        Bool => Type::BOOL,
        Vec2 => Type::vector(Scalar::Float, 2),
        Vec3 => Type::vector(Scalar::Float, 3),
        Vec4 => Type::vector(Scalar::Float, 4),
        IVec2 => Type::vector(Scalar::Int, 2),
        IVec3 => Type::vector(Scalar::Int, 3),
        Mat => Type::matrix_of(cols, rows),
        MatT => Type::matrix_of(rows, cols),
        RowsVec => Type::vector(Scalar::Float, rows),
        ColsVec => Type::vector(Scalar::Float, cols),
        SqMat => Type::matrix(code),
        GSampler(dim) => Type::sampler(Sampler::new(dim, g_scalar(code), false)),
        GVec4 => Type::vector(g_scalar(code), 4),
        S(s) => Type::sampler(s),
    }
}

/// The instantiation codes a template takes.
fn codes(t: &Template) -> core::ops::RangeInclusive<u8> {
    let has = |f: fn(&P) -> bool| t.params.iter().any(f);
    if has(|p| matches!(p, Gen | GenI | GenU | GenB)) {
        1..=4
    } else if has(|p| matches!(p, Mat | MatT | RowsVec | ColsVec)) {
        1..=9
    } else if has(|p| matches!(p, Vec | IVec | UVec | BVec | SqMat)) {
        2..=4
    } else if has(|p| matches!(p, GSampler(_))) {
        0..=2
    } else {
        0..=0
    }
}

/// Whether a built-in function of `version` and `stage` has this name.
/// In GLSL ES 3.00 a shader may neither redefine nor overload one
/// (§6.1).
pub fn is_builtin_name(version: Version, stage: Stage, name: &str) -> bool {
    BUILTINS
        .iter()
        .any(|t| t.name == name && t.in_version(version) && t.stage.is_none_or(|s| s == stage))
}

/// The outcome of looking a call up among the built-ins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup {
    Found(BuiltinId),
    /// The overload exists only in the other stage.
    WrongStage(BuiltinId, Stage),
    /// Built-ins of this name exist, but none takes these arguments.
    NoMatch,
    /// No built-in has this name.
    NoName,
}

/// The built-in `name(args)` resolves to in a GLSL ES 1.00 shader of
/// `stage`, with no extension enabled.
pub fn resolve(stage: Stage, name: &str, args: &[Type]) -> Lookup {
    resolve_with(Version::V100, stage, false, name, args)
}

/// The built-in `name(args)` resolves to in a shader of `version` and
/// `stage`; `derivatives` says whether a GLSL ES 1.00 shader enables
/// `GL_OES_standard_derivatives`. Without it the extension's functions
/// do not exist, so a shader may declare its own of their names.
pub fn resolve_with(
    version: Version,
    stage: Stage,
    derivatives: bool,
    name: &str,
    args: &[Type],
) -> Lookup {
    let mut named = false;
    let mut other_stage = None;
    for (i, t) in BUILTINS.iter().enumerate() {
        if t.name != name || !t.in_version(version) || (t.derivatives && !derivatives) {
            continue;
        }
        named = true;
        if t.params.len() != args.len() {
            continue;
        }
        for code in codes(t) {
            if t.params
                .iter()
                .zip(args)
                .all(|(p, a)| instantiate(*p, code) == *a)
            {
                let id = BuiltinId(i as u32 * 16 + u32::from(code));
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
        assert_eq!((id.template().name, id.code(), id.ret()), ("mod", 3, v3));
        assert_eq!(resolve(V, "mod", &[v3, Type::INT]), Lookup::NoMatch);
        assert_eq!(resolve(V, "dFdx", &[Type::FLOAT]), Lookup::NoName);
        let s = Type::sampler(Sampler::S2D);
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
        assert!(is_builtin_name(Version::V100, V, "textureCubeLod"));
        assert!(!is_builtin_name(Version::V100, V, "texture"));
        // 1.00's integer forms do not exist.
        assert_eq!(resolve(V, "min", &[Type::INT, Type::INT]), Lookup::NoMatch);
    }

    #[test]
    fn resolution_of_3_00() {
        let r = |stage, name, args: &[Type]| resolve_with(Version::V300, stage, false, name, args);
        assert!(!is_builtin_name(Version::V300, V, "texture2D"));
        assert!(is_builtin_name(Version::V300, F, "dFdx"));
        assert!(!is_builtin_name(Version::V300, V, "dFdx"));
        let Lookup::Found(id) = r(V, "min", &[Type::UINT, Type::UINT]) else {
            panic!()
        };
        assert_eq!(id.ret(), Type::UINT);
        // outerProduct(vec3 c, vec2 r) is a mat2x3: 2 columns of 3 rows.
        let (v2, v3) = (
            Type::vector(Scalar::Float, 2),
            Type::vector(Scalar::Float, 3),
        );
        let Lookup::Found(id) = r(V, "outerProduct", &[v3, v2]) else {
            panic!()
        };
        assert_eq!(id.ret(), Type::matrix_of(2, 3));
        let Lookup::Found(id) = r(V, "transpose", &[Type::matrix_of(2, 3)]) else {
            panic!()
        };
        assert_eq!(id.ret(), Type::matrix_of(3, 2));
        assert_eq!(r(V, "inverse", &[Type::matrix_of(2, 3)]), Lookup::NoMatch);
        let isampler = Type::sampler(Sampler::new(Dim::D2, Scalar::Int, false));
        let Lookup::Found(id) = r(V, "texture", &[isampler, v2]) else {
            panic!()
        };
        assert_eq!(id.ret(), Type::vector(Scalar::Int, 4));
        assert!(matches!(
            r(V, "texture", &[isampler, v2, Type::FLOAT]),
            Lookup::WrongStage(_, Stage::Fragment)
        ));
        let cube = Type::sampler(Sampler::CUBE);
        assert_eq!(
            r(
                F,
                "texelFetch",
                &[cube, Type::vector(Scalar::Int, 3), Type::INT]
            ),
            Lookup::NoMatch
        );
        let shadow = Type::sampler(Sampler::new(Dim::D2, Scalar::Float, true));
        let Lookup::Found(id) = r(F, "texture", &[shadow, v3]) else {
            panic!()
        };
        assert_eq!(id.ret(), Type::FLOAT);
    }
}
