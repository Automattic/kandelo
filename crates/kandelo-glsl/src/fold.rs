//! Constant expressions and their values (GLSL ES 1.00.17 §4.3.2, §5.10).
//!
//! A constant expression is a literal, a `const` variable (not a
//! parameter), an operator applied to constant expressions (including a
//! component of a constant vector or matrix, or a field of a constant
//! structure), a constructor of constant arguments, or a built-in
//! function other than a texture lookup called with constant arguments
//! (§5.10, issue 10.11). User functions, uniforms, attributes and
//! varyings never are, and neither are arrays (§4.3.2).
//!
//! [`Checker::constant`] folds a checked expression to its value, or
//! returns `None` when it is not a constant expression. A value is its
//! components in order: a matrix's column by column (§4.1.6), a
//! structure's fields in declaration order.
//!
//! Arithmetic follows the shader's rules, not the host's: float math is
//! IEEE `f32` (the highp format) with the built-ins evaluated by `libm`;
//! int math wraps at 32 bits, and integer division by zero, whose result
//! §5.9 leaves unspecified ("must not lead to the interruption or
//! termination of processing", §4.1.4), yields `i32::MAX`. Constant
//! expressions evaluate the same way wherever they appear (§4.6.3).
//!
//! Folding recurses as the tree does: nesting is bounded by the parser,
//! and operator chains are folded left to right without recursion.

use alloc::vec;
use alloc::vec::Vec;

use crate::ast::{BinaryOp, Callee, Chain, Expr, ExprKind, Target, UnaryOp, VarId};
use crate::builtins::BuiltinId;
use crate::check::Checker;
use crate::types::{Base, Scalar, Type, TypeTable};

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

    pub fn as_float(self) -> f32 {
        match self {
            Value::Float(v) => v,
            Value::Int(v) => v as f32,
            Value::Bool(v) => f32::from(u8::from(v)),
        }
    }

    pub fn as_bool(self) -> bool {
        match self {
            Value::Float(v) => v != 0.0,
            Value::Int(v) => v != 0,
            Value::Bool(v) => v,
        }
    }

    /// The scalar conversion constructors (§5.4.1): float to int drops
    /// the fraction, zero converts to false, true to 1.
    pub fn convert(self, to: Scalar) -> Value {
        match to {
            Scalar::Float => Value::Float(self.as_float()),
            Scalar::Int => Value::Int(match self {
                Value::Float(v) => v as i32,
                Value::Int(v) => v,
                Value::Bool(v) => i32::from(v),
            }),
            Scalar::Bool => Value::Bool(self.as_bool()),
        }
    }
}

/// The number of components of a value of type `ty`.
pub fn component_count(types: &TypeTable, ty: Type) -> usize {
    let one = match ty.base {
        Base::Struct(id) => types
            .get_struct(id)
            .fields
            .iter()
            .map(|f| component_count(types, f.ty))
            .sum(),
        _ => ty.element().components().unwrap_or(0) as usize,
    };
    one * ty.array.unwrap_or(1) as usize
}

fn int_div(a: i32, b: i32) -> i32 {
    if b == 0 { i32::MAX } else { a.wrapping_div(b) }
}

/// `a op b` for two components of one scalar type.
fn arith(op: BinaryOp, a: Value, b: Value) -> Option<Value> {
    Some(match (a, b) {
        (Value::Float(x), Value::Float(y)) => Value::Float(match op {
            BinaryOp::Add => x + y,
            BinaryOp::Subtract => x - y,
            BinaryOp::Multiply => x * y,
            BinaryOp::Divide => x / y,
            _ => return None,
        }),
        (Value::Int(x), Value::Int(y)) => Value::Int(match op {
            BinaryOp::Add => x.wrapping_add(y),
            BinaryOp::Subtract => x.wrapping_sub(y),
            BinaryOp::Multiply => x.wrapping_mul(y),
            BinaryOp::Divide => int_div(x, y),
            _ => return None,
        }),
        _ => return None,
    })
}

