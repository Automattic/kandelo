/*
 * Binary128 long double transcendental functions must be computed in
 * binary128, not by calling the double versions. musl 1.2.5 left the
 * ld128 expl, logl, powl and related functions as placeholders that
 * return the double result, which is about 2**60 ulps off.
 *
 * Each input is exact in binary128. Each expected value is the exact
 * result rounded to the nearest binary128 value, computed at 120
 * significant digits by binary128-transcendental-refs.py next to this
 * file. A result passes within MAX_ULPS units in the last place of the
 * expected value.
 */
/* exp10l() is a GNU extension; signgam is XSI. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <float.h>
#include <math.h>
#include <stdio.h>

_Static_assert(LDBL_MANT_DIG == 113, "requires binary128 long double");

#define MAX_ULPS 4.0L

struct ld_case {
	const char *name;
	long double (*f1)(long double);
	long double (*f2)(long double, long double);
	long double x, y;
	long double want;
};

static const struct ld_case cases[] = {
	{"expl", expl, 0, 0x10000000000000000000000000000p-112L, 0, 0x15bf0a8b1457695355fb8ac404e7ap-111L},
	{"expl", expl, 0, 0x10000000000000000000000000000p-113L, 0, 0x1a61298e1e069bc972dfefab6df34p-112L},
	{"expl", expl, 0, -0x1a000000000000000000000000000p-111L, 0, 0x13da368521902d2a2e8f0d2179bbbp-117L},
	{"expl", expl, 0, 0x15800000000000000000000000000p-109L, 0, 0x16c4c0e9175d8e65ad519bb68a20ap-97L},
	{"expl", expl, 0, 0x1f440000000000000000000000000p-103L, 0, 0x155a731996583ae8e10de8c7a7703p+1331L},
	{"expl", expl, 0, -0x157c0000000000000000000000000p-99L, 0, 0x1475178a6f484f81d779d989fa7d2p-15982L},
	{"expl", expl, 0, 0x10000000000000000000000000000p-132L, 0, 0x10000100000800002aaaab5555577p-112L},
	{"expl", expl, 0, 0x162e0000000000000000000000000p-99L, 0, 0x12f5c036bda9471f881247e0e3df7p+16271L},
	{"expm1l", expm1l, 0, 0x10000000000000000000000000000p-145L, 0, 0x100000000400000000aaaaaaaac00p-145L},
	{"expm1l", expm1l, 0, 0x10000000000000000000000000000p-115L, 0, 0x110b022db7ae67ce76b441c27035cp-115L},
	{"expm1l", expm1l, 0, 0x18000000000000000000000000000p-117L, 0, 0x189246d053d1785259fcc7ac9652cp-117L},
	{"expm1l", expm1l, 0, -0x18000000000000000000000000000p-113L, 0, -0x10e25f8a081940d6881e1660074fcp-113L},
	{"expm1l", expm1l, 0, 0x1c000000000000000000000000000p-111L, 0, 0x100ec721396bdb50d5309aca1d767p-107L},
	{"expm1l", expm1l, 0, 0x1e000000000000000000000000000p-107L, 0, 0x179dbc9dc53c664932bca95420625p-26L},
	{"expm1l", expm1l, 0, -0x14000000000000000000000000000p-108L, 0, -0x1ffffffee4b79aa0c8d9919fb4bafp-113L},
	{"logl", logl, 0, 0x10000000000000000000000000000p-111L, 0, 0x162e42fefa39ef35793c7673007e6p-113L},
	{"logl", logl, 0, 0x14000000000000000000000000000p-109L, 0, 0x126bb1bbb5551582dd4adac5705a6p-111L},
	{"logl", logl, 0, 0x18000000000000000000000000000p-113L, 0, -0x1269621134db92783beb7676c0aaap-114L},
	{"logl", logl, 0, 0x10000000400000000000000000000p-112L, 0, 0x1fffffffc0000000aaaaaaa8aaaabp-143L},
	{"logl", logl, 0, 0x10000000000000000000000000000p+888L, 0, 0x15a92d6d005c939a38650bac4e7b7p-103L},
	{"logl", logl, 0, 0x400000000000000000000000p-16494L, 0, -0x1633ce8fb9f87db1469ac5909d3e8p-99L},
	{"logl", logl, 0, 0x181c8000000000000000000000000p-99L, 0, 0x12d78e26ae18e7c5d564fd160f789p-109L},
	{"log1pl", log1pl, 0, 0x10000000000000000000000000000p-152L, 0, 0x1ffffffffff0000000000aaaaaaabp-153L},
	{"log1pl", log1pl, 0, 0x10000000000000000000000000000p-113L, 0, 0x19f323ecbf984bf2b68d766f40522p-114L},
	{"log1pl", log1pl, 0, -0x10000000000000000000000000000p-114L, 0, -0x1269621134db92783beb7676c0aaap-114L},
	{"log1pl", log1pl, 0, 0x19000000000000000000000000000p-106L, 0, 0x1275e2271bba30be38d9e594feec8p-110L},
	{"log1pl", log1pl, 0, -0x18000000000000000000000000000p-113L, 0, -0x162e42fefa39ef35793c7673007e6p-112L},
	{"log2l", log2l, 0, 0x18000000000000000000000000000p-111L, 0, 0x195c01a39fbd6879fa00b120a068cp-112L},
	{"log2l", log2l, 0, 0x1c000000000000000000000000000p-110L, 0, 0x1675767f54042cd99956481d209f3p-111L},
	{"log2l", log2l, 0, 0x13880000000000000000000000000p-99L, 0, 0x1a934f0979a3715fc9257edfe9b60p-109L},
	{"log2l", log2l, 0, 0x18000000000000000000000000000p-1112L, 0, -0x1f3b51ff2e30214bc302ffa76fafdp-103L},
	{"log2l", log2l, 0, 0x10000000400000000000000000000p-112L, 0, 0x17154764fd586f4d9be72b1a943d2p-142L},
	{"log10l", log10l, 0, 0x10000000000000000000000000000p-111L, 0, 0x134413509f79fef311f12b35816f9p-114L},
	{"log10l", log10l, 0, 0x1c000000000000000000000000000p-110L, 0, 0x1b0b0b0b78cc3f296d25ff1500bfbp-113L},
	{"log10l", log10l, 0, 0x10000000000000000000000000000p-129L, 0, -0x14785485a9719ee243103de8d9869p-110L},
	{"log10l", log10l, 0, 0x181c8000000000000000000000000p-99L, 0, 0x105dafd767063fda8af518afd4516p-110L},
	{"log10l", log10l, 0, 0x10000000400000000000000000000p-112L, 0, 0x1bcb7b14ef4e1808ed1e940a65b2dp-144L},
	{"powl", 0, powl, 0x18000000000000000000000000000p-111L, 0x18000000000000000000000000000p-112L, 0x14c8dc2e42397fd6c5c1722145a8ap-110L},
	{"powl", 0, powl, 0x14000000000000000000000000000p-109L, 0x12000000000000000000000000000p-111L, 0x163a7e7e21d7831646c72ae5ea97dp-105L},
	{"powl", 0, powl, 0x18000000000000000000000000000p-112L, 0x19100000000000000000000000000p-106L, 0x18f9f20247e3a3710e403b3a8d032p-54L},
	{"powl", 0, powl, 0x18000000000000000000000000000p-113L, -0x10c00000000000000000000000000p-107L, 0x1def552be481bad5716aa1d587166p-99L},
	{"powl", 0, powl, 0x1c000000000000000000000000000p-110L, 0x15555555555555555555555555554p-114L, 0x1e9b5dba58189dbbca0a6d76e870dp-112L},
	{"powl", 0, powl, -0x10000000000000000000000000000p-111L, 0x16000000000000000000000000000p-109L, -0x10000000000000000000000000000p-101L},
	{"powl", 0, powl, 0x1004189374bc6a7ef9db22d0e5604p-112L, 0x13880000000000000000000000000p-99L, 0x15672b9b0f38d52dfe27cb9ef7375p-98L},
	{"exp10l", exp10l, 0, 0x10000000000000000000000000000p-113L, 0, 0x194c583ada5b529204a2bc830cd9cp-111L},
	{"exp10l", exp10l, 0, -0x12000000000000000000000000000p-111L, 0, 0x17089380241edecea84d8a3ccd324p-120L},
	{"exp10l", exp10l, 0, 0x19000000000000000000000000000p-111L, 0, 0x14d615f250223ca4694874dd816fdp-102L},
	{"sinhl", sinhl, 0, 0x10000000000000000000000000000p-115L, 0, 0x100aaccd00d2f0d82badd7396c439p-115L},
	{"coshl", coshl, 0, 0x10000000000000000000000000000p-115L, 0, 0x10200aac16db6edec960cd51207e4p-112L},
	{"tanhl", tanhl, 0, 0x10000000000000000000000000000p-115L, 0, 0x1fd5992bc4b834fc0af6ac8eff7d8p-116L},
	{"sinhl", sinhl, 0, 0x18000000000000000000000000000p-113L, 0, 0x1a506b2dd3c68fe5dc79e8f7e0960p-113L},
	{"coshl", coshl, 0, 0x18000000000000000000000000000p-113L, 0, 0x14b705d1e5d6a787aa2de94beca32p-112L},
	{"tanhl", tanhl, 0, 0x18000000000000000000000000000p-113L, 0, 0x145323e552f228273ab0657ef1f62p-113L},
	{"sinhl", sinhl, 0, 0x14000000000000000000000000000p-111L, 0, 0x183368cdb0b6d2d3ff2fa4752cf19p-110L},
	{"coshl", coshl, 0, 0x14000000000000000000000000000p-111L, 0, 0x188776e4b30aa3669ca8c547dc4dap-110L},
	{"tanhl", tanhl, 0, 0x14000000000000000000000000000p-111L, 0, 0x1f9258260a71c1c7707e3c976e2d4p-113L},
	{"sinhl", sinhl, 0, 0x1e000000000000000000000000000p-108L, 0, 0x1370470aec28ec9e87c403b9c6e6dp-70L},
	{"coshl", coshl, 0, 0x1e000000000000000000000000000p-108L, 0, 0x1370470aec28ec9e87c404232269ep-70L},
	{"tanhl", tanhl, 0, 0x1e000000000000000000000000000p-108L, 0, 0x1fffffffffffffffffffff528f373p-113L},
	{"asinhl", asinhl, 0, 0x10000000000000000000000000000p-113L, 0, 0x1ecc2caec5160994be04204a968c7p-114L},
	{"asinhl", asinhl, 0, 0x18000000000000000000000000000p-111L, 0, 0x1d185b507edc0dfdf653c5b01df94p-112L},
	{"asinhl", asinhl, 0, 0x12a05f20000000000000000000000p-79L, 0, 0x17b810429a7c2a5d4073437aeabe1p-108L},
	{"asinhl", asinhl, 0, -0x10000000000000000000000000000p-122L, 0, -0x1fffffaaaaad1110fa35a45319262p-123L},
	{"acoshl", acoshl, 0, 0x18000000000000000000000000000p-112L, 0, 0x1ecc2caec5160994be04204a968c7p-113L},
	{"acoshl", acoshl, 0, 0x18000000000000000000000000000p-111L, 0, 0x1c34366179d426cc1b1f33d1ba4a3p-112L},
	{"acoshl", acoshl, 0, 0x12a05f20000000000000000000000p-79L, 0, 0x17b810429a7c2a5d405ba6d9de2bdp-108L},
	{"atanhl", atanhl, 0, 0x10000000000000000000000000000p-114L, 0, 0x1058aefa811451a7276bc2f82043bp-114L},
	{"atanhl", atanhl, 0, 0x18000000000000000000000000000p-113L, 0, 0x1f2272ae325a57546f69496cf261cp-113L},
	{"atanhl", atanhl, 0, -0x10000000000000000000000000000p-113L, 0, -0x1193ea7aad030a976a4198d55053bp-113L},
	{"erfl", erfl, 0, 0x10000000000000000000000000000p-114L, 0, 0x11af54e232d6089045b7816fa3530p-114L},
	{"erfl", erfl, 0, 0x10000000000000000000000000000p-112L, 0, 0x1af767a741088ac6d0110fdbb0d27p-113L},
	{"erfl", erfl, 0, 0x10000000000000000000000000000p-111L, 0, 0x1fd9ae142795e332e500320973468p-113L},
	{"erfl", erfl, 0, -0x18000000000000000000000000000p-111L, 0, -0x1fffd1ac4135f97babe87b35b3bd6p-113L},
	{"erfcl", erfcl, 0, 0x10000000000000000000000000000p-114L, 0, 0x1728558ee694fbb7dd243f482e568p-113L},
	{"erfcl", erfcl, 0, 0x10000000000000000000000000000p-112L, 0, 0x14226162fbddd4e4bfbbc0913cb64p-115L},
	{"erfcl", erfcl, 0, 0x14000000000000000000000000000p-110L, 0, 0x1b0c1a759f7738935ea5dea8e17aap-152L},
	{"erfcl", erfcl, 0, 0x14000000000000000000000000000p-109L, 0, 0x17d8a7f2a8a2cf9d37388c15c764bp-261L},
	{"erfcl", erfcl, 0, -0x10000000000000000000000000000p-111L, 0, 0x1fecd70a13caf19972801904b9a34p-112L},
	{"tgammal", tgammal, 0, 0x10000000000000000000000000000p-113L, 0, 0x1c5bf891b4ef6aa79c3b0520d5db9p-112L},
	{"tgammal", tgammal, 0, 0x18000000000000000000000000000p-112L, 0, 0x1c5bf891b4ef6aa79c3b0520d5db9p-113L},
	{"tgammal", tgammal, 0, -0x10000000000000000000000000000p-113L, 0, -0x1c5bf891b4ef6aa79c3b0520d5db9p-111L},
	{"tgammal", tgammal, 0, 0x14000000000000000000000000000p-109L, 0, 0x16260000000000000000000000000p-94L},
	{"tgammal", tgammal, 0, 0x12000000000000000000000000000p-110L, 0, 0x174371e7866c657d7e286a34ef6e2p-109L},
	{"tgammal", tgammal, 0, 0x1e800000000000000000000000000p-108L, 0, 0x1305adf049c817f43d9299ad37aa1p-7L},
	{"tgammal", tgammal, 0, -0x14000000000000000000000000000p-111L, 0, -0x1e3ff812e32182d4eae99f11f52e8p-113L},
	{"lgammal", lgammal, 0, 0x10000000000000000000000000000p-113L, 0, 0x1250d048e7a1bd0bd5f956c6a843fp-113L},
	{"lgammal", lgammal, 0, 0x19000000000000000000000000000p-106L, 0, 0x167225b487946205a0f759b9e0446p-104L},
	{"lgammal", lgammal, 0, -0x14000000000000000000000000000p-111L, 0, -0x1ccbf9f5ed0f1588ec36c2db7d385p-117L},
	{"lgammal", lgammal, 0, 0x12000000000000000000000000000p-110L, 0, 0x13a140a3a623cab8e8130d887b282p-111L},
	{"lgammal", lgammal, 0, 0x1f480000000000000000000000000p-104L, 0, 0x1460722086e6a4c6806b876d6b5a1p-101L},
};

static long double ulps(long double got, long double want)
{
	if (got == want)
		return 0;
	if (isnan(got) || isinf(got) || want == 0)
		return INFINITY;
	int e = ilogbl(want);
	if (e < LDBL_MIN_EXP - 1)
		e = LDBL_MIN_EXP - 1;
	return fabsl(got - want) / scalbnl(1.0L, e - (LDBL_MANT_DIG - 1));
}

static int check(const char *name, long double x, long double y, int two,
                 long double got, long double want)
{
	long double err = ulps(got, want);
	if (err <= MAX_ULPS)
		return 0;
	if (two)
		printf("%s(%La, %La) = %La, want %La (%Lg ulps)\n",
		       name, x, y, got, want, err);
	else
		printf("%s(%La) = %La, want %La (%Lg ulps)\n",
		       name, x, got, want, err);
	return 1;
}

int main(void)
{
	int failures = 0;
	for (size_t i = 0; i < sizeof cases / sizeof cases[0]; i++) {
		const struct ld_case *c = &cases[i];
		volatile long double x = c->x, y = c->y;
		long double got = c->f1 ? c->f1(x) : c->f2(x, y);
		failures += check(c->name, x, y, !c->f1, got, c->want);
	}

	/* lgammal reports the sign of gamma through signgam. */
	volatile long double neg = -2.5L;
	lgammal(neg);
	if (signgam != -1) {
		printf("lgammal(-2.5) set signgam to %d, want -1\n", signgam);
		failures++;
	}

	/* Special values that the double placeholders also got right must
	 * stay right. */
	volatile long double zero = 0.0L, one = 1.0L, inf = INFINITY;
	if (expl(zero) != 1.0L || logl(one) != 0.0L || expm1l(zero) != 0.0L ||
	    log1pl(zero) != 0.0L || !isinf(logl(zero)) || logl(zero) > 0 ||
	    !isnan(logl(-one)) || powl(zero, zero) != 1.0L ||
	    expl(-inf) != 0.0L || !isinf(expl(inf)) || !isnan(powl(-one * 2, 0.5L)) ||
	    tanhl(inf) != 1.0L || erfcl(inf) != 0.0L || !isinf(tgammal(zero))) {
		puts("binary128 special values failed");
		failures++;
	}

	if (failures) {
		printf("%d binary128 transcendental checks failed\n", failures);
		return 1;
	}
	puts("binary128 transcendental functions ok");
	return 0;
}
