/* binary16 conversions through the compiler's half-precision builtins
 * (__truncsfhf2, __truncdfhf2 and __extendhfsf2). */
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

static uint16_t half_bits(volatile __fp16 *h)
{
    uint16_t bits;
    memcpy(&bits, (const void *)h, sizeof bits);
    return bits;
}

static uint16_t from_float(float value)
{
    volatile float source = value;
    volatile __fp16 h = source;
    return half_bits(&h);
}

static uint16_t from_double(double value)
{
    volatile double source = value;
    volatile __fp16 h = source;
    return half_bits(&h);
}

static float to_float(uint16_t bits)
{
    volatile __fp16 h;
    memcpy((void *)&h, &bits, sizeof bits);
    return h;
}

static uint32_t float_bits(float value)
{
    uint32_t bits;
    memcpy(&bits, &value, sizeof bits);
    return bits;
}

static float float_from_bits(uint32_t bits)
{
    float value;
    memcpy(&value, &bits, sizeof value);
    return value;
}

#define EXPECT(cond, what)                                                     \
    do {                                                                       \
        if (!(cond)) {                                                         \
            fprintf(stderr, "binary16 %s failed\n", what);                     \
            return 1;                                                          \
        }                                                                      \
    } while (0)

int main(void)
{
    EXPECT(from_float(1.0f) == 0x3c00 && from_float(-2.0f) == 0xc000 &&
           from_float(0.0f) == 0x0000 && from_float(-0.0f) == 0x8000,
           "exact narrowing");
    EXPECT(from_float(65504.0f) == 0x7bff && from_float(65519.0f) == 0x7bff &&
           from_float(65520.0f) == 0x7c00 && from_float(-1e10f) == 0xfc00,
           "overflow rounding");
    EXPECT(from_float(1.0f + 0x1p-11f) == 0x3c00 &&
           from_float(1.0f + 0x3p-11f) == 0x3c02,
           "ties to even");
    EXPECT(from_float(0x1p-24f) == 0x0001 && from_float(0x1p-25f) == 0x0000 &&
           from_float(0x1.8p-25f) == 0x0001 && from_float(0x1p-14f) == 0x0400 &&
           from_float(0x3ff.8p-24f) == 0x0400 && from_float(0x1p-26f) == 0x0000,
           "subnormal narrowing");
    EXPECT(from_float(float_from_bits(0x7f800000)) == 0x7c00 &&
           from_float(float_from_bits(0xffc01000)) == 0xfe00 &&
           from_float(float_from_bits(0x7f802000)) == 0x7e01,
           "infinity and NaN narrowing");

    /* A double just above a binary16 tie must not round through float. */
    EXPECT(from_double(1.0 + 0x1p-11 + 0x1p-40) == 0x3c01 &&
           from_double(0.1) == 0x2e66 && from_double(0x1p-1074) == 0x0000 &&
           from_double(65520.0) == 0x7c00,
           "double narrowing");

    EXPECT(to_float(0x0001) == 0x1p-24f && to_float(0x03ff) == 0x3ffp-24f &&
           to_float(0x7bff) == 65504.0f && to_float(0xc000) == -2.0f &&
           isinf(to_float(0x7c00)) && signbit(to_float(0x8000)) &&
           float_bits(to_float(0xfe01)) == 0xffc02000,
           "widening");

    for (uint32_t bits = 0; bits <= 0xffff; bits++) {
        uint16_t h = (uint16_t)bits;
        if ((h & 0x7c00) == 0x7c00 && (h & 0x3ff))
            continue;
        if (from_float(to_float(h)) != h) {
            fprintf(stderr, "binary16 round trip failed for 0x%04x\n", h);
            return 1;
        }
    }
    puts("binary16 conversions ok");
    return 0;
}
