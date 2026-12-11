//! Built-in function calls as constant expressions (GLSL ES 1.00.17
//! §5.10, GLSL ES 3.00.6 §4.3.3): every built-in except the texture
//! lookups, and `modf`, whose `out` argument is not a value, folds when
//! its arguments are constant. The derivatives are no exception: a
//! constant argument folds to zero.
//!
//! Float math is IEEE `f32` evaluated by `libm`, as [`crate::fold`]
//! describes; int math wraps at 32 bits. Where Chapter 8 leaves a result
//! to the implementation (`round` of a half, an argument out of a
//! function's domain), the result is `libm`'s.

use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::builtins::{BuiltinId, shape};
use crate::fold::{Value, Values};

/// The value of `id` called with these constant arguments, or `None`
/// when the call is not a constant expression.
pub fn builtin(id: BuiltinId, args: &[Values]) -> Option<Vec<Value>> {
    use libm::*;
    let t = id.template();
    if t.is_texture() || t.out != 0 {
        return None;
    }
    // A component-wise function's width is its widest argument's: a
    // scalar argument (`min(v, 0.5)`, `step(0.5, v)`) applies to every
    // component.
    let n = args.iter().map(|a| a.len()).max().unwrap_or(0);
    let c = |a: usize, i: usize| -> Value {
        let v = &args[a];
        if v.len() == 1 { v[0] } else { v[i] }
    };
    let f = |a: usize, i: usize| c(a, i).as_float();
    let map =
        |g: &dyn Fn(usize) -> Option<Value>| -> Option<Vec<Value>> { (0..n).map(g).collect() };
    let map1 = |g: fn(f32) -> f32| map(&|i| Some(Value::Float(g(f(0, i)))));
    let map2 = |g: fn(f32, f32) -> f32| map(&|i| Some(Value::Float(g(f(0, i), f(1, i)))));
    let map3 =
        |g: fn(f32, f32, f32) -> f32| map(&|i| Some(Value::Float(g(f(0, i), f(1, i), f(2, i)))));
    let dot = |a: usize, b: usize| -> f32 { (0..n).map(|i| f(a, i) * f(b, i)).sum() };
    let scalar = |v: Value| Some(vec![v]);
    // A comparison with a NaN is false.
    let rel = |g: fn(Ordering) -> bool| {
        map(&|i| {
            let ord = match (c(0, i), c(1, i)) {
                (Value::Float(x), Value::Float(y)) => x.partial_cmp(&y),
                (a, b) => Some(order(a, b)?),
            };
            Some(Value::Bool(ord.is_some_and(g)))
        })
    };
    match t.name {
        "radians" => map1(|x| x * (core::f32::consts::PI / 180.0)),
        "degrees" => map1(|x| x * (180.0 / core::f32::consts::PI)),
        "sin" => map1(sinf),
        "cos" => map1(cosf),
        "tan" => map1(tanf),
        "asin" => map1(asinf),
        "acos" => map1(acosf),
        "atan" if args.len() == 2 => map2(atan2f),
        "atan" => map1(atanf),
        "sinh" => map1(sinhf),
        "cosh" => map1(coshf),
        "tanh" => map1(tanhf),
        "asinh" => map1(asinhf),
        "acosh" => map1(acoshf),
        "atanh" => map1(atanhf),
        "pow" => map2(powf),
        "exp" => map1(expf),
        "log" => map1(logf),
        "exp2" => map1(exp2f),
        "log2" => map1(log2f),
        "sqrt" => map1(sqrtf),
        "inversesqrt" => map1(|x| 1.0 / sqrtf(x)),
        "abs" => map(&|i| {
            Some(match c(0, i) {
                Value::Int(v) => Value::Int(v.wrapping_abs()),
                v => Value::Float(fabsf(v.as_float())),
            })
        }),
        "sign" => map(&|i| {
            Some(match c(0, i) {
                Value::Int(v) => Value::Int(v.signum()),
                v => {
                    let x = v.as_float();
                    Value::Float(if x > 0.0 {
                        1.0
                    } else if x < 0.0 {
                        -1.0
                    } else {
                        0.0
                    })
                }
            })
        }),
        "floor" => map1(floorf),
        "trunc" => map1(truncf),
        "round" => map1(roundf),
        "roundEven" => map1(rintf),
        "ceil" => map1(ceilf),
        "fract" => map1(|x| x - floorf(x)),
        "mod" => map2(|x, y| x - y * floorf(x / y)),
        "min" => map(&|i| Some(min(c(0, i), c(1, i))?)),
        "max" => map(&|i| Some(max(c(0, i), c(1, i))?)),
        "clamp" => map(&|i| min(max(c(0, i), c(1, i))?, c(2, i))),
        "mix" => map(&|i| {
            Some(match c(2, i) {
                Value::Bool(pick) => {
                    if pick {
                        c(1, i)
                    } else {
                        c(0, i)
                    }
                }
                a => {
                    let a = a.as_float();
                    Value::Float(f(0, i) * (1.0 - a) + f(1, i) * a)
                }
            })
        }),
        "step" => map2(|edge, x| if x < edge { 0.0 } else { 1.0 }),
        "smoothstep" => map3(|e0, e1, x| {
            let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        }),
        "isnan" => map(&|i| Some(Value::Bool(f(0, i).is_nan()))),
        "isinf" => map(&|i| Some(Value::Bool(f(0, i).is_infinite()))),
        "floatBitsToInt" => map(&|i| Some(Value::Int(f(0, i).to_bits() as i32))),
        "floatBitsToUint" => map(&|i| Some(Value::Uint(f(0, i).to_bits()))),
        "intBitsToFloat" | "uintBitsToFloat" => map(&|i| {
            let bits = match c(0, i) {
                Value::Int(v) => v as u32,
                Value::Uint(v) => v,
                _ => return None,
            };
            Some(Value::Float(f32::from_bits(bits)))
        }),
        "packSnorm2x16" => pack(args, |x| roundf(x.clamp(-1.0, 1.0) * 32767.0) as i16 as u16),
        "packUnorm2x16" => pack(args, |x| roundf(x.clamp(0.0, 1.0) * 65535.0) as u16),
        "packHalf2x16" => pack(args, half_bits),
        "unpackSnorm2x16" => unpack(args, |h| (f32::from(h as i16) / 32767.0).clamp(-1.0, 1.0)),
        "unpackUnorm2x16" => unpack(args, |h| f32::from(h) / 65535.0),
        "unpackHalf2x16" => unpack(args, half_value),
        "length" => scalar(Value::Float(sqrtf(dot(0, 0)))),
        "distance" => {
            let d: f32 = (0..n)
                .map(|i| (f(0, i) - f(1, i)) * (f(0, i) - f(1, i)))
                .sum();
            scalar(Value::Float(sqrtf(d)))
        }
        "dot" => scalar(Value::Float(dot(0, 1))),
        "cross" => {
            let (x, y) = (|i| f(0, i), |i| f(1, i));
            Some(vec![
                Value::Float(x(1) * y(2) - y(1) * x(2)),
                Value::Float(x(2) * y(0) - y(2) * x(0)),
                Value::Float(x(0) * y(1) - y(0) * x(1)),
            ])
        }
        "normalize" => {
            let len = sqrtf(dot(0, 0));
            map(&|i| Some(Value::Float(f(0, i) / len)))
        }
        "faceforward" => {
            let flip = dot(2, 1) < 0.0;
            map(&|i| Some(Value::Float(if flip { f(0, i) } else { -f(0, i) })))
        }
        "reflect" => {
            let d = dot(1, 0);
            map(&|i| Some(Value::Float(f(0, i) - 2.0 * d * f(1, i))))
        }
        "refract" => {
            let eta = args[2][0].as_float();
            let d = dot(1, 0);
            let k = 1.0 - eta * eta * (1.0 - d * d);
            map(&|i| {
                Some(Value::Float(if k < 0.0 {
                    0.0
                } else {
                    eta * f(0, i) - (eta * d + sqrtf(k)) * f(1, i)
                }))
            })
        }
        "matrixCompMult" => map(&|i| Some(Value::Float(f(0, i) * f(1, i)))),
        "outerProduct" => {
            // c (rows components) times r (columns), column by column.
            let (col, row) = (&args[0], &args[1]);
            let mut out = Vec::with_capacity(col.len() * row.len());
            for r in row.iter() {
                for c in col.iter() {
                    out.push(Value::Float(c.as_float() * r.as_float()));
                }
            }
            Some(out)
        }
        "transpose" => {
            let (cols, rows) = shape(id.code());
            let (cols, rows) = (usize::from(cols), usize::from(rows));
            let m = &args[0];
            let mut out = Vec::with_capacity(cols * rows);
            for i in 0..rows {
                for j in 0..cols {
                    out.push(m[j * rows + i]);
                }
            }
            Some(out)
        }
        "determinant" => {
            let m: Vec<f32> = args[0].iter().map(|v| v.as_float()).collect();
            scalar(Value::Float(determinant(&m, usize::from(id.code()))))
        }
        "inverse" => {
            let size = usize::from(id.code());
            let m: Vec<f32> = args[0].iter().map(|v| v.as_float()).collect();
            let det = determinant(&m, size);
            let mut out = vec![Value::Float(0.0); size * size];
            for r in 0..size {
                for col in 0..size {
                    // inverse(r, col) = cofactor(col, r) / det, stored
                    // column by column.
                    let sign = if (r + col) % 2 == 0 { 1.0 } else { -1.0 };
                    let minor = minor(&m, size, col, r);
                    out[col * size + r] = Value::Float(sign * determinant(&minor, size - 1) / det);
                }
            }
            Some(out)
        }
        "lessThan" => rel(|o| o.is_lt()),
        "lessThanEqual" => rel(|o| o.is_le()),
        "greaterThan" => rel(|o| o.is_gt()),
        "greaterThanEqual" => rel(|o| o.is_ge()),
        "equal" => map(&|i| Some(Value::Bool(c(0, i) == c(1, i)))),
        "notEqual" => map(&|i| Some(Value::Bool(c(0, i) != c(1, i)))),
        "any" => scalar(Value::Bool(args[0].iter().any(|v| v.as_bool()))),
        "all" => scalar(Value::Bool(args[0].iter().all(|v| v.as_bool()))),
        "not" => map(&|i| Some(Value::Bool(!c(0, i).as_bool()))),
        // A constant is the same at every fragment, so its rate of
        // change in x, in y, and in both is zero.
        "dFdx" | "dFdy" | "fwidth" => map(&|_| Some(Value::Float(0.0))),
        _ => None,
    }
}

