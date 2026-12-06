// Compile-time checks that the compiler evaluates `real` as Kandelo's
// binary128. Compile with -o-; a failure stops the compile.
//
// The d-browser-bundle package runs this in the guest ldc2 before it builds
// DRuntime and Phobos there. The development SDK (sdk/d/build.sh) runs it
// in the build-machine LDC, which evaluates `real` in the build machine's
// long double.
module quad_precision;

static assert(real.mant_dig == 113, "Kandelo real requires a binary128 target");
static assert(0x1p-16494L > 0,
    "The compiler does not preserve binary128 subnormals at compile time.");
static assert(1.0L + 0x1p-112L > 1.0L,
    "The compiler does not keep all 113 binary128 significand bits at compile time.");
static assert(real.max == 0x1.ffffffffffffffffffffffffffffp+16383L,
    "The compiler's real.max is not the binary128 maximum.");
static assert(real.min_normal == 0x1p-16382L && real.epsilon == 0x1p-112L,
    "The compiler's real.min_normal or real.epsilon is not binary128's.");
static assert(1.0L / 3.0L == 0x1.5555555555555555555555555555p-2L,
    "The compiler does not round binary128 division at compile time.");
