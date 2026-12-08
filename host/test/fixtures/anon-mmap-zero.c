/* Anonymous mappings must read as zero whether their pages are reused,
 * freshly grown, or a mix of both. */
#define _GNU_SOURCE
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>

#define PAGE 65536u

static int all_zero(const unsigned char *p, size_t n) {
    for (size_t i = 0; i < n; i++)
        if (p[i]) return 0;
    return 1;
}

static unsigned char *map(size_t n) {
    void *p = mmap(NULL, n, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    return p == MAP_FAILED ? NULL : p;
}

int main(void) {
    /* Reused pages: dirty a mapping, release it, map the same size again. */
    unsigned char *a = map(4 * PAGE);
    if (!a || !all_zero(a, 4 * PAGE)) { puts("FAIL fresh"); return 1; }
    memset(a, 0xab, 4 * PAGE);
    munmap(a, 4 * PAGE);
    unsigned char *b = map(4 * PAGE);
    if (!b || !all_zero(b, 4 * PAGE)) { puts("FAIL reuse"); return 1; }
    printf("reuse ok same=%d\n", a == b);

    /* A mapping that starts on dirty released pages and extends past the
     * current end of memory. */
    memset(b, 0xcd, 4 * PAGE);
    munmap(b, 4 * PAGE);
    unsigned char *c = map(64 * PAGE);
    if (!c || !all_zero(c, 64 * PAGE)) { puts("FAIL straddle"); return 1; }
    printf("straddle ok same=%d\n", b == c);

    /* mremap keeps the prefix and zeroes the new tail, moved or not. */
    memset(c, 0x5a, 64 * PAGE);
    unsigned char *d = mremap(c, 64 * PAGE, 96 * PAGE, MREMAP_MAYMOVE);
    if (d == MAP_FAILED) { puts("FAIL mremap"); return 1; }
    for (size_t i = 0; i < 64 * PAGE; i++)
        if (d[i] != 0x5a) { puts("FAIL mremap prefix"); return 1; }
    if (!all_zero(d + 64 * PAGE, 32 * PAGE)) { puts("FAIL mremap tail"); return 1; }
    puts("mremap ok");
    puts("PASS");
    return 0;
}