/// How two components of one scalar type compare, a NaN as equal to
/// anything: `min` and `max` then return their first argument, as their
/// definitions in §8.3 do.
fn order(a: Value, b: Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Float(x), Value::Float(y)) => Some(x.partial_cmp(&y).unwrap_or(Ordering::Equal)),
        (Value::Int(x), Value::Int(y)) => Some(x.cmp(&y)),
        (Value::Uint(x), Value::Uint(y)) => Some(x.cmp(&y)),
        _ => None,
    }
}

/// `min(x, y)`: "y < x ? y : x" (§8.3).
fn min(x: Value, y: Value) -> Option<Value> {
    Some(if order(y, x)?.is_lt() { y } else { x })
}

/// `max(x, y)`: "x < y ? y : x" (§8.3).
fn max(x: Value, y: Value) -> Option<Value> {
    Some(if order(x, y)?.is_lt() { y } else { x })
}

/// The 2x16 packing functions (§8.4): the first component in the low
/// 16 bits.
fn pack(args: &[Values], g: fn(f32) -> u16) -> Option<Vec<Value>> {
    let v = &args[0];
    let (lo, hi) = (g(v[0].as_float()), g(v[1].as_float()));
    Some(vec![Value::Uint(u32::from(lo) | (u32::from(hi) << 16))])
}

