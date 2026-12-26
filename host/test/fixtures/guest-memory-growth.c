/* Maps and uses 128 MiB of anonymous memory, for
 * host/test/guest-memory-growth.test.ts. WHY C: the test exercises mmap as C
 * programs reach it, through musl. */
#define _GNU_SOURCE
#include <stdio.h>
#include <sys/mman.h>

#define LARGE (128u << 20)

int main(void)
{
    char *map = mmap(NULL, LARGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (map == MAP_FAILED || map[0] || map[LARGE - 1]) return 1;
    map[0] = map[LARGE - 1] = 1;
    /* Above it, at an address of the program's choosing. */
    char *fixed = mmap(map + LARGE, 65536, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
    if (fixed != map + LARGE) return 2;
    fixed[65535] = 1;
    if (munmap(map, LARGE + 65536) != 0) return 3;
    puts("ok");
    return 0;
}
