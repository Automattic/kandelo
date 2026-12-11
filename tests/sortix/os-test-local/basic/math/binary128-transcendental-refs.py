#!/usr/bin/env python3
"""Print the case table for binary128-transcendental.c.

Inputs are exact binary128 values. Each reference is the exact result
computed with Python's decimal module at 120 significant digits and
rounded to the nearest binary128 value (ties to even). Run with
`python3 binary128-transcendental-refs.py` and paste the output into the
cases[] table.
"""
from decimal import Decimal as D, getcontext
from fractions import Fraction as F
import math

getcontext().prec = 120


def dec(fr):
    fr = F(fr)
    return D(fr.numerator) / D(fr.denominator)


def frac(d):
    return F(d)


def pi():
    getcontext().prec += 10

    def atan_inv(n):
        x = D(1) / n
        x2 = x * x
        s, t, k = D(0), x, 1
        while True:
            term = t / k
            if term == 0 or abs(term) < D(10) ** -(getcontext().prec + 5):
                break
            s += term if (k // 2) % 2 == 0 else -term
            t *= x2
            k += 2
        return s
    r = 16 * atan_inv(5) - 4 * atan_inv(239)
    getcontext().prec -= 10
    return +r


PI = pi()
LN2 = D(2).ln()
LN10 = D(10).ln()


def to_b128_hex(v):
    """Round Decimal/Fraction v to nearest binary128, return C hex literal."""
    q = F(v)
    if q == 0:
        return '0x0p+0L'
    sign = '-' if q < 0 else ''
    q = abs(q)
    e = math.floor(math.log2(q.numerator) - math.log2(q.denominator))
    while F(2) ** e > q:
        e -= 1
    while F(2) ** (e + 1) <= q:
        e += 1
    emin = -16382
    if e < emin:
        e = emin  # subnormal: fixed quantum
    scale = F(2) ** (112 - e)
    m = q * scale
    n = m.numerator // m.denominator
    rem = m - n
    if rem > F(1, 2) or (rem == F(1, 2) and n % 2 == 1):
        n += 1
    if n == 2 ** 113:
        n //= 2
        e += 1
    # n * 2**(e-112)
    return '%s0x%xp%+dL' % (sign, n, e - 112)


def erf(x):
    x = dec(x)
    s, term, n = D(0), x, 0
    while True:
        t = term / (2 * n + 1)
        if abs(t) < D(10) ** -110:
            break
        s += t
        n += 1
        term = -term * x * x / n
    return 2 / PI.sqrt() * s


def gamma_half_int(x):
    """Gamma at an integer or half-integer x."""
    x = F(x)
    if x.denominator == 1:
        assert x > 0
        r = D(1)
        for k in range(1, int(x)):
            r *= k
        return r
    assert x.denominator == 2
    # Gamma(1/2) = sqrt(pi); recur.
    g = PI.sqrt()
    cur = F(1, 2)
    while cur < x:
        g *= dec(cur)
        cur += 1
    while cur > x:
        cur -= 1
        g /= dec(cur)
    return g


cases = []


def add(fn, args, ref):
    cases.append((fn, args, ref))


def h(x):
    return to_b128_hex(F(x))


ONE_PLUS = F(1) + F(1, 2 ** 30)

for x in [F(1), F(1, 2), F(-13, 4), F(43, 4), F(2001, 2), F(-11000), F(1, 2 ** 20), F(11356)]:
    add('expl', [x], dec(x).exp())
for x in [F(1, 2 ** 33), F(1, 8), F(3, 64), F(-3, 4), F(7, 2), F(60), F(-20)]:
    add('expm1l', [x], dec(x).exp() - 1)
for x in [F(2), F(10), F(3, 4), ONE_PLUS, F(2) ** 1000, F(1, 2 ** 16400), F(12345)]:
    add('logl', [x], dec(x).ln())
for x in [F(1, 2 ** 40), F(1, 2), F(-1, 4), F(100), F(-3, 4)]:
    add('log1pl', [x], (1 + dec(x)).ln())
for x in [F(3), F(7), F(10000), F(3, 2 ** 1001), ONE_PLUS]:
    add('log2l', [x], dec(x).ln() / LN2)
for x in [F(2), F(7), F(1, 2 ** 17), F(12345), ONE_PLUS]:
    add('log10l', [x], dec(x).ln() / LN10)
for x, y in [(F(3), F(3, 2)), (F(10), F(9, 4)), (F(3, 2), F(401, 4)), (F(3, 4), F(-67, 2)),
             (F(7), F(1, 3) - F(1, 3) % F(1, 2 ** 112)), (F(-2), F(11)), (F(1001, 1000) - F(1001, 1000) % F(1, 2 ** 112), F(10000))]:
    if y.denominator == 1 and x < 0:
        ref = dec(x) ** int(y)
    else:
        ref = (dec(y) * dec(x).ln()).exp()
    add('powl', [x, y], ref)
for x in [F(1, 2), F(-9, 4), F(25, 8)]:
    add('exp10l', [x], (dec(x) * LN10).exp())
for x in [F(1, 8), F(3, 4), F(5, 2), F(30)]:
    e = dec(x).exp()
    add('sinhl', [x], (e - 1 / e) / 2)
    add('coshl', [x], (e + 1 / e) / 2)
    add('tanhl', [x], (e - 1 / e) / (e + 1 / e))
for x in [F(1, 2), F(3), F(10 ** 10), F(-1, 1024)]:
    xd = dec(x)
    add('asinhl', [x], (xd + (xd * xd + 1).sqrt()).ln() if x > 0 else -((-xd + (xd * xd + 1).sqrt()).ln()))
for x in [F(3, 2), F(3), F(10 ** 10)]:
    xd = dec(x)
    add('acoshl', [x], (xd + (xd * xd - 1).sqrt()).ln())
for x in [F(1, 4), F(3, 4), F(-1, 2)]:
    xd = dec(x)
    add('atanhl', [x], ((1 + xd) / (1 - xd)).ln() / 2)
for x in [F(1, 4), F(1), F(2), F(-3)]:
    add('erfl', [x], erf(x))
for x in [F(1, 4), F(1), F(5), F(10), F(-2)]:
    add('erfcl', [x], 1 - erf(x))
for x in [F(1, 2), F(3, 2), F(-1, 2), F(10), F(9, 2), F(61, 2), F(-5, 2)]:
    add('tgammal', [x], gamma_half_int(x))
for x in [F(1, 2), F(100), F(-5, 2), F(9, 2), F(1001, 2)]:
    add('lgammal', [x], abs(gamma_half_int(x)).ln())

for fn, args, ref in cases:
    if len(args) == 1:
        print('\t{"%s", %s, 0, %s, 0, %s},' % (fn, fn, h(args[0]), to_b128_hex(ref)))
    else:
        print('\t{"%s", 0, %s, %s, %s, %s},' % (fn, fn, h(args[0]), h(args[1]), to_b128_hex(ref)))
