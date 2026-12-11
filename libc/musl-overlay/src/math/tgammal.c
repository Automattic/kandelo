/* origin: OpenBSD /usr/src/lib/libm/src/ld80/e_tgammal.c */
/*
 * Copyright (c) 2008 Stephen L. Moshier <steve@moshier.net>
 *
 * Permission to use, copy, modify, and distribute this software for any
 * purpose with or without fee is hereby granted, provided that the above
 * copyright notice and this permission notice appear in all copies.
 *
 * THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
 * WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
 * MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
 * ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
 * WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
 * ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
 * OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
 */
/*
 *      Gamma function
 *
 *
 * SYNOPSIS:
 *
 * long double x, y, tgammal();
 *
 * y = tgammal( x );
 *
 *
 * DESCRIPTION:
 *
 * Returns gamma function of the argument.  The result is
 * correctly signed.
 *
 * Arguments |x| <= 13 are reduced by recurrence and the function
 * approximated by a rational function of degree 7/8 in the
 * interval (2,3).  Large arguments are handled by Stirling's
 * formula. Large negative arguments are made positive using
 * a reflection formula.
 *
 *
 * ACCURACY:
 *
 *                      Relative error:
 * arithmetic   domain     # trials      peak         rms
 *    IEEE     -40,+40      10000       3.6e-19     7.9e-20
 *    IEEE    -1755,+1755   10000       4.8e-18     6.5e-19
 *
 * Accuracy for large arguments is dominated by error in powl().
 *
 */

#include "libm.h"

#if LDBL_MANT_DIG == 53 && LDBL_MAX_EXP == 1024
long double tgammal(long double x)
{
	return tgamma(x);
}
#elif LDBL_MANT_DIG == 64 && LDBL_MAX_EXP == 16384
/*
tgamma(x+2) = tgamma(x+2) P(x)/Q(x)
0 <= x <= 1
Relative error
n=7, d=8
Peak error =  1.83e-20
Relative error spread =  8.4e-23
*/
static const long double P[8] = {
 4.212760487471622013093E-5L,
 4.542931960608009155600E-4L,
 4.092666828394035500949E-3L,
 2.385363243461108252554E-2L,
 1.113062816019361559013E-1L,
 3.629515436640239168939E-1L,
 8.378004301573126728826E-1L,
 1.000000000000000000009E0L,
};
static const long double Q[9] = {
-1.397148517476170440917E-5L,
 2.346584059160635244282E-4L,
-1.237799246653152231188E-3L,
-7.955933682494738320586E-4L,
 2.773706565840072979165E-2L,
-4.633887671244534213831E-2L,
-2.243510905670329164562E-1L,
 4.150160950588455434583E-1L,
 9.999999999999999999908E-1L,
};

/*
static const long double P[] = {
-3.01525602666895735709e0L,
-3.25157411956062339893e1L,
-2.92929976820724030353e2L,
-1.70730828800510297666e3L,
-7.96667499622741999770e3L,
-2.59780216007146401957e4L,
-5.99650230220855581642e4L,
-7.15743521530849602425e4L
};
static const long double Q[] = {
 1.00000000000000000000e0L,
-1.67955233807178858919e1L,
 8.85946791747759881659e1L,
 5.69440799097468430177e1L,
-1.98526250512761318471e3L,
 3.31667508019495079814e3L,
 1.60577839621734713377e4L,
-2.97045081369399940529e4L,
-7.15743521530849602412e4L
};
*/
#define MAXGAML 1755.455L
/*static const long double LOGPI = 1.14472988584940017414L;*/

/* Stirling's formula for the gamma function
tgamma(x) = sqrt(2 pi) x^(x-.5) exp(-x) (1 + 1/x P(1/x))
z(x) = x
13 <= x <= 1024
Relative error
n=8, d=0
Peak error =  9.44e-21
Relative error spread =  8.8e-4
*/
static const long double STIR[9] = {
 7.147391378143610789273E-4L,
-2.363848809501759061727E-5L,
-5.950237554056330156018E-4L,
 6.989332260623193171870E-5L,
 7.840334842744753003862E-4L,
-2.294719747873185405699E-4L,
-2.681327161876304418288E-3L,
 3.472222222230075327854E-3L,
 8.333333333333331800504E-2L,
};

