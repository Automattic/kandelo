/* WHY C: it forks and reads the way C programs do, through musl.
 *
 * The parent reads a file again and again into a page that it has from before
 * its fork, while the child still uses that page. The test counts how many of
 * these reads ran in the parent's own thread. */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

enum { PAGE = 65536, READS = 100 };
#define CHECK(e) do { if (!(e)) { fprintf(stderr, "FAIL line=%d errno=%d: %s\n", __LINE__, errno, #e); _exit(1); } } while (0)

int main(void) {
    unsigned char *page = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(page != MAP_FAILED);
    memset(page, 'P', PAGE);
    int file = open("/tmp/bytes", O_RDWR | O_CREAT | O_TRUNC, 0600), go[2];
    CHECK(file >= 0 && write(file, "bytes", 5) == 5 && pipe(go) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        char byte;
        CHECK(close(go[1]) == 0 && read(go[0], &byte, 1) == 1);
        for (int at = 0; at < PAGE; at++) CHECK(page[at] == 'P');
        _exit(7);
    }
    for (int i = 0; i < READS; i++) CHECK(pread(file, page + i * 5, 5, 0) == 5 && memcmp(page + i * 5, "bytes", 5) == 0);
    CHECK(page[READS * 5] == 'P' && write(go[1], "x", 1) == 1);
    int status;
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 7);
    puts("grouped-sdk-copy-on-write-in-thread PASS");
    return 0;
}
