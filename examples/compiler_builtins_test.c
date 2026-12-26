/* compiler_builtins_test.c — call compiler builtins at runtime.
 *
 * Clang lowers __int128 multiply, shifts and conversions, complex multiply
 * and divide, __builtin_powi and every long double (fp128) operation to
 * builtins that the SDK provides from libc/glue/compiler_rt.c.
 * A builtin whose own body the optimizer turns back into the operation it
 * implements calls itself and recurses until the stack overflows; clang 23
 * did that to __multi3. This program calls every builtin in that file that
 * clang emits, except 128-bit division and modulo, which
 * int128_division_test.c covers. Every operand is a volatile read, so no
 * call is folded away at any optimization level. Results are exact values
 * computed independently with Python integers.
 */
#include <complex.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>

typedef unsigned __int128 u128;
typedef __int128 s128;
#define W(hi, lo) ((((u128)(hi)) << 64) | (u128)(lo))

static int failures;

static void check_u128(const char *what, int i, u128 got, u128 want) {
    if (got == want) return;
    failures++;
    printf("FAIL %s row %d: got %016llx%016llx want %016llx%016llx\n", what, i,
           (unsigned long long)(got >> 64), (unsigned long long)got,
           (unsigned long long)(want >> 64), (unsigned long long)want);
}

static void check_true(const char *what, int ok) {
    if (ok) return;
    failures++;
    printf("FAIL %s\n", what);
}

struct mul_row { u128 a, b, p; };

/* p = a * b mod 2^128 */
static const struct mul_row mul_rows[] = {
    { W(0x0123456789abcdefULL, 0xfedcba9876543210ULL), W(0, 0x0000000100000001ULL), W(0x8acf135788888888ULL, 0x7530eca876543210ULL) },
    { W(0, 0xffffffffffffffffULL), W(0, 0xffffffffffffffffULL), W(0xfffffffffffffffeULL, 0x0000000000000001ULL) },
    { W(0xdeadbeefcafebabeULL, 0x0123456789abcdefULL), W(0x1111111111111111ULL, 0xfedcba9876543210ULL), W(0xa3aa461511292b01ULL, 0x2236d88fe5618cf0ULL) },
    { W(0, 0x00000000ffffffffULL), W(0, 0xffffffff00000001ULL), W(0x00000000fffffffeULL, 0x00000001ffffffffULL) },
    { W(0xffffffffffffffffULL, 0xfffffffedcba9877ULL), W(0, 0x0000000987654321ULL), W(0xfffffffffffffff5ULL, 0x28828bd331e7cc57ULL) },
    { W(0xffffffffffffffffULL, 0xffffffffffffffffULL), W(0xffffffffffffffffULL, 0xffffffffffffffffULL), W(0, 1) },
};

struct shift_row { int n; u128 shl, lshr, ashr; };

/* Shifts of W(0x8123456789abcdef, 0xfedcba9876543210) by n. */
static const struct shift_row shift_rows[] = {
    { 1, W(0x02468acf13579bdfULL, 0xfdb97530eca86420ULL), W(0x4091a2b3c4d5e6f7ULL, 0xff6e5d4c3b2a1908ULL), W(0xc091a2b3c4d5e6f7ULL, 0xff6e5d4c3b2a1908ULL) },
    { 63, W(0xff6e5d4c3b2a1908ULL, 0), W(0x0000000000000001ULL, 0x02468acf13579bdfULL), W(0xffffffffffffffffULL, 0x02468acf13579bdfULL) },
    { 64, W(0xfedcba9876543210ULL, 0), W(0, 0x8123456789abcdefULL), W(0xffffffffffffffffULL, 0x8123456789abcdefULL) },
    { 65, W(0xfdb97530eca86420ULL, 0), W(0, 0x4091a2b3c4d5e6f7ULL), W(0xffffffffffffffffULL, 0xc091a2b3c4d5e6f7ULL) },
    { 127, W(0, 0), W(0, 1), W(0xffffffffffffffffULL, 0xffffffffffffffffULL) },
};

/* 2^64 + 2^11 is halfway between two doubles, and 2^64 + 2^40 between two
 * floats; both round to 2^64. The next integer up rounds up. */
static void convert_int128(void) {
    volatile u128 tie = W(1, 1 << 11), above = W(1, (1 << 11) + 1), top = ~(u128)0;
    volatile u128 float_tie = W(1, 1ULL << 40), float_above = W(1, (1ULL << 40) + 1);
    volatile s128 lowest = (s128)W(0x8000000000000000ULL, 0), small = -5;
    check_true("unsigned __int128 to double",
               (double)tie == 0x1p64 && (double)above == 0x1.0000000000001p64 && (double)top == 0x1p128);
    check_true("unsigned __int128 to float",
               (float)float_tie == 0x1p64f && (float)float_above == 0x1.000002p64f && isinf((float)top));
    check_true("unsigned __int128 to long double",
               (long double)above == 0x1p64L + 2049 && (long double)top == 0x1p128L);
    check_true("__int128 to floating point",
               (double)lowest == -0x1p127 && (float)small == -5 && (double)small == -5 &&
               (long double)lowest == -0x1p127L);

    volatile double d = -0x1.8p100, less = -0.75;
    volatile float f = 0x1.8p100f;
    volatile long double l = 0x1p100L + 1;
    check_u128("double to __int128", 0, (u128)(s128)d, -W(3ULL << 35, 0));
    check_u128("double to __int128", 1, (u128)(s128)less, 0);
    check_u128("float to __int128", 0, (u128)(s128)f, W(3ULL << 35, 0));
    check_u128("long double to __int128", 0, (u128)(s128)l, W(1ULL << 36, 1));
    check_u128("double to unsigned __int128", 0, (u128)-d, W(3ULL << 35, 0));
    check_u128("float to unsigned __int128", 0, (u128)f, W(3ULL << 35, 0));
    check_u128("long double to unsigned __int128", 0, (u128)l, W(1ULL << 36, 1));
}