#define MAXSTIR 1024.0L
static const long double SQTPI = 2.50662827463100050242E0L;

/* 1/tgamma(x) = z P(z)
 * z(x) = 1/x
 * 0 < x < 0.03125
 * Peak relative error 4.2e-23
 */
static const long double S[9] = {
-1.193945051381510095614E-3L,
 7.220599478036909672331E-3L,
-9.622023360406271645744E-3L,
-4.219773360705915470089E-2L,
 1.665386113720805206758E-1L,
-4.200263503403344054473E-2L,
-6.558780715202540684668E-1L,
 5.772156649015328608253E-1L,
 1.000000000000000000000E0L,
};

/* 1/tgamma(-x) = z P(z)
 * z(x) = 1/x
 * 0 < x < 0.03125
 * Peak relative error 5.16e-23
 * Relative error spread =  2.5e-24
 */
static const long double SN[9] = {
 1.133374167243894382010E-3L,
 7.220837261893170325704E-3L,
 9.621911155035976733706E-3L,
-4.219773343731191721664E-2L,
-1.665386113944413519335E-1L,
-4.200263503402112910504E-2L,
 6.558780715202536547116E-1L,
 5.772156649015328608727E-1L,
-1.000000000000000000000E0L,
};

static const long double PIL = 3.1415926535897932384626L;

/* Gamma function computed by Stirling's formula.
 */
static long double stirf(long double x)
{
	long double y, w, v;

	w = 1.0/x;
	/* For large x, use rational coefficients from the analytical expansion.  */
	if (x > 1024.0)
		w = (((((6.97281375836585777429E-5L * w
		 + 7.84039221720066627474E-4L) * w
		 - 2.29472093621399176955E-4L) * w
		 - 2.68132716049382716049E-3L) * w
		 + 3.47222222222222222222E-3L) * w
		 + 8.33333333333333333333E-2L) * w
		 + 1.0;
	else
		w = 1.0 + w * __polevll(w, STIR, 8);
	y = expl(x);
	if (x > MAXSTIR) { /* Avoid overflow in pow() */
		v = powl(x, 0.5L * x - 0.25L);
		y = v * (v / y);
	} else {
		y = powl(x, x - 0.5L) / y;
	}
	y = SQTPI * y * w;
	return y;
}

long double tgammal(long double x)
{
	long double p, q, z;

	if (!isfinite(x))
		return x + INFINITY;

	q = fabsl(x);
	if (q > 13.0) {
		if (x < 0.0) {
			p = floorl(q);
			z = q - p;
			if (z == 0)
				return 0 / z;
			if (q > MAXGAML) {
				z = 0;
			} else {
				if (z > 0.5) {
					p += 1.0;
					z = q - p;
				}
				z = q * sinl(PIL * z);
				z = fabsl(z) * stirf(q);
				z = PIL/z;
			}
			if (0.5 * p == floorl(q * 0.5))
				z = -z;
		} else if (x > MAXGAML) {
			z = x * 0x1p16383L;
		} else {
			z = stirf(x);
		}
		return z;
	}

	z = 1.0;
	while (x >= 3.0) {
		x -= 1.0;
		z *= x;
	}
	while (x < -0.03125L) {
		z /= x;
		x += 1.0;
	}
	if (x <= 0.03125L)
		goto small;
	while (x < 2.0) {
		z /= x;
		x += 1.0;
	}
	if (x == 2.0)
		return z;

	x -= 2.0;
	p = __polevll(x, P, 7);
	q = __polevll(x, Q, 8);
	z = z * p / q;
	return z;

small:
	/* z==1 if x was originally +-0 */
	if (x == 0 && z != 1)
		return x / x;
	if (x < 0.0) {
		x = -x;
		q = z / (x * __polevll(x, SN, 8));
	} else
		q = z / (x * __polevll(x, S, 8));
	return q;
}
#elif LDBL_MANT_DIG == 113 && LDBL_MAX_EXP == 16384
/*
 * Kandelo: binary128 tgammal() from Arm optimized-routines math/tgamma128.c
 * (as imported by FreeBSD contrib/arm-optimized-routines and used for
 * FreeBSD ld128 tgammal),
 * replacing musl's placeholder that returned the double result.
 * Arm's tgamma128.h coefficients are inlined first.
 */
