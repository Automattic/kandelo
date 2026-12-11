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
//!
//! Values are shared (`Arc<[Value]>`): a `const` variable's value is not
//! copied where it is named. `Arc` rather than `Rc`, so a compiled
//! shader is `Send`: kandelo-gl keeps it in driver state behind a lock
//! that threads share. Nested structures make large values from
//! little source (each level of `struct S1 { S0 a, b; }` doubles them),
//! so a value has at most [`MAX_CONSTANT_COMPONENTS`] components, and
//! the components folding creates in one shader are charged against
//! [`MAX_FOLDED_COMPONENTS`]. Both are implementation limits, reported as
//! errors that name them.

use alloc::format;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use crate::ast::{BinaryOp, Callee, Chain, Expr, ExprKind, Target, UnaryOp, VarId};
use crate::builtins::BuiltinId;
use crate::check::Checker;
use crate::source::SourceLoc;
use crate::types::{Base, Scalar, Type};

/// The most scalar components a constant value has: 256 `mat4`s. A larger
/// constant (only a structure can be one) is an error (implementation
/// limit).
pub const MAX_CONSTANT_COMPONENTS: u64 = 4096;

/// The most components constant folding creates in one shader (32 MiB of
/// values, far beyond any real shader's constants); folding past it is an
/// error (implementation limit).
pub const MAX_FOLDED_COMPONENTS: usize = 1 << 22;

/// A constant's components, shared.
pub type Values = Arc<[Value]>;

/// One component of a constant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value {
    Float(f32),
    Int(i32),
    /// GLSL ES 3.00's `uint`.
    Uint(u32),
    Bool(bool),
}

impl Value {
    pub fn as_int(self) -> Option<i32> {
        match self {
            Value::Int(v) => Some(v),
            _ => None,
        }
    }

    /// An int or uint component, as an index or array size wants it.
    pub fn as_integer(self) -> Option<i64> {
        match self {
            Value::Int(v) => Some(i64::from(v)),
            Value::Uint(v) => Some(i64::from(v)),
            _ => None,
        }
    }

    pub fn as_float(self) -> f32 {
        match self {
            Value::Float(v) => v,
            Value::Int(v) => v as f32,
            Value::Uint(v) => v as f32,
            Value::Bool(v) => f32::from(u8::from(v)),
        }
    }

    pub fn as_bool(self) -> bool {
        match self {
            Value::Float(v) => v != 0.0,
            Value::Int(v) => v != 0,
            Value::Uint(v) => v != 0,
            Value::Bool(v) => v,
        }
    }

    /// The scalar conversion constructors (§5.4.1): float to int or uint
    /// drops the fraction, int and uint convert to each other keeping the
    /// bit pattern (3.00 §5.4.1), zero converts to false, true to 1. A
    /// negative float's uint is undefined; it saturates to 0 here.
    pub fn convert(self, to: Scalar) -> Value {
        match to {
            Scalar::Float => Value::Float(self.as_float()),
            Scalar::Int => Value::Int(match self {
                Value::Float(v) => v as i32,
                Value::Int(v) => v,
                Value::Uint(v) => v as i32,
                Value::Bool(v) => i32::from(v),
            }),
            Scalar::Uint => Value::Uint(match self {
                Value::Float(v) => v as u32,
                Value::Int(v) => v as u32,
                Value::Uint(v) => v,
                Value::Bool(v) => u32::from(v),
            }),
            Scalar::Bool => Value::Bool(self.as_bool()),
        }
    }
}

fn int_div(a: i32, b: i32) -> i32 {
    if b == 0 { i32::MAX } else { a.wrapping_div(b) }
}

/// `a op b` for two components of one scalar type, or for a shift, of an
/// int or uint each. Results §5.9 leaves undefined (a shift by 32 or
/// more, a remainder of a negative operand or of zero) are some value.
fn arith(op: BinaryOp, a: Value, b: Value) -> Option<Value> {
    if matches!(op, BinaryOp::ShiftLeft | BinaryOp::ShiftRight) {
        let by = match b {
            Value::Int(y) => y as u32,
            Value::Uint(y) => y,
            _ => return None,
        };
        let left = op == BinaryOp::ShiftLeft;
        return Some(match a {
            Value::Int(x) => Value::Int(if left {
                x.wrapping_shl(by)
            } else {
                x.wrapping_shr(by)
            }),
            Value::Uint(x) => Value::Uint(if left {
                x.wrapping_shl(by)
            } else {
                x.wrapping_shr(by)
            }),
            _ => return None,
        });
    }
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
            BinaryOp::Modulo => x.checked_rem(y).unwrap_or(0),
            BinaryOp::BitAnd => x & y,
            BinaryOp::BitXor => x ^ y,
            BinaryOp::BitOr => x | y,
            _ => return None,
        }),
        (Value::Uint(x), Value::Uint(y)) => Value::Uint(match op {
            BinaryOp::Add => x.wrapping_add(y),
            BinaryOp::Subtract => x.wrapping_sub(y),
            BinaryOp::Multiply => x.wrapping_mul(y),
            // Division by zero is undefined (§5.9).
            BinaryOp::Divide => x.checked_div(y).unwrap_or(u32::MAX),
            BinaryOp::Modulo => x.checked_rem(y).unwrap_or(0),
            BinaryOp::BitAnd => x & y,
            BinaryOp::BitXor => x ^ y,
            BinaryOp::BitOr => x | y,
            _ => return None,
        }),
        _ => return None,
    })
}