fn compare(op: BinaryOp, a: Value, b: Value) -> Option<bool> {
    let ord = match (a, b) {
        (Value::Float(x), Value::Float(y)) => x.partial_cmp(&y),
        (Value::Int(x), Value::Int(y)) => Some(x.cmp(&y)),
        _ => return None,
    };
    use core::cmp::Ordering::*;
    Some(match (op, ord) {
        (BinaryOp::Less, Some(Less)) => true,
        (BinaryOp::Greater, Some(Greater)) => true,
        (BinaryOp::LessEqual, Some(Less | Equal)) => true,
        (BinaryOp::GreaterEqual, Some(Greater | Equal)) => true,
        _ => false,
    })
}

/// `lhs op rhs` for checked operand types and their values; `result` is
/// the checked result type.
pub fn binary(
    op: BinaryOp,
    lt: Type,
    lhs: &[Value],
    rt: Type,
    rhs: &[Value],
    result: Type,
) -> Option<Vec<Value>> {
    match op {
        BinaryOp::LogicalAnd => Some(vec![Value::Bool(lhs[0].as_bool() && rhs[0].as_bool())]),
        BinaryOp::LogicalOr => Some(vec![Value::Bool(lhs[0].as_bool() || rhs[0].as_bool())]),
        BinaryOp::LogicalXor => Some(vec![Value::Bool(lhs[0].as_bool() != rhs[0].as_bool())]),
        BinaryOp::Equal | BinaryOp::NotEqual => {
            let same = lhs.len() == rhs.len() && lhs.iter().zip(rhs).all(|(a, b)| a == b);
            Some(vec![Value::Bool(same == (op == BinaryOp::Equal))])
        }
        BinaryOp::Less | BinaryOp::Greater | BinaryOp::LessEqual | BinaryOp::GreaterEqual => {
            Some(vec![Value::Bool(compare(op, lhs[0], rhs[0])?)])
        }
        BinaryOp::Multiply if lt.is_matrix() || rt.is_matrix() => {
            match (lt.base, rt.base) {
                (Base::Matrix(n), Base::Matrix(_)) => {
                    let n = n as usize;
                    let mut out = Vec::with_capacity(n * n);
                    for c in 0..n {
                        for r in 0..n {
                            let s = (0..n)
                                .map(|k| lhs[k * n + r].as_float() * rhs[c * n + k].as_float())
                                .sum();
                            out.push(Value::Float(s));
                        }
                    }
                    Some(out)
                }
                (Base::Vector(_, n), Base::Matrix(_)) => {
                    // A row vector times a matrix: u[i] = dot(v, m[i]).
                    let n = n as usize;
                    Some(
                        (0..n)
                            .map(|i| {
                                Value::Float(
                                    (0..n)
                                        .map(|k| lhs[k].as_float() * rhs[i * n + k].as_float())
                                        .sum(),
                                )
                            })
                            .collect(),
                    )
                }
                (Base::Matrix(n), Base::Vector(..)) => {
                    let n = n as usize;
                    Some(
                        (0..n)
                            .map(|r| {
                                Value::Float(
                                    (0..n)
                                        .map(|c| lhs[c * n + r].as_float() * rhs[c].as_float())
                                        .sum(),
                                )
                            })
                            .collect(),
                    )
                }
                _ => componentwise(op, lhs, rhs, result),
            }
        }
        _ => componentwise(op, lhs, rhs, result),
    }
}

/// An arithmetic operator applied component by component, a scalar
/// operand replicated (§5.9, §5.11).
fn componentwise(op: BinaryOp, lhs: &[Value], rhs: &[Value], result: Type) -> Option<Vec<Value>> {
    let n = result.components()? as usize;
    let at = |v: &[Value], i: usize| if v.len() == 1 { v[0] } else { v[i] };
    (0..n).map(|i| arith(op, at(lhs, i), at(rhs, i))).collect()
}