/*
 * Implementation of the true gamma function (as opposed to lgamma)
 * for 128-bit long double.
 *
 * Copyright (c) 2006-2024, Arm Limited.
 * SPDX-License-Identifier: MIT OR Apache-2.0 WITH LLVM-exception
 */

/*
 * This module implements the float128 gamma function under the name
 * tgamma128. It's expected to be suitable for integration into system
 * maths libraries under the standard name tgammal, if long double is
 * 128-bit. Such a library will probably want to check the error
 * handling and optimize the initial process of extracting the
 * exponent, which is done here by simple and portable (but
 * potentially slower) methods.
 */

#include <stdbool.h>
#include <stddef.h>

/*
 * Polynomial coefficients and other constants for tgamma128.c.
 *
 * Copyright (c) 2006-2023, Arm Limited.
 * SPDX-License-Identifier: MIT OR Apache-2.0 WITH LLVM-exception
 */

/* The largest positive value for which 128-bit tgamma does not overflow. */
static const long double max_x =  0x1.b6e3180cd66a5c4206f128ba77f4p+10L;

/* Coefficients of the polynomial used in the tgamma_large() subroutine */
static const long double coeffs_large[] = {
     0x1.8535745aa79569579b9eec0f3bbcp+0L,
     0x1.0378f83c6fb8f0e51269f2b4a973p-3L,
     0x1.59f6a05094f69686c3380f4e2783p-8L,
    -0x1.0b291dee952a82764a4859b081a6p-8L,
    -0x1.6dd301b2205bf936b5a3eaad0dbbp-12L,
     0x1.387a8b5f38dd77e7f139b1021e86p-10L,
     0x1.bca46637f65b13750c728cc29e40p-14L,
    -0x1.d80401c00aef998c9e303151a51cp-11L,
    -0x1.49cb6bb09f935a2053ccc2cf3711p-14L,
     0x1.4e950204437dcaf2be77f73a6f45p-10L,
     0x1.cb711a2d65f188bf60110934d6bep-14L,
    -0x1.7d7ff4bc95dc7faefc5e767f70f1p-9L,
    -0x1.0305ab9760cddb0d833e73766836p-12L,
     0x1.3ef6c84bf1cd5c3f65ac2693bb5bp-7L,
     0x1.bb4144740ad9290123fdcea684aap-11L,
    -0x1.72ab4e88272a229bfafd192450f0p-5L,
     0x1.80c70ac6eb3b7a698983d25a62b8p-12L,
     0x1.e222791c6743ce3e3cae220fb236p-3L,
     0x1.1a2dca1c82a9326c52b465f7cb7ap-2L,
    -0x1.9d204fa235a42cd901b123d2ad47p+1L,
     0x1.55b56d1158f77ddb1c95fc44ab02p+0L,
     0x1.37f900a11dbd892abd7dde533e2dp+5L,
    -0x1.2da49f4188dd89cb958369ef2401p+7L,
     0x1.fdae5ec3ec6eb7dffc09edbe6c14p+7L,
    -0x1.61433cebe649098c9611c4c7774ap+7L,
};

/* Coefficients of the polynomial used in the tgamma_tiny() subroutine */
static const long double coeffs_tiny[] = {
     0x1.0000000000000000000000000000p+0L,
     0x1.2788cfc6fb618f49a37c7f0201fep-1L,
    -0x1.4fcf4026afa2dceb8490ade22796p-1L,
    -0x1.5815e8fa27047c8f42b5d9217244p-5L,
     0x1.5512320b43fbe5dfa771333518f7p-3L,
    -0x1.59af103c340927bffdd44f954bfcp-5L,
    -0x1.3b4af28483e210479657e5543366p-7L,
     0x1.d919c527f6070bfce9b29c2ace9cp-8L,
    -0x1.317112ce35337def3556a18aa178p-10L,
    -0x1.c364fe77a6f27677b985b1fa2e1dp-13L,
     0x1.0c8a7a19a3fd40fe1f7e867efe7bp-13L,
    -0x1.51cf9f090b5dc398ba86305e3634p-16L,
    -0x1.4e80f64c04a339740de06ca9fa4ap-20L,
     0x1.241ddc2aef2ec20e58b08f2fda17p-20L,
};

