/*
 * Kandelo: helpers for IEEE binary128 long double code ported from
 * FreeBSD msun (lib/msun/ld128 and lib/msun/src).
 *
 * musl 1.2.5 leaves expl, logl, powl and related ld128 functions as
 * placeholders that call the double versions. Kandelo's wasm32 and
 * wasm64 targets use binary128 long double, so the overlay replaces
 * those placeholders with FreeBSD's ld128 implementations, which are
 * the same family musl's other ld128 math code derives from.
 *
 * These definitions map the parts of FreeBSD's math_private.h that the
 * ported code uses onto musl's libm.h (union ldshape), so the ported
 * function bodies stay close to FreeBSD. Each ported file keeps its
 * original copyright and license notice.
 */
#ifndef _KANDELO_FBSD_LD128_H
#define _KANDELO_FBSD_LD128_H

#include "libm.h"

#if LDBL_MANT_DIG == 113 && LDBL_MAX_EXP == 16384

/*
 * FreeBSD's ENTERI/RETURNI switch the i387 to extended precision. No
 * binary128 target has that mode, and FreeBSD defines them as plain
 * returns there too.
 */
#define ENTERI()
#define RETURNI(x) return (x)
#define RETURNF(x) return (x)

/* Get expsign and the high 48 and low 64 significand bits. */
#define EXTRACT_LDBL128_WORDS(ix0, ix1, ix2, d) do { \
	union ldshape __u = {d};                          \
	(ix0) = __u.i.se;                                 \
	(ix1) = __u.i2.hi & 0xffffffffffffULL;            \
	(ix2) = __u.i2.lo;                                \
} while (0)

/* Build a long double from expsign and the two significand words. */
#define INSERT_LDBL128_WORDS(d, ix0, ix1, ix2) do {             \
	union ldshape __u;                                          \
	__u.i2.hi = (uint64_t)(uint16_t)(ix0) << 48 |               \
	    ((uint64_t)(ix1) & 0xffffffffffffULL);                  \
	__u.i2.lo = (ix2);                                          \
	(d) = __u.f;                                                \
} while (0)

#define GET_LDBL_EXPSIGN(ix0, d) do { \
	union ldshape __u = {d};          \
	(ix0) = __u.i.se;                 \
} while (0)

#define SET_LDBL_EXPSIGN(d, v) do { \
	union ldshape __u = {d};        \
	__u.i.se = (v);                 \
	(d) = __u.f;                    \
} while (0)

/*
 * 2sum: a + b exactly as the new a (rounded sum) plus the new b
 * (rounding error), without requiring |a| >= |b|.
 */
#define _2sum(a, b) do {                          \
	__typeof(a) __s, __w;                         \
	__w = (a) + (b);                              \
	__s = __w - (a);                              \
	(b) = ((a) - (__w - __s)) + ((b) - __s);      \
	(a) = __w;                                    \
} while (0)

/* Fast 2sum (Dekker): requires |a| >= |b| or a == 0. */
#define _2sumF(a, b) do {         \
	__typeof(a) __w;              \
	__w = (a) + (b);              \
	(b) = ((a) - __w) + (b);      \
	(a) = __w;                    \
} while (0)

/* x += c, where x is held in extra precision as a + b. */
#define _3sumF(a, b, c) do {      \
	__typeof(a) __tmp;            \
	__tmp = (c);                  \
	_2sumF(__tmp, (a));           \
	(b) += (a);                   \
	(a) = __tmp;                  \
} while (0)

/*
 * FreeBSD evaluates both operands before summing them. Kandelo's
 * targets evaluate with FLT_EVAL_METHOD 0, so a plain sum is the same.
 */
#define SUM2P(x, y) ((x) + (y))

/* Round to the nearest integer in double precision (round-to-nearest). */
static inline double rnint(double x)
{
	return (double)(x + 0x1.8p52) - 0x1.8p52;
}

/* Casts are exact because the arguments are already integers. */
#define irint(x) ((int)(x))
#define i64rint(x) ((int64_t)(x))

#define nan_mix(x, y) (((x) + 0.0L) + ((y) + 0))

#endif
#endif
