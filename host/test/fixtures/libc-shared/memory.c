/* Allocates in every way and frees nothing, so that neither it nor host.c
 * refers to free(). */
#define _GNU_SOURCE
#include <errno.h>
#include <malloc.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

int run(void)
{
    volatile size_t size = 768, alignment = 256;
    for (int round = 0; round < 50; round++) {
        void *memory[6] = {malloc(size), calloc(3, size / 3), aligned_alloc(alignment, size), memalign(alignment, size)};
        if (posix_memalign(&memory[4], alignment, size) || !(memory[5] = realloc(malloc(size / 2), size))) return 1;
        for (int at = 0; at < 6; at++) {
            if (!memory[at] || (at >= 2 && at <= 4 && (uintptr_t)memory[at] % alignment)) return 2;
            if (malloc_usable_size(memory[at]) < size) return 3;
            memset(memory[at], at, size);
        }
        for (int at = 0; at < 6; at++) if (((char *)memory[at])[size - 1] != at) return 4;
    }
    /* What host.c expects of a library. */
    srand48(5);
    setenv("SET_BY_LIBRARY", "yes", 1);
    errno = ENOENT;
    return 42;
}