/* The location within the interval [1,2] where gamma has a minimum.
 * Specified as the sum of two 128-bit values, for extra precision. */
static const long double min_x_hi =  0x1.762d86356be3f6e1a9c8865e0a4fp+0L;
static const long double min_x_lo =  0x1.ac54d7d218de21303a7c60f08840p-118L;

/* The actual minimum value that gamma takes at that location.
 * Again specified as the sum of two 128-bit values. */
static const long double min_y_hi =  0x1.c56dc82a74aee8d8851566d40f32p-1L;
static const long double min_y_lo =  0x1.8ed98685742c353ce55e5794686fp-114L;

/* Coefficients of the polynomial used in the tgamma_central() subroutine
 * for computing gamma on the interval [1,min_x] */
static const long double coeffs_central_neg[] = {
     0x1.b6c53f7377b83839c8a292e43b69p-2L,
     0x1.0bae9f40c7d09ed76e732045850ap-3L,
     0x1.4981175e14d04c3530e51d01c5fep-3L,
     0x1.79f77aaf032c948af3a9edbd2061p-4L,
     0x1.1e97bd10821095a5b79fbfdfa1a3p-4L,
     0x1.8071ce0935e4dcf0b33b0fbec7c1p-5L,
     0x1.0b44c2f92982f887b55ec36dfdb0p-5L,
     0x1.6df1de1e178ef72ca7bd63d40870p-6L,
     0x1.f63f502bde27e81c0f5e13479b43p-7L,
     0x1.57fd67d901f40ea011353ad89a0ap-7L,
     0x1.d7151376eed187eb753e2273cafcp-8L,
     0x1.427162b5c6ff1d904c71ef53e37cp-8L,
     0x1.b954b8c3a56cf93e49ef6538928ap-9L,
     0x1.2dff2ec26a3ae5cd3aaccae7a09ep-9L,
     0x1.9d35250d9b9378d9b59df734537ap-10L,
     0x1.1b2c0c48b9855a28f6dbd6fdff3cp-10L,
     0x1.7e0db39bb99cdb52b028d9359380p-11L,
     0x1.2164b5e1d364a0b5eaf97c436aa7p-11L,
     0x1.27521cf5fd24dcdf43524e6add11p-13L,
     0x1.06461d62243bf9a826b42349672fp-10L,
    -0x1.2b852abead28209b4e0c756dc46ep-9L,
     0x1.be673c11a72c826115ec6d286c14p-8L,
    -0x1.fd9ce330c215c31fcd3cb53c42ebp-7L,
     0x1.fa362bd2dc68f41abef2d8600acdp-6L,
    -0x1.a21585b2f52f8b23855de8e452edp-5L,
     0x1.1f234431ed032052fc92e64e0493p-4L,
    -0x1.40d332476ca0199c60cdae3f9132p-4L,
     0x1.1d45dc665d86012eba2eea199cefp-4L,
    -0x1.8491016cdd08dc9be7ade9b5fef3p-5L,
     0x1.7e7e2fbc6d49ad484300d6add324p-6L,
    -0x1.e63fe3f874a37276a8d7d8b705ecp-8L,
     0x1.30a2a73944f8c84998314d69c23fp-10L,
};

/* Coefficients of the polynomial used in the tgamma_central() subroutine
 * for computing gamma on the interval [min_x,2] */
