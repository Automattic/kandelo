/* Map 512 MiB, use two pages of it, and wait, so a harness can see what the
 * mapping costs the host. Memory reused after munmap() must read as zeros. */
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#define BIG (512u << 20)
#define SMALL (4u << 20)

static unsigned char *map(size_t length) {
    void *address = mmap(NULL, length, PROT_READ | PROT_WRITE,
                         MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    return address == MAP_FAILED ? NULL : address;
}

static int all_zero(const unsigned char *bytes, size_t length) {
    for (size_t i = 0; i < length; i++)
        if (bytes[i] != 0) return 0;
    return 1;
}

int main(void) {
    /* A used range and its neighbour above, which grows the memory: the
     * second mapping covers both old pages and new ones. */
    unsigned char *used = map(SMALL);
    if (used == NULL) return 1;
    memset(used, 0xa5, SMALL);
    if (munmap(used, SMALL) != 0) return 2;
    unsigned char *reused = map(2 * SMALL);
    if (reused == NULL) return 3;
    int overlaps = reused <= used && used < reused + 2 * SMALL;
    if (!all_zero(reused, 2 * SMALL)) return 4;

    unsigned char *big = map(BIG);
    if (big == NULL) return 5;
    if (big[0] != 0 || big[BIG / 2] != 0 || big[BIG - 1] != 0) return 6;
    big[0] = big[BIG - 1] = 1;

    printf("mapped overlaps=%d\n", overlaps);
    fflush(stdout);
    char byte;
    return read(STDIN_FILENO, &byte, 1) == 0 ? 0 : 7;
}
