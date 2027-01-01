/* full-disk <file> <file on the other filesystem>: fill the memory that files
 * share, and check that only the writes fail. */
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(condition) do { if (!(condition)) { \
    printf("line %d: %s (errno %d)\n", __LINE__, #condition, errno); exit(1); } } while (0)

static char block[4096];

static uint64_t free_bytes(const char *path) {
    struct statvfs fs;
    CHECK(statvfs(path, &fs) == 0);
    CHECK(fs.f_bavail <= fs.f_blocks);
    return (uint64_t)fs.f_bavail * fs.f_frsize;
}

/* A child and a full pipe need memory of the kernel's own. */
static void run_child(void) {
    int ends[2];
    CHECK(pipe(ends) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        for (int i = 0; i < 256; i++) if (write(ends[1], block, sizeof block) != sizeof block) _exit(1);
        _exit(0);
    }
    close(ends[1]);
    static char read_back[4096];
    long total = 0, count;
    while ((count = read(ends[0], read_back, sizeof read_back)) > 0) total += count;
    close(ends[0]);
    CHECK(total == 256L * 4096);
    int status;
    CHECK(waitpid(child, &status, 0) == child && status == 0);
}

int main(int argc, char **argv) {
    CHECK(argc == 3);
    const char *path = argv[1], *other = argv[2];
    memset(block, 'x', sizeof block);

    int file = open(path, O_CREAT | O_RDWR | O_TRUNC, 0644);
    CHECK(file >= 0);
    int second = open(other, O_CREAT | O_RDWR, 0644);
    CHECK(second >= 0);
    uint64_t before = free_bytes(path);

    /* A hole takes nothing. */
    struct stat st;
    CHECK(ftruncate(file, (off_t)1 << 40) == 0);
    CHECK(fstat(file, &st) == 0 && st.st_size == (off_t)1 << 40 && st.st_blocks == 0);
    CHECK(ftruncate(file, 0) == 0);

    /* One file can have nearly all of it. */
    uint64_t written = 0;
    ssize_t count;
    while ((count = write(file, block, sizeof block)) > 0) written += count;
    CHECK(count < 0 && errno == ENOSPC);
    CHECK(written > before - before / 20 && written < before + before / 20);
    CHECK(free_bytes(path) < sizeof block * 16);
    CHECK(free_bytes(other) < sizeof block * 16);

    /* Other files get none either, but what is there can change. */
    count = 1;
    for (int i = 0; i < 32 && count > 0; i++) count = write(second, block, sizeof block);
    CHECK(count < 0);
    CHECK(errno == ENOSPC);
    CHECK(pwrite(file, "changed", 7, 100) == 7);
    CHECK(fstat(file, &st) == 0 && (uint64_t)st.st_size == written);
    for (int i = 0; i < 20; i++) run_child();
    char seven[7];
    CHECK(pread(file, seven, 7, 100) == 7 && memcmp(seven, "changed", 7) == 0);

    CHECK(close(second) == 0 && unlink(other) == 0);
    CHECK(close(file) == 0 && unlink(path) == 0);
    CHECK(free_bytes("/") > before - before / 20);
    printf("%s ok\n", path);
    return 0;
}
