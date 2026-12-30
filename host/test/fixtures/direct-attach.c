/* Its first call that a program's own Worker serves makes that Worker attach
 * to the kernel. host/test/worker-supervisor-boot-area.test.ts. */
#include <stdio.h>
#include <time.h>

int main(void) {
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now) != 0) return 1;
    puts("attached");
    return 0;
}