fn compare(op: BinaryOp, a: Value, b: Value) -> Option<bool> {
    let ord = match (a, b) {
        (Value::Float(x), Value::Float(y)) => x.partial_cmp(&y),
        (Value::Int(x), Value::Int(y)) => Some(x.cmp(&y)),
        (Value::Uint(x), Value::Uint(y)) => Some(x.cmp(&y)),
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
                // Values are column-major: column `c`, row `r` of a
                // matrix of `rows` rows is at `c * rows + r`.
                (Base::Matrix(cols, rows), Base::Matrix(k, _)) => {
                    let (cols, rows, k) = (cols as usize, rows as usize, k as usize);
                    let mut out = Vec::with_capacity(k * rows);
                    for c in 0..k {
                        for r in 0..rows {
                            let s = (0..cols)
                                .map(|i| {
                                    lhs[i * rows + r].as_float() * rhs[c * cols + i].as_float()
                                })
                                .sum();
                            out.push(Value::Float(s));
                        }
                    }
                    Some(out)
                }
                (Base::Vector(..), Base::Matrix(cols, rows)) => {
                    // A row vector times a matrix: u[c] = dot(v, m[c]).
                    let (cols, rows) = (cols as usize, rows as usize);
                    Some(
                        (0..cols)
                            .map(|c| {
                                Value::Float(
                                    (0..rows)
                                        .map(|r| lhs[r].as_float() * rhs[c * rows + r].as_float())
                                        .sum(),
                                )
                            })
                            .collect(),
                    )
                }
                (Base::Matrix(cols, rows), Base::Vector(..)) => {
                    let (cols, rows) = (cols as usize, rows as usize);
                    Some(
                        (0..rows)
                            .map(|r| {
                                Value::Float(
                                    (0..cols)
                                        .map(|c| lhs[c * rows + r].as_float() * rhs[c].as_float())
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
pub fn construct(ty: Type, args: &[(Type, Values)]) -> Option<Vec<Value>> {
    let s = ty.scalar_type()?;
    let n = ty.components()? as usize;
    let first = args.first()?;
    if args.len() == 1 && first.1.len() == 1 && n > 1 {
        let v = first.1[0].convert(s);
        if let Base::Matrix(_, rows) = ty.base {
            let rows = rows as usize;
            let zero = Value::Float(0.0);
            return Some(
                (0..n)
                    .map(|i| if i % rows == i / rows { v } else { zero })
                    .collect(),
            );
        }
        return Some(vec![v; n]);
    }
    if let (Base::Matrix(cols, rows), [(at, av)]) = (ty.base, args) {
        if let Base::Matrix(kc, kr) = at.base {
            let (cols, rows, kc, kr) = (cols as usize, rows as usize, kc as usize, kr as usize);
            let mut out = Vec::with_capacity(cols * rows);
            for c in 0..cols {
                for r in 0..rows {
                    out.push(if c < kc && r < kr {
                        av[c * kr + r]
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
impl Checker<'_> {
    /// Charges `n` new components to the shader's folding budget
    /// ([`MAX_FOLDED_COMPONENTS`]). `None`, and one error, once it is
    /// spent.
    fn charge_fold(&mut self, n: usize, loc: SourceLoc) -> Option<()> {
        self.fold_spent = self.fold_spent.saturating_add(n);
        if self.fold_spent <= MAX_FOLDED_COMPONENTS {
            return Some(());
        }
        if !self.fold_exhausted {
            self.fold_exhausted = true;
            self.error(
                loc,
                format!(
                    "constant folding creates more than {MAX_FOLDED_COMPONENTS} components in \
                     this shader (implementation limit)"
                ),
            );
        }
        None
    }

    /// The value of the checked constant expression `e` (§5.10), or `None`
    /// if `e` is not one, or its value would have more than
    /// [`MAX_CONSTANT_COMPONENTS`] components.
    pub(crate) fn constant(&mut self, e: &Expr) -> Option<Values> {
        let ty = self.type_of(e);
        if ty.is_error()
            || self.fold_exhausted
            || self.types.components(ty) > MAX_CONSTANT_COMPONENTS
        {
            return None;
        }
        let made: Vec<Value> = match &e.kind {
            ExprKind::IntConstant(v) => vec![Value::Int(*v as i32)],
            ExprKind::UintConstant(v) => vec![Value::Uint(*v)],
            ExprKind::Length(base) => {
                vec![Value::Int(self.type_of(base).array? as i32)]
            }
            ExprKind::FloatConstant(v) => vec![Value::Float(*v)],
            ExprKind::BoolConstant(v) => vec![Value::Bool(*v)],
            ExprKind::Identifier(_, id) if *id != VarId::NONE => {
                return self.vars[id.0 as usize].value.clone();
            }
            ExprKind::Identifier(..) => return None,
            ExprKind::Index(base, index, _) => {
                let bt = self.type_of(base);
                let i = self.constant(index)?.first()?.as_int()?;
                let v = self.constant(base)?;
                // An array element, a matrix column or a vector
                // component.
                let width = if bt.is_array() {
                    self.types.components(bt.element()) as usize
                } else {
                    match bt.base {
                        Base::Matrix(_, rows) => rows as usize,
                        _ => 1,
                    }
                };
                let start = usize::try_from(i).ok()? * width;
                v.get(start..start + width)?.to_vec()
            }
            ExprKind::Field(base, name) => {
                let bt = self.type_of(base);
                let v = self.constant(base)?;
                match bt.base {
                    Base::Struct(id) => {
                        let (_, offset, field) = self.types.field(id, name.sym)?;
                        let n = self.types.components(field.ty);
                        let (start, end) =
                            (usize::try_from(offset).ok()?, usize::try_from(n).ok()?);
                        v.get(start..start.checked_add(end)?)?.to_vec()
                    }
                    _ => {
                        let text = &self.symbols[name.sym];
                        let sets: [&[u8]; 3] = [b"xyzw", b"rgba", b"stpq"];
                        text.bytes()
                            .map(|c| {
                                let i = sets.iter().find_map(|s| s.iter().position(|x| *x == c))?;
                                v.get(i).copied()
                            })
                            .collect::<Option<Vec<Value>>>()?
                    }
                }
            }
            ExprKind::Unary(op, operand) => {
                let v = self.constant(operand)?;
                match op {
                    UnaryOp::Plus => return Some(v),
                    UnaryOp::Minus => v
                        .iter()
                        .map(|c| match *c {
                            Value::Float(x) => Value::Float(-x),
                            Value::Int(x) => Value::Int(x.wrapping_neg()),
                            Value::Uint(x) => Value::Uint(x.wrapping_neg()),
                            b => b,
                        })
                        .collect(),
                    UnaryOp::Not => vec![Value::Bool(!v.first()?.as_bool())],
                    UnaryOp::BitNot => v
                        .iter()
                        .map(|c| match *c {
                            Value::Int(x) => Some(Value::Int(!x)),
                            Value::Uint(x) => Some(Value::Uint(!x)),
                            _ => None,
                        })
                        .collect::<Option<Vec<Value>>>()?,
                    _ => return None,
                }
            }
            ExprKind::Binary(chain) => return self.constant_chain(chain, e.loc),
            ExprKind::Conditional(c, a, b) => {
                let c = self.constant(c)?.first()?.as_bool();
                let (a, b) = (self.constant(a)?, self.constant(b)?);
                return Some(if c { a } else { b });
            }
            ExprKind::Comma(list) => {
                let mut last = None;
                for x in list {
                    last = Some(self.constant(x)?);
                }
                return last;
            }
            ExprKind::Call(call) => {
                let mut args = Vec::with_capacity(call.args.len());
                for a in &call.args {
                    args.push((self.type_of(a), self.constant(a)?));
                }
                match (call.target, call.callee) {
                    // Array and structure constructors lay their
                    // arguments' values out in order.
                    (Target::Constructor, _) if call.array_size.is_some() => {
                        args.iter().flat_map(|(_, v)| v.iter().copied()).collect()
                    }
                    (Target::Constructor, Callee::Constructor(_)) => construct(ty, &args)?,
                    (Target::Constructor, Callee::Name(_)) => {
                        args.iter().flat_map(|(_, v)| v.iter().copied()).collect()
                    }
                    (Target::Builtin(id), _) => {
                        let values: Vec<Values> = args.into_iter().map(|(_, v)| v).collect();
                        crate::fold_builtin::builtin(BuiltinId(id), &values)?
                    }
                    _ => return None,
                }
            }
            ExprKind::Assign(..) => return None,
        };
        self.charge_fold(made.len(), e.loc)?;
        Some(Arc::from(made))
    }

    fn constant_chain(&mut self, chain: &Chain, loc: SourceLoc) -> Option<Values> {
        let mut lt = self.type_of(&chain.first);
        let mut acc = self.constant(&chain.first)?;
        for link in &chain.rest {
            let rt = self.type_of(&link.operand);
            let rv = self.constant(&link.operand)?;
            let result = self.chain_result(lt, rt, link.op);
            let v = binary(link.op, lt, &acc, rt, &rv, result)?;
            // `==` and `!=` make one bool but compare every component of
            // their operands, so they cost the larger operand's size.
            let work = match link.op {
                BinaryOp::Equal | BinaryOp::NotEqual => acc.len().max(rv.len()),
                _ => v.len(),
            };
            self.charge_fold(work, loc)?;
            acc = Arc::from(v);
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
