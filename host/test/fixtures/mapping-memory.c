/* What a mapping's memory holds: new pages are zero, a remapped range keeps
 * its bytes, and a mapping that fails leaves the old one alone. Also run by
 * scripts/test-wasmtime-smoke.sh. */
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <unistd.h>

#define PAGE 65536
#define CHECK(what) do { if (!(what)) { printf("line %d: %s (errno %d)\n", __LINE__, #what, errno); return 1; } } while (0)

static int holds(const unsigned char *at, size_t length, unsigned char value)
{
    for (size_t i = 0; i < length; i++) if (at[i] != value) return 0;
    return 1;
}

static unsigned char *map(void *at, size_t length, int flags)
{
    return mmap(at, length, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | flags, -1, 0);
}

int main(void)
{
    /* The break grows until something is mapped above it. */
    char *start = (char *)syscall(SYS_brk, 0);
    char *grown = (char *)syscall(SYS_brk, start + 3 * PAGE);
    if (grown == start + 3 * PAGE) memset(start, 5, 3 * PAGE);
    else CHECK(grown == start);

    /* More than the program's memory has at the start. */
    size_t large = 64 * PAGE;
    unsigned char *a = map(0, large, 0);
    CHECK(a != MAP_FAILED && holds(a, large, 0));
    memset(a, 7, large);

    /* The same addresses again. */
    CHECK(munmap(a, large) == 0);
    unsigned char *b = map(a, large, 0);
    CHECK(b == a && holds(b, large, 0));
    memset(b, 7, large);

    /* Over part of a mapping. */
    CHECK(map(b + PAGE, PAGE, MAP_FIXED) == b + PAGE);
    CHECK(holds(b, PAGE, 7) && holds(b + PAGE, PAGE, 0) && holds(b + 2 * PAGE, PAGE, 7));

    /* A move keeps the bytes, and what is added is zero. */
    unsigned char *wall = map(0, PAGE, 0);
    CHECK(wall != MAP_FAILED);
    unsigned char *c = map(0, 2 * PAGE, 0);
    CHECK(c != MAP_FAILED);
    memset(c, 9, 2 * PAGE);
    unsigned char *next = map(c + 2 * PAGE, PAGE, MAP_FIXED);
    CHECK(next == c + 2 * PAGE);
    CHECK(mremap(c, 2 * PAGE, 8 * PAGE, 0) == MAP_FAILED && errno == ENOMEM);
    unsigned char *d = mremap(c, 2 * PAGE, 8 * PAGE, MREMAP_MAYMOVE);
    CHECK(d != MAP_FAILED && d != c);
    CHECK(holds(d, 2 * PAGE, 9) && holds(d + 2 * PAGE, 6 * PAGE, 0));

    /* In place. */
    unsigned char *e = mremap(d, 8 * PAGE, 9 * PAGE, 0);
    CHECK(e == d && holds(d, 2 * PAGE, 9) && holds(d + 8 * PAGE, PAGE, 0));

    /* To a fixed address. */
    memset(b, 3, 4 * PAGE);
    CHECK(mremap(d, PAGE, 2 * PAGE, MREMAP_MAYMOVE | MREMAP_FIXED, b) == b);
    CHECK(holds(b, PAGE, 9) && holds(b + PAGE, PAGE, 0) && holds(b + 2 * PAGE, PAGE, 3));

    /* More than there can be. */
    CHECK(map(0, (size_t)3 << 30, 0) == MAP_FAILED && errno == ENOMEM);
    CHECK(holds(b, PAGE, 9));

    puts("MAPPING_MEMORY_PASS");
    return 0;
}
