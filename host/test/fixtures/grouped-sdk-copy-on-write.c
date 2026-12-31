/* WHY C: it forks the way C programs do, through musl and the grouped SDK.
 *
 * What a group's copy-on-write attribute changes. Run with `shares` in a
 * group that has it and with `copies` in one that has not. Either way the two
 * processes have the same bytes after fork, and neither sees what the other
 * writes; only what the child costs its group differs. */
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>
#include <kandelo/memgroup.h>

enum { PAGE = 65536, PAGES = 64 };
#define CHECK(e) do { if (!(e)) { fprintf(stderr, "FAIL line=%d errno=%d: %s\n", __LINE__, errno, #e); _exit(1); } } while (0)

static int allocated_pages(void) {
    struct memgroup_stat stat = { .fd = MEMGROUP_NO_FD };
    CHECK(__kandelo_memgroup_v1(&stat, sizeof stat, MEMGROUP_OP_STAT) >= 0);
    return (int)(stat.allocated_bytes / PAGE);
}

static void check_filled(const volatile unsigned char *pages, int from, int to, int value) {
    for (int page = from; page < to; page++)
        for (int at = 0; at < PAGE; at += 4093) CHECK(pages[page * PAGE + at] == value);
}

int main(int argc, char **argv) {
    CHECK(argc == 2);
    int shares = strcmp(argv[1], "shares") == 0;
    CHECK(shares || strcmp(argv[1], "copies") == 0);
    unsigned char *pages = mmap(NULL, PAGES * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(pages != MAP_FAILED);
    memset(pages, 'P', PAGES * PAGE);
    int go[2], done[2];
    CHECK(pipe(go) == 0 && pipe(done) == 0);
    int alone = allocated_pages();
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        char byte;
        CHECK(close(go[1]) == 0 && close(done[0]) == 0);
        check_filled(pages, 0, PAGES, 'P');
        /* The count is the whole group's, and the parent gives pages back
         * until its fork returns. After that it only waits. */
        CHECK(read(go[0], &byte, 1) == 1);
        int cost = allocated_pages() - alone;
        if (shares) CHECK(cost < PAGES);
        else CHECK(cost >= PAGES);
        /* Its writes cost a page each where fork shared them. */
        int before = allocated_pages();
        memset(pages, 'C', 8 * PAGE);
        CHECK(allocated_pages() - before == (shares ? 8 : 0));
        check_filled(pages, 0, 8, 'C');
        CHECK(write(done[1], "c", 1) == 1);
        CHECK(read(go[0], &byte, 1) == 1);
        /* The parent has written these since. */
        check_filled(pages, 8, PAGES, 'P');
        _exit(23);
    }
    char byte;
    /* A child that fails must not leave this waiting for it. */
    CHECK(close(go[0]) == 0 && close(done[1]) == 0);
    CHECK(write(go[1], "r", 1) == 1);
    CHECK(read(done[0], &byte, 1) == 1);
    check_filled(pages, 0, PAGES, 'P');
    /* The child has its own of the first eight, so the parent is their only
     * user and needs no copy. */
    int before = allocated_pages();
    memset(pages, 'Q', 8 * PAGE);
    CHECK(allocated_pages() == before);
    memset(pages + 8 * PAGE, 'Q', 8 * PAGE);
    CHECK(allocated_pages() - before == (shares ? 8 : 0));
    CHECK(write(go[1], "g", 1) == 1);
    int status;
    CHECK(waitpid(child, &status, 0) == child);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 23);
    check_filled(pages, 0, 16, 'Q');
    check_filled(pages, 16, PAGES, 'P');
    CHECK(munmap(pages, PAGES * PAGE) == 0);
    printf("grouped-sdk-copy-on-write PASS %s\n", argv[1]);
    return 0;
}