/// A basic type's constructor applied to constant arguments (§5.4.1,
/// §5.4.2).
pub fn construct(ty: Type, args: &[(Type, Vec<Value>)]) -> Option<Vec<Value>> {
    let s = ty.scalar_type()?;
    let n = ty.components()? as usize;
    let first = args.first()?;
    if args.len() == 1 && first.1.len() == 1 && n > 1 {
        let v = first.1[0].convert(s);
        if let Base::Matrix(m) = ty.base {
            let m = m as usize;
            let zero = Value::Float(0.0);
            return Some(
                (0..n)
                    .map(|i| if i % m == i / m { v } else { zero })
                    .collect(),
            );
        }
        return Some(vec![v; n]);
    }
    if let (Base::Matrix(m), [(at, av)]) = (ty.base, args) {
        if let Base::Matrix(k) = at.base {
            let (m, k) = (m as usize, k as usize);
            let mut out = Vec::with_capacity(m * m);
            for c in 0..m {
                for r in 0..m {
                    out.push(if c < k && r < k {
                        av[c * k + r]
                    } else {
                        Value::Float(if c == r { 1.0 } else { 0.0 })
                    });
                }
            }
            return Some(out);
        }
    }
    let all: Vec<Value> = args
        .iter()
        .flat_map(|(_, v)| v.iter())
        .take(n)
        .map(|v| v.convert(s))
        .collect();
    (all.len() == n).then_some(all)
}

