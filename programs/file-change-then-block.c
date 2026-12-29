/* Changes a file and then blocks for good, both without the kernel Worker's
 * help (docs/in-thread-kernel.md), so nothing but the change itself can make
 * the host look for it. Driven by host/node/test/vfs-changes.test.ts. */
#include <fcntl.h>
#include <stdio.h>
#include <unistd.h>

int main(void) {
    int never[2];
    char byte;
    int fd = open("/tmp/watched", O_WRONLY | O_CREAT, 0644);
    if (fd < 0 || pipe(never) != 0) { perror("setup"); return 1; }
    printf("ready\n");
    fflush(stdout);
    if (read(0, &byte, 1) != 1) return 1;
    /* The kernel Worker is still busy delivering that byte, and would pick up
     * a change made now. Nothing reports when it is done, hence the pause; a
     * short one can only make this test pass, not fail. */
    usleep(300 * 1000);
    if (write(fd, "changed", 7) != 7 || close(fd) != 0) { perror("change"); return 1; }
    read(never[0], &byte, 1);
    return 0;
}