/* C99 Annex G: (inf + 0i) * (1 + 1i) is infinite although the plain formula
 * gives a NaN part, as is a division by zero. */
#define CHECK_COMPLEX(type, make, real, imag) do {                             \
        volatile type _Complex a = make(1, 2), b = make(3, -4);                \
        volatile type _Complex infinite = make(INFINITY, 0), one = make(1, 1), zero = 0; \
        type _Complex product = a * b, quotient = b / one;                     \
        type _Complex corrected = infinite * one, by_zero = a / zero;          \
        check_true(#type " complex multiply", real(product) == 11 && imag(product) == 2); \
        check_true(#type " complex divide",                                    \
                   real(quotient) == (type)-0.5 && imag(quotient) == (type)-3.5); \
        check_true(#type " complex infinite product",                          \
                   isinf(real(corrected)) && isinf(imag(corrected)));          \
        check_true(#type " complex divide by zero",                            \
                   isinf(real(by_zero)) && isinf(imag(by_zero)));              \
    } while (0)

int main(void) {
    for (int i = 0; i < (int)(sizeof mul_rows / sizeof mul_rows[0]); i++) {
        volatile u128 a = mul_rows[i].a, b = mul_rows[i].b;
        /* Signed and unsigned multiply are the same __multi3 call; rows
         * with the top bit set cover negative operands. */
        check_u128("multiply", i, a * b, mul_rows[i].p);
    }
    {
        /* The 64x64 -> 128 widening multiply, the form musl's number
         * formatting and parsing paths use. */
        volatile uint64_t a = 0xfedcba9876543210ULL, b = 0x0123456789abcdefULL;
        check_u128("widening multiply", 0, (u128)a * b,
                   W(0x0121fa00ad77d742ULL, 0x2236d88fe5618cf0ULL));
    }

    for (int i = 0; i < (int)(sizeof shift_rows / sizeof shift_rows[0]); i++) {
        volatile u128 v = W(0x8123456789abcdefULL, 0xfedcba9876543210ULL);
        volatile int n = shift_rows[i].n;
        check_u128("shift left", i, v << n, shift_rows[i].shl);
        check_u128("logical shift right", i, v >> n, shift_rows[i].lshr);
        check_u128("arithmetic shift right", i, (u128)((s128)v >> n), shift_rows[i].ashr);
    }

    /* fp128: values whose results are exact, so these check that each
     * builtin runs and returns, not the rounding of the soft-float code. */
    volatile long double x = 1.5L, y = 2.25L, z = -7.0L, q = 4.0L;
    check_true("long double add", x + y == 3.75L);
    check_true("long double subtract", x - y == -0.75L);
    check_true("long double multiply", x * z == -10.5L);
    check_true("long double divide", y / q == 0.5625L);
    check_true("long double compare", z < x && x <= y && y > z && q >= q && x != y);
    /* musl's isunordered() is built from isnan(); the builtin is the
     * unordered fp128 comparison that clang lowers to __unordtf2. */
    volatile long double nan = __builtin_nanl("");
    check_true("long double unordered",
               __builtin_isunordered(nan, x) && !__builtin_isunordered(x, y));

    volatile long long i64 = -123456789012345LL;
    volatile unsigned long long u64 = 0xfedcba9876543210ULL;
    volatile int i32 = -2147483647;
    volatile unsigned u32 = 4000000000u;
    volatile double d = 0.1;
    volatile float f = 0.375f;
    volatile long double li = i64, lu = u64, l32 = i32, lu32 = u32, ld = d, lf = f;
    check_true("long long round trip", (long long)li == -123456789012345LL);
    check_true("unsigned long long round trip", (unsigned long long)lu == 0xfedcba9876543210ULL);
    check_true("int round trip", (int)l32 == -2147483647);
    check_true("unsigned round trip", (unsigned)lu32 == 4000000000u);
    check_true("double round trip", (double)ld == 0.1);
    check_true("float round trip", (float)lf == 0.375f);

    convert_int128();
    CHECK_COMPLEX(double, CMPLX, creal, cimag);
    CHECK_COMPLEX(float, CMPLXF, crealf, cimagf);
    CHECK_COMPLEX(long double, CMPLXL, creall, cimagl);

    volatile double pd = 1.5;
    volatile float pf = 2;
    volatile long double pl = -3;
    volatile int three = 3, minus_two = -2;
    check_true("powi", __builtin_powi(pd, three) == 3.375 &&
               __builtin_powif(pf, minus_two) == 0.25f && __builtin_powil(pl, three) == -27);

    volatile s128 half_max = W(0x4000000000000000ULL, 0), two = 2;
    s128 product;
    check_true("checked multiply overflow", __builtin_mul_overflow(half_max, two, &product));
    check_true("checked multiply",
               !__builtin_mul_overflow(-half_max, two, &product) &&
               (u128)product == W(0x8000000000000000ULL, 0));

    if (failures) return 1;
    printf("PASS compiler builtins\n");
    return 0;
}
