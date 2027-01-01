/* A program that allocates with one function (-D<FUNCTION>) and never frees.
 * Such a program gets musl's simple malloc, unless it needs the real one. */
#define _GNU_SOURCE
#include <malloc.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

/* Kept from the compiler, which knows what the functions promise. */
static volatile size_t size = 768, alignment = 256;

static unsigned char *get(void)
{
#if defined POSIX_MEMALIGN
    void *memory;
    return posix_memalign(&memory, alignment, size) ? 0 : memory;
#elif defined ALIGNED_ALLOC
    return aligned_alloc(alignment, size);
#elif defined MEMALIGN
    return memalign(alignment, size);
#elif defined CALLOC
    return calloc(3, size / 3);
#elif defined REALLOC
    unsigned char *memory = malloc(size / 2);
    if (!memory) return 0;
    memset(memory, 7, size / 2);
    memory = realloc(memory, size);
    for (size_t i = 0; memory && i < size / 2; i++) if (memory[i] != 7) return 0;
    return memory;
#elif defined USABLE_SIZE
    void *memory = malloc(size);
    return memory && malloc_usable_size(memory) >= size ? memory : 0;
#elif defined ALIGNED_AND_CALLOC
    /* calloc asks the real malloc whether its memory is 0 already. */
    return aligned_alloc(alignment, size) ? calloc(3, size / 3) : 0;
#else
    return malloc(size);
#endif
}

int main(void)
{
    unsigned char *last = 0;
    for (int round = 0; round < 50; round++) {
        unsigned char *memory = get();
        if (!memory || memory == last) return 1;
#if defined POSIX_MEMALIGN || defined ALIGNED_ALLOC || defined MEMALIGN
        if ((uintptr_t)memory % alignment) return 2;
#endif
#if defined CALLOC || defined ALIGNED_AND_CALLOC
        for (size_t i = 0; i < size; i++) if (memory[i]) return 3;
#endif
        memset(memory, 0xa5, size);
        last = memory;
    }
    return 0;
}
