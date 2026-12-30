typedef int32_t int_fast16_t;
typedef int32_t int_fast32_t;
typedef uint32_t uint_fast16_t;
typedef uint32_t uint_fast32_t;

#define INT_FAST16_MIN  INT32_MIN
#define INT_FAST32_MIN  INT32_MIN

#define INT_FAST16_MAX  INT32_MAX
#define INT_FAST32_MAX  INT32_MAX

#define UINT_FAST16_MAX UINT32_MAX
#define UINT_FAST32_MAX UINT32_MAX

/* wasm32 keeps Clang's C ABI, where intptr_t, ptrdiff_t and size_t are
 * long and unsigned long (musl's _Addr is long here), not int. C requires
 * each limit to have its type's promoted type, so these are long constants:
 * _Generic (SIZE_MAX, size_t: ...) and printf("%zu", SIZE_MAX) depend on it. */
#define INTPTR_MIN      (-1-0x7fffffffL)
#define INTPTR_MAX      0x7fffffffL
#define UINTPTR_MAX     0xffffffffUL
#define PTRDIFF_MIN     (-1-0x7fffffffL)
#define PTRDIFF_MAX     0x7fffffffL
#define SIZE_MAX        0xffffffffUL