/// A built-in function of §8.1–§8.6 applied to constant arguments.
/// Texture lookups are not constant (§5.10).
pub fn builtin(id: BuiltinId, args: &[Vec<Value>]) -> Option<Vec<Value>> {
    use libm::*;
    let t = id.template();
    let n = usize::from(id.size()).max(1);
    let f = |a: usize, i: usize| -> f32 {
        let v = &args[a];
        if v.len() == 1 {
            v[0].as_float()
        } else {
            v[i].as_float()
        }
    };
    let map1 =
        |g: fn(f32) -> f32| -> Vec<Value> { (0..n).map(|i| Value::Float(g(f(0, i)))).collect() };
    let map2 = |g: fn(f32, f32) -> f32| -> Vec<Value> {
        (0..n).map(|i| Value::Float(g(f(0, i), f(1, i)))).collect()
    };
    let map3 = |g: fn(f32, f32, f32) -> f32| -> Vec<Value> {
        (0..n)
            .map(|i| Value::Float(g(f(0, i), f(1, i), f(2, i))))
            .collect()
    };
    let dot = |a: usize, b: usize| -> f32 { (0..n).map(|i| f(a, i) * f(b, i)).sum() };
    let scalar = |v: f32| Some(vec![Value::Float(v)]);
    let rel = |g: fn(core::cmp::Ordering) -> bool| -> Option<Vec<Value>> {
        args[0]
            .iter()
            .zip(&args[1])
            .map(|(a, b)| {
                let ord = match (a, b) {
                    (Value::Float(x), Value::Float(y)) => x.partial_cmp(y),
                    (Value::Int(x), Value::Int(y)) => Some(x.cmp(y)),
                    _ => None,
                };
                Some(Value::Bool(ord.is_some_and(g)))
            })
            .collect()
    };
    Some(match t.name {
        "radians" => map1(|x| x * (core::f32::consts::PI / 180.0)),
        "degrees" => map1(|x| x * (180.0 / core::f32::consts::PI)),
        "sin" => map1(sinf),
        "cos" => map1(cosf),
        "tan" => map1(tanf),
        "asin" => map1(asinf),
        "acos" => map1(acosf),
        "atan" if args.len() == 2 => map2(atan2f),
        "atan" => map1(atanf),
        "pow" => map2(powf),
        "exp" => map1(expf),
        "log" => map1(logf),
        "exp2" => map1(exp2f),
        "log2" => map1(log2f),
        "sqrt" => map1(sqrtf),
        "inversesqrt" => map1(|x| 1.0 / sqrtf(x)),
        "abs" => map1(fabsf),
        "sign" => map1(|x| {
            if x > 0.0 {
                1.0
            } else if x < 0.0 {
                -1.0
            } else {
                0.0
            }
        }),
        "floor" => map1(floorf),
        "ceil" => map1(ceilf),
        "fract" => map1(|x| x - floorf(x)),
        "mod" => map2(|x, y| x - y * floorf(x / y)),
        "min" => map2(|x, y| if y < x { y } else { x }),
        "max" => map2(|x, y| if x < y { y } else { x }),
        "clamp" => map3(|x, lo, hi| {
            let m = if lo > x { lo } else { x };
            if hi < m { hi } else { m }
        }),
        "mix" => map3(|x, y, a| x * (1.0 - a) + y * a),
        "step" => map2(|edge, x| if x < edge { 0.0 } else { 1.0 }),
        "smoothstep" => map3(|e0, e1, x| {
            let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        }),
        "length" => return scalar(sqrtf(dot(0, 0))),
        "distance" => {
            let d: f32 = (0..n)
                .map(|i| (f(0, i) - f(1, i)) * (f(0, i) - f(1, i)))
                .sum();
            return scalar(sqrtf(d));
        }
        "dot" => return scalar(dot(0, 1)),
        "cross" => {
            let (x, y) = (|i| f(0, i), |i| f(1, i));
            vec![
                Value::Float(x(1) * y(2) - y(1) * x(2)),
                Value::Float(x(2) * y(0) - y(2) * x(0)),
                Value::Float(x(0) * y(1) - y(0) * x(1)),
            ]
        }
        "normalize" => {
            let len = sqrtf(dot(0, 0));
            (0..n).map(|i| Value::Float(f(0, i) / len)).collect()
        }
        "faceforward" => {
            let flip = dot(2, 1) < 0.0;
            (0..n)
                .map(|i| Value::Float(if flip { f(0, i) } else { -f(0, i) }))
                .collect()
        }
        "reflect" => {
            let d = dot(1, 0);
            (0..n)
                .map(|i| Value::Float(f(0, i) - 2.0 * d * f(1, i)))
                .collect()
        }
        "refract" => {
            let eta = args[2][0].as_float();
            let d = dot(1, 0);
            let k = 1.0 - eta * eta * (1.0 - d * d);
            (0..n)
                .map(|i| {
                    Value::Float(if k < 0.0 {
                        0.0
                    } else {
                        eta * f(0, i) - (eta * d + sqrtf(k)) * f(1, i)
                    })
                })
                .collect()
        }
        "matrixCompMult" => args[0]
            .iter()
            .zip(&args[1])
            .map(|(a, b)| Value::Float(a.as_float() * b.as_float()))
            .collect(),
        "lessThan" => return rel(|o| o.is_lt()),
        "lessThanEqual" => return rel(|o| o.is_le()),
        "greaterThan" => return rel(|o| o.is_gt()),
        "greaterThanEqual" => return rel(|o| o.is_ge()),
        "equal" => args[0]
            .iter()
            .zip(&args[1])
            .map(|(a, b)| Value::Bool(a == b))
            .collect(),
        "notEqual" => args[0]
            .iter()
            .zip(&args[1])
            .map(|(a, b)| Value::Bool(a != b))
            .collect(),
        "any" => vec![Value::Bool(args[0].iter().any(|v| v.as_bool()))],
        "all" => vec![Value::Bool(args[0].iter().all(|v| v.as_bool()))],
        "not" => args[0].iter().map(|v| Value::Bool(!v.as_bool())).collect(),
        _ => return None,
    })
}