static const long double coeffs_central_pos[] = {
     0x1.b6c53f7377b83839c8a292e22aa2p-2L,
    -0x1.0bae9f40c7d09ed76e72e1c955dep-3L,
     0x1.4981175e14d04c3530ee5e1ecebcp-3L,
    -0x1.79f77aaf032c948ac983d77f3e07p-4L,
     0x1.1e97bd10821095ab7dc94936cc11p-4L,
    -0x1.8071ce0935e4d7edef8cbf2a1cf1p-5L,
     0x1.0b44c2f929837fafef7b5d9e80f1p-5L,
    -0x1.6df1de1e175fe2a51faa25cddbb4p-6L,
     0x1.f63f502be57d11aed2cfe90843ffp-7L,
    -0x1.57fd67d852f230015b9f64770273p-7L,
     0x1.d715138adc07e5fce81077070357p-8L,
    -0x1.4271618e9fda8992a667adb15f4fp-8L,
     0x1.b954d15d9eb772e80fdd760672d7p-9L,
    -0x1.2dfe391241d3cb79c8c15182843dp-9L,
     0x1.9d44396fcd48451c3ba924cee814p-10L,
    -0x1.1ac195fb99739e341589e39803e6p-10L,
     0x1.82e46127b68f002770826e25f146p-11L,
    -0x1.089dacd90d9f41493119ac178359p-11L,
     0x1.6993c007b20394a057d21f3d37f8p-12L,
    -0x1.ec43a709f4446560c099dec8e31bp-13L,
     0x1.4ba36322f4074e9add9450f003cap-13L,
    -0x1.b3f83a977965ca1b7937bf5b34cap-14L,
     0x1.10af346abc09cb25a6d9fe810b6ep-14L,
    -0x1.38d8ea1188f242f50203edc395bdp-15L,
     0x1.39add987a948ec56f62b721a4475p-16L,
    -0x1.02a4e141f286c8a967e2df9bc9adp-17L,
     0x1.433b50af22425f546e87113062d7p-19L,
    -0x1.0c7b73cb0013f00aafc103e8e382p-21L,
     0x1.b852de313ec38da2297f6deaa6b4p-25L,
};

/* 128-bit float value of pi, used by the sin_pi_x_over_pi subroutine
 */
static const long double pi =  0x1.921fb54442d18469898cc51701b8p+1L;

#define lenof(x) (sizeof(x)/sizeof(*(x)))

/*
 * Helper routine to evaluate a polynomial via Horner's rule
 */
static long double poly(const long double *coeffs, size_t n, long double x)
{
    long double result = coeffs[--n];

    while (n > 0)
        result = (result * x) + coeffs[--n];

    return result;
}

/*
 * Compute sin(pi*x) / pi, for use in the reflection formula that
 * relates gamma(-x) and gamma(x).
 */
static long double sin_pi_x_over_pi(long double x)
{
    int quo;
    long double fracpart = remquol(x, 0.5L, &quo);

    long double sign = 1.0L;
    if (quo & 2)
        sign = -sign;
    quo &= 1;

    if (quo == 0 && fabsl(fracpart) < 0x1.p-58L) {
        /* For numbers this size, sin(pi*x) is so close to pi*x that
         * sin(pi*x)/pi is indistinguishable from x in float128 */
        return sign * fracpart;
    }

    if (quo == 0) {
        return sign * sinl(pi*fracpart) / pi;
    } else {
        return sign * cosl(pi*fracpart) / pi;
    }
}

/* Return tgamma(x) on the assumption that x >= 8. */
static long double tgamma_large(long double x,
                                bool negative, long double negadjust)
{
    /*
     * In this range we compute gamma(x) as x^(x-1/2) * e^-x * K,
     * where K is a correction factor computed as a polynomial in 1/x.
     *
     * (Vaguely inspired by the form of the Lanczos approximation, but
     * I tried the Lanczos approximation itself and it suffers badly
     * from big cancellation leading to loss of significance.)
     */
    long double t = 1/x;
    long double p = poly(coeffs_large, lenof(coeffs_large), t);

    /*
     * To avoid overflow in cases where x^(x-0.5) does overflow
     * but gamma(x) does not, we split x^(x-0.5) in half and
     * multiply back up _after_ multiplying the shrinking factor
     * of exp(-(x-0.5)).
     *
     * Note that computing x-0.5 and (x-0.5)/2 is exact for the
     * relevant range of x, so the only sources of error are pow
     * and exp themselves, plus the multiplications.
     */
    long double powhalf = powl(x, (x-0.5L)/2.0L);
    long double expret = expl(-(x-0.5L));

    if (!negative) {
        return (expret * powhalf) * powhalf * p;
    } else {
        /*
         * Apply the reflection formula as commented below, but
         * carefully: negadjust has magnitude less than 1, so it can
         * turn a case where gamma(+x) would overflow into a case
         * where gamma(-x) doesn't underflow. Not only that, but the
         * FP format has greater range in the tiny domain due to
         * denormals. For both reasons, it's not good enough to
         * compute the positive result and then adjust it.
         */
        long double ret = 1 / ((expret * powhalf) * (x * negadjust) * p);
        return ret / powhalf;
    }
}

