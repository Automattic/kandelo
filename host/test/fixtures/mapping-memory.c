/* What a mapping's memory holds: new pages are zero, a remapped range keeps
 * its bytes, a private file mapping has the file's, an attached segment has
 * the segment's, and a mapping that fails leaves the old one alone. Also run by
 * scripts/test-wasmtime-smoke.sh. */
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/mman.h>
#include <sys/shm.h>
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

static int files(int shares)
{
    size_t length = 2 * PAGE + 10;
    static unsigned char bytes[2 * PAGE + 10];
    for (size_t i = 0; i < length; i++) bytes[i] = i % 251 + 1;
    int fd = memfd_create("mapped", 0);
    CHECK(fd >= 0 && write(fd, bytes, length) == (ssize_t)length);

    /* Where something else was before. */
    unsigned char *used = map(0, 4 * PAGE, 0);
    CHECK(used != MAP_FAILED);
    memset(used, 7, 4 * PAGE);
    CHECK(munmap(used, 4 * PAGE) == 0);
    unsigned char *a = mmap(used, 4 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, PAGE);
    CHECK(a == used && memcmp(a, bytes + PAGE, length - PAGE) == 0);
    CHECK(holds(a + length - PAGE, 5 * PAGE - length, 0));

    /* It is a copy. */
    a[0] = 99;
    CHECK(pread(fd, bytes, 1, PAGE) == 1 && bytes[0] != 99);

    /* The last store through a shared mapping is in the file by then. */
    if (shares) {
        unsigned char *shared = mmap(0, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        CHECK(shared != MAP_FAILED);
        shared[1] = 98;
        unsigned char *b = mmap(0, PAGE, PROT_READ, MAP_PRIVATE, fd, 0);
        CHECK(b != MAP_FAILED && b[0] == 1 && b[1] == 98 && b[2] == 3);
    }

    /* What cannot be mapped changes nothing. */
    int ends[2];
    CHECK(pipe(ends) == 0);
    a[PAGE] = 97;
    CHECK(mmap(a, PAGE, PROT_READ, MAP_PRIVATE | MAP_FIXED, ends[0], 0) == MAP_FAILED && errno == ENODEV);
    CHECK(a[0] == 99 && a[PAGE] == 97);
    return 0;
}

static unsigned long attached(int id)
{
    struct shmid_ds status;
    return shmctl(id, IPC_STAT, &status) == 0 ? status.shm_nattch : 999;
}

static int segments(void)
{
    size_t length = PAGE + 100;
    int id = shmget(IPC_PRIVATE, length, IPC_CREAT | 0600);
    CHECK(id >= 0);
    unsigned char *used = map(0, 2 * PAGE, 0);
    CHECK(used != MAP_FAILED);
    memset(used, 7, 2 * PAGE);
    CHECK(munmap(used, 2 * PAGE) == 0);

    unsigned char *a = shmat(id, used, 0);
    CHECK(a == used && holds(a, 2 * PAGE, 0) && attached(id) == 1);
    memset(a, 5, length);
    /* Nobody else was there to see that store until now. */
    unsigned char *b = shmat(id, 0, SHM_RDONLY);
    CHECK(b != (void *)-1 && b != a);
    CHECK(holds(b, length, 5) && holds(b + length, 2 * PAGE - length, 0));

    /* A place that is taken is refused, and counts for nothing. */
    CHECK(shmat(id, a, 0) == (void *)-1 && errno == EINVAL);
    CHECK(shmat(id + 1000, 0, 0) == (void *)-1 && errno == EINVAL);
    CHECK(attached(id) == 2 && holds(a, length, 5));

    a[0] = 6;
    CHECK(attached(id) == 2 && b[0] == 6);
    CHECK(shmdt(a) == 0 && attached(id) == 1 && shmdt(b) == 0 && attached(id) == 0);
    a = shmat(id, 0, 0);
    CHECK(a != (void *)-1 && a[0] == 6 && holds(a + 1, length - 1, 5));
    CHECK(shmctl(id, IPC_RMID, 0) == 0 && shmdt(a) == 0);
    return 0;
}

/* With an argument also maps a file as shared, which the Wasmtime host does
 * not support yet: the host still has to report such a mapping to the kernel. */
int main(int argc, char **argv)
{
    (void)argv;
    if (files(argc > 1) || segments()) return 1;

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

    /* More than there is room for: all that a program may ever have, and it
     * uses some already. A 32-bit libc refuses more than half of that itself. */
    size_t most = (size_t)65535 * PAGE;
    CHECK(map(0, most, 0) == MAP_FAILED && errno == ENOMEM);
    CHECK(holds(b, PAGE, 9));

    puts("MAPPING_MEMORY_PASS");
    return 0;
}