impl Checker<'_> {
    /// The value of the checked constant expression `e` (§5.10), or `None`
    /// if `e` is not one.
    pub(crate) fn constant(&mut self, e: &Expr) -> Option<Vec<Value>> {
        let ty = self.type_of(e);
        if ty.is_error() {
            return None;
        }
        match &e.kind {
            ExprKind::IntConstant(v) => Some(vec![Value::Int(*v as i32)]),
            ExprKind::FloatConstant(v) => Some(vec![Value::Float(*v)]),
            ExprKind::BoolConstant(v) => Some(vec![Value::Bool(*v)]),
            ExprKind::Identifier(_, id) if *id != VarId::NONE => {
                self.vars[id.0 as usize].value.clone()
            }
            ExprKind::Identifier(..) => None,
            ExprKind::Index(base, index) => {
                let bt = self.type_of(base);
                let i = self.constant(index)?.first()?.as_int()?;
                let v = self.constant(base)?;
                let width = match bt.base {
                    Base::Matrix(n) => n as usize,
                    _ => 1,
                };
                let start = usize::try_from(i).ok()? * width;
                v.get(start..start + width).map(<[Value]>::to_vec)
            }
            ExprKind::Field(base, name) => {
                let bt = self.type_of(base);
                let v = self.constant(base)?;
                match bt.base {
                    Base::Struct(id) => {
                        let mut offset = 0;
                        for f in &self.types.get_struct(id).fields {
                            let n = component_count(&self.types, f.ty);
                            if f.name == name.sym {
                                return v.get(offset..offset + n).map(<[Value]>::to_vec);
                            }
                            offset += n;
                        }
                        None
                    }
                    _ => {
                        let text = &self.symbols[name.sym];
                        let sets: [&[u8]; 3] = [b"xyzw", b"rgba", b"stpq"];
                        text.bytes()
                            .map(|c| {
                                let i = sets.iter().find_map(|s| s.iter().position(|x| *x == c))?;
                                v.get(i).copied()
                            })
                            .collect()
                    }
                }
            }
            ExprKind::Unary(op, operand) => {
                let v = self.constant(operand)?;
                match op {
                    UnaryOp::Plus => Some(v),
                    UnaryOp::Minus => Some(
                        v.into_iter()
                            .map(|c| match c {
                                Value::Float(x) => Value::Float(-x),
                                Value::Int(x) => Value::Int(x.wrapping_neg()),
                                b => b,
                            })
                            .collect(),
                    ),
                    UnaryOp::Not => Some(vec![Value::Bool(!v.first()?.as_bool())]),
                    _ => None,
                }
            }
            ExprKind::Binary(chain) => self.constant_chain(chain),
            ExprKind::Conditional(c, a, b) => {
                let c = self.constant(c)?.first()?.as_bool();
                let (a, b) = (self.constant(a)?, self.constant(b)?);
                Some(if c { a } else { b })
            }
            ExprKind::Comma(list) => {
                let mut last = None;
                for x in list {
                    last = Some(self.constant(x)?);
                }
                last
            }
            ExprKind::Call(call) => {
                let mut args = Vec::with_capacity(call.args.len());
                for a in &call.args {
                    args.push((self.type_of(a), self.constant(a)?));
                }
                match (call.target, call.callee) {
                    (Target::Constructor, Callee::Constructor(_)) => construct(ty, &args),
                    (Target::Constructor, Callee::Name(_)) => {
                        Some(args.into_iter().flat_map(|(_, v)| v).collect())
                    }
                    (Target::Builtin(id), _) => {
                        let values: Vec<Vec<Value>> = args.into_iter().map(|(_, v)| v).collect();
                        builtin(BuiltinId(id), &values)
                    }
                    _ => None,
                }
            }
            ExprKind::Assign(..) => None,
        }
    }

    fn constant_chain(&mut self, chain: &Chain) -> Option<Vec<Value>> {
        let mut lt = self.type_of(&chain.first);
        let mut acc = self.constant(&chain.first)?;
        for link in &chain.rest {
            let rt = self.type_of(&link.operand);
            let rv = self.constant(&link.operand)?;
            let result = self.chain_result(lt, rt, link.op);
            acc = binary(link.op, lt, &acc, rt, &rv, result)?;
            lt = result;
        }
        Some(acc)
    }

    /// The type of `lt op rt`, for operands that already checked.
    fn chain_result(&self, lt: Type, rt: Type, op: BinaryOp) -> Type {
        use BinaryOp::*;
        match op {
            Less | Greater | LessEqual | GreaterEqual | Equal | NotEqual | LogicalAnd
            | LogicalOr | LogicalXor => Type::BOOL,
            _ if lt == rt => lt,
            _ if lt.is_scalar() => rt,
            _ if rt.is_scalar() => lt,
            _ => match (lt.base, rt.base) {
                (Base::Vector(_, n), _) | (_, Base::Vector(_, n)) => Type::vector(Scalar::Float, n),
                _ => lt,
            },
        }
    }
}