/* Return tgamma(x) on the assumption that 0 <= x < 1/32. */
static long double tgamma_tiny(long double x,
                               bool negative, long double negadjust)
{
    /*
     * For x near zero, we use a polynomial approximation to
     * g = 1/(x*gamma(x)), and then return 1/(g*x).
     */
    long double g = poly(coeffs_tiny, lenof(coeffs_tiny), x);
    if (!negative)
        return 1.0L / (g*x);
    else
        return g / negadjust;
}

/* Return tgamma(x) on the assumption that 0 <= x < 2^-113. */
static long double tgamma_ultratiny(long double x, bool negative,
                                    long double negadjust)
{
    /* On this interval, gamma can't even be distinguished from 1/x,
     * so we skip the polynomial evaluation in tgamma_tiny, partly to
     * save time and partly to avoid the tiny intermediate values
     * setting the underflow exception flag. */
    if (!negative)
        return 1.0L / x;
    else
        return 1.0L / negadjust;
}

/* Return tgamma(x) on the assumption that 1 <= x <= 2. */
static long double tgamma_central(long double x)
{
    /*
     * In this central interval, our strategy is to finding the
     * difference between x and the point where gamma has a minimum,
     * and approximate based on that.
     */

    /* The difference between the input x and the minimum x. The first
     * subtraction is expected to be exact, since x and min_hi have
     * the same exponent (unless x=2, in which case it will still be
     * exact). */
    long double t = (x - min_x_hi) - min_x_lo;

    /*
     * Now use two different polynomials for the intervals [1,m] and
     * [m,2].
     */
    long double p;
    if (t < 0)
        p = poly(coeffs_central_neg, lenof(coeffs_central_neg), -t);
    else
        p = poly(coeffs_central_pos, lenof(coeffs_central_pos), t);

    return (min_y_lo + p * (t*t)) + min_y_hi;
}