fn unpack(args: &[Values], g: fn(u16) -> f32) -> Option<Vec<Value>> {
    let Value::Uint(p) = args[0][0] else {
        return None;
    };
    Some(vec![
        Value::Float(g(p as u16)),
        Value::Float(g((p >> 16) as u16)),
    ])
}

/// `x` as an IEEE half-precision float, rounded to nearest even; past
/// the largest half, infinity.
fn half_bits(x: f32) -> u16 {
    let bits = x.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let man = bits & 0x7f_ffff;
    if exp == 0xff {
        return sign | 0x7c00 | if man != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    let round = |value: u32, rem: u32, mid: u32| {
        value + u32::from(rem > mid || (rem == mid && value & 1 == 1))
    };
    if e <= 0 {
        // A half subnormal, in units of 2^-24.
        if e < -10 {
            return sign;
        }
        let m = man | 0x80_0000;
        let shift = (14 - e) as u32;
        let value = round(m >> shift, m & ((1 << shift) - 1), 1 << (shift - 1));
        return sign | value as u16;
    }
    // Rounding up may carry into the exponent, to infinity at the top.
    let value = round(((e as u32) << 10) | (man >> 13), man & 0x1fff, 0x1000);
    sign | value as u16
}

/// The IEEE half-precision float with these bits.
fn half_value(h: u16) -> f32 {
    let sign = u32::from(h & 0x8000) << 16;
    let e = u32::from((h >> 10) & 0x1f);
    let m = u32::from(h & 0x3ff);
    let magnitude = match e {
        0 => {
            let v = (m as f32) * libm::exp2f(-24.0);
            return if sign != 0 { -v } else { v };
        }
        31 => 0x7f80_0000 | (m << 13),
        _ => ((e + 127 - 15) << 23) | (m << 13),
    };
    f32::from_bits(sign | magnitude)
}

/// The square matrix `m` of `size` without row `row` and column `col`,
/// column by column.
fn minor(m: &[f32], size: usize, row: usize, col: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity((size - 1) * (size - 1));
    for c in (0..size).filter(|&c| c != col) {
        for r in (0..size).filter(|&r| r != row) {
            out.push(m[c * size + r]);
        }
    }
    out
}

/// The determinant of the square matrix `m` of `size` (column by
/// column), by cofactor expansion along the first column.
fn determinant(m: &[f32], size: usize) -> f32 {
    match size {
        0 => 1.0,
        1 => m[0],
        2 => m[0] * m[3] - m[2] * m[1],
        _ => (0..size)
            .map(|r| {
                let sign = if r % 2 == 0 { 1.0 } else { -1.0 };
                sign * m[r] * determinant(&minor(m, size, r, 0), size - 1)
            })
            .sum(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats() {
        for (x, bits) in [
            (0.0f32, 0x0000u16),
            (-0.0, 0x8000),
            (1.0, 0x3c00),
            (-2.0, 0xc000),
            (65504.0, 0x7bff),
            (65520.0, 0x7c00),
            (5.960_464_5e-8, 0x0001),
            (0.333_333_34, 0x3555),
        ] {
            assert_eq!(half_bits(x), bits, "{x}");
        }
        assert_eq!(half_value(0x3c00), 1.0);
        assert_eq!(half_value(0xc000), -2.0);
        assert_eq!(half_value(0x0001), 5.960_464_5e-8);
        assert_eq!(half_value(0x8001), -5.960_464_5e-8);
        assert!(half_value(0x7c00).is_infinite());
    }

    #[test]
    fn matrices() {
        // Column by column: [[2, 1], [7, 4]] has determinant 1.
        let m = [2.0, 1.0, 7.0, 4.0];
        assert_eq!(determinant(&m, 2), 1.0);
        let m3 = [2.0, 0.0, 0.0, 0.0, 3.0, 0.0, 0.0, 0.0, 4.0];
        assert_eq!(determinant(&m3, 3), 24.0);
    }
}
