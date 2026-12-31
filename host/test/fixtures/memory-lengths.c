/* What a program is told about a range of memory that is longer than its memory
 * can be. Built for 64 bits, which can name such a length. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <unistd.h>

#define PAGE ((size_t)65536)
#define GIB ((size_t)1 << 30)

static int failures;

static void expect(const char *call, size_t length, int failed, int error)
{
    if (failed && errno == error) return;
    printf("%s of %zx: %s, not %s\n", call, length, failed ? strerror(errno) : "success", strerror(error));
    failures++;
}

int main(void)
{
    static const size_t lengths[] = { 4 * GIB, 4 * GIB + PAGE, (size_t)1 << 40, (size_t)1 << 62, (size_t)-PAGE, (size_t)-1 };
    const int access = PROT_READ | PROT_WRITE, own = MAP_PRIVATE | MAP_ANONYMOUS;
    int fd = open("/tmp/mapped", O_RDWR | O_CREAT, 0600);
    char *at = mmap(0, 4 * PAGE, access, own, -1, 0);
    if (fd < 0 || at == MAP_FAILED) return 2;
    at[0] = 7;

    for (size_t i = 0; i < sizeof lengths / sizeof *lengths; i++) {
        size_t length = lengths[i];
#define EXPECT(name, call, failure, error) do { errno = 0; expect(name, length, (call) == (failure), error); } while (0)
        EXPECT("mmap", mmap(0, length, access, own, -1, 0), MAP_FAILED, ENOMEM);
        EXPECT("mmap at an address", mmap(at, length, access, own | MAP_FIXED, -1, 0), MAP_FAILED, ENOMEM);
        EXPECT("shared mmap", mmap(0, length, access, MAP_SHARED | MAP_ANONYMOUS, -1, 0), MAP_FAILED, ENOMEM);
        EXPECT("mmap of a file", mmap(0, length, access, MAP_SHARED, fd, 0), MAP_FAILED, ENOMEM);
        EXPECT("mremap", mremap(at, 4 * PAGE, length, MREMAP_MAYMOVE), MAP_FAILED, ENOMEM);
        /* No mapping is that long. */
        EXPECT("mremap from", mremap(at, length, PAGE, MREMAP_MAYMOVE), MAP_FAILED, EFAULT);
        EXPECT("munmap", munmap(at, length), -1, EINVAL);
        /* libc has no mprotect by default. */
        EXPECT("mprotect", syscall(SYS_mprotect, at, length, access), -1, ENOMEM);
        EXPECT("msync", msync(at, length, MS_SYNC), -1, ENOMEM);
        EXPECT("madvise", madvise(at, length, MADV_NORMAL), -1, ENOMEM);
        EXPECT("mlock", mlock(at, length), -1, ENOMEM);
        EXPECT("munlock", munlock(at, length), -1, ENOMEM);
    }
    if (at[0] != 7 || mlock(at, 4 * PAGE) || munlock(at, 4 * PAGE)) {
        printf("the mapping is not what it was\n");
        failures++;
    }

    /* A program may have more than 1 GiB, and lock all of it. */
    char *large = mmap(0, GIB + 4 * PAGE, access, own, -1, 0);
    if (large == MAP_FAILED || mlock(large + GIB, PAGE)) {
        printf("mlock above 1 GiB: %s\n", strerror(errno));
        failures++;
    }
    puts(failures ? "MEMORY_LENGTHS_FAIL" : "MEMORY_LENGTHS_PASS");
    return failures != 0;
}