long double tgammal(long double x)
{
    /*
     * Start by extracting the number's sign and exponent, and ruling
     * out cases of non-normalized numbers.
     *
     * For an implementation integrated into a system libm, it would
     * almost certainly be quicker to do this by direct bitwise access
     * to the input float128 value, using whatever is the local idiom
     * for knowing its endianness.
     *
     * Integration into a system libc may also need to worry about
     * setting errno, if that's the locally preferred way to report
     * math.h errors.
     */
    int sign = signbit(x);
    int exponent;
    switch (fpclassify(x)) {
      case FP_NAN:
        return x+x; /* propagate QNaN, make SNaN throw an exception */
      case FP_ZERO:
        return 1/x; /* divide by zero on purpose to indicate a pole */
      case FP_INFINITE:
        if (sign) {
            return x-x; /* gamma(-inf) has indeterminate sign, so provoke an
                         * IEEE invalid operation exception to indicate that */
        }
        return x;     /* but gamma(+inf) is just +inf with no error */
      case FP_SUBNORMAL:
        exponent = -16384;
        break;
      default:
        frexpl(x, &exponent);
        exponent--;
        break;
    }

    bool negative = false;
    long double negadjust = 0.0L;

    if (sign) {
        /*
         * Euler's reflection formula is
         *
         *    gamma(1-x) gamma(x) = pi/sin(pi*x)
         *
         *                        pi
         * => gamma(x) = --------------------
         *               gamma(1-x) sin(pi*x)
         *
         * But computing 1-x is going to lose a lot of accuracy when x
         * is very small, so instead we transform using the recurrence
         * gamma(t+1)=t gamma(t). Setting t=-x, this gives us
         * gamma(1-x) = -x gamma(-x), so we now have
         *
         *                         pi
         *    gamma(x) = ----------------------
         *               -x gamma(-x) sin(pi*x)
         *
         * which relates gamma(x) to gamma(-x), which is much nicer,
         * since x can be turned into -x without rounding.
         */
        negadjust = sin_pi_x_over_pi(x);
        negative = true;
        x = -x;

        /*
         * Now the ultimate answer we want is
         *
         *    1 / (gamma(x) * x * negadjust)
         *
         * where x is the positive value we've just turned it into.
         *
         * For some of the cases below, we'll compute gamma(x)
         * normally and then compute this adjusted value afterwards.
         * But for others, we can implement the reciprocal operation
         * in this formula by _avoiding_ an inversion that the
         * sub-case was going to do anyway.
         */

        if (negadjust == 0) {
            /*
             * Special case for negative integers. Applying the
             * reflection formula would cause division by zero, but
             * standards would prefer we treat this error case as an
             * invalid operation and return NaN instead. (Possibly
             * because otherwise you'd have to decide which sign of
             * infinity to return, and unlike the x=0 case, there's no
             * sign of zero available to disambiguate.)
             */
            return negadjust / negadjust;
        }
    }

    /*
     * Split the positive domain into various cases. For cases where
     * we do the negative-number adjustment the usual way, we'll leave
     * the answer in 'g' and drop out of the if statement.
     */
    long double g;

    if (exponent >= 11) {
        /*
         * gamma of any positive value this large overflows, and gamma
         * of any negative value underflows.
         */
        if (!negative) {
            long double huge = 0x1p+12288L;
            return huge * huge; /* provoke an overflow */
        } else {
            long double tiny = 0x1p-12288L;
            return tiny * tiny * negadjust; /* underflow, of the right sign */
        }
    } else if (exponent >= 3) {
        /* Negative-number adjustment happens inside here */
        return tgamma_large(x, negative, negadjust);
    } else if (exponent < -113) {
        /* Negative-number adjustment happens inside here */
        return tgamma_ultratiny(x, negative, negadjust);
    } else if (exponent < -5) {
        /* Negative-number adjustment happens inside here */
        return tgamma_tiny(x, negative, negadjust);
    } else if (exponent == 0) {
        g = tgamma_central(x);
    } else if (exponent < 0) {
        /*
         * For x in [1/32,1) we range-reduce upwards to the interval
         * [1,2), using the inverse of the normal recurrence formula:
         * gamma(x) = gamma(x+1)/x.
         */
        g = tgamma_central(1+x) / x;
    } else {
        /*
         * For x in [2,8) we range-reduce downwards to the interval
         * [1,2) by repeated application of the recurrence formula.
         *
         * Actually multiplying (x-1) by (x-2) by (x-3) and so on
         * would introduce multiple ULPs of rounding error. We can get
         * better accuracy by writing x = (k+1/2) + t, where k is an
         * integer and |t|<1/2, and expanding out the obvious factor
         * (x-1)(x-2)...(x-k+1) as a polynomial in t.
         */
        long double mult;
        int i = x;
        if (i == 2) { /* x in [2,3) */
            mult = (x-1);
        } else {
            long double t = x - (i + 0.5L);
            switch (i) {
                /* E.g. for x=3.5+t, we want
                 * (x-1)(x-2) = (2.5+t)(1.5+t) = 3.75 + 4t + t^2 */
              case 3:
                mult = 3.75L+t*(4.0L+t);
                break;
              case 4:
                mult = 13.125L+t*(17.75L+t*(7.5L+t));
                break;
              case 5:
                mult = 59.0625L+t*(93.0L+t*(51.50L+t*(12.0L+t)));
                break;
              case 6:
                mult = 324.84375L+t*(570.5625L+t*(376.250L+t*(
                    117.5L+t*(17.5L+t))));
                break;
              case 7:
                mult = 2111.484375L+t*(4033.5L+t*(3016.1875L+t*(
                    1140.0L+t*(231.25L+t*(24.0L+t)))));
                break;
	    default:
	        __builtin_unreachable();
            }
        }

        g = tgamma_central(x - (i-1)) * mult;
    }

    if (!negative) {
        /* Positive domain: return g unmodified */
        return g;
    } else {
        /* Negative domain: apply the reflection formula as commented above */
        return 1.0L / (g * x * negadjust);
    }
}
#endif
