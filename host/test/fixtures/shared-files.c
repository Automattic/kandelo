/* Shared mappings of files in the directory argv[1], against descriptor I/O,
 * forked children, exec and exit. argv[2] is the path of this program. What
 * the host finds afterwards is in the files `kept`, `exited` and `execed`. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define PAGE 65536
#define RW (PROT_READ | PROT_WRITE)
#define CHECK(what) do { if (!(what)) { printf("line %d: %s (errno %d)\n", __LINE__, #what, errno); fflush(stdout); _exit(1); } } while (0)

static char *map(int fd, size_t length, int prot, int flags, off_t offset)
{
    char *at = mmap(0, length, prot, flags, fd, offset);
    CHECK(at != MAP_FAILED);
    return at;
}

static int create(const char *name, size_t length)
{
    int fd = open(name, O_RDWR | O_CREAT | O_TRUNC, 0600);
    CHECK(fd >= 0 && ftruncate(fd, length) == 0);
    return fd;
}

static char at(int fd, off_t offset)
{
    char byte = '?';
    CHECK(pread(fd, &byte, 1, offset) == 1);
    return byte;
}

static void finished(pid_t pid)
{
    int status;
    CHECK(pid > 0 && waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

/* Each call of a process brings what the others stored before it. */
static void until(volatile char *shared, char value)
{
    while (*shared != value) usleep(1000);
}

static void two_processes(char *shared, int fd)
{
    shared[0] = 'p';
    pid_t pid = fork();
    if (pid == 0) {
        CHECK(shared[0] == 'p' && shared[1] == 0);
        shared[2] = 'c';
        until(shared + 1, 'P');
        CHECK(shared[2] == 'c');
        shared[3] = 'C';
        _exit(0);
    }
    until(shared + 2, 'c');
    shared[1] = 'P';
    finished(pid);
    CHECK(memcmp(shared, "pPcC", 4) == 0);
    if (fd >= 0) CHECK(at(fd, 3) == 'C');
}

static void beside_descriptors(void)
{
    int fd = create("beside", 100), other = open("beside", O_RDWR);
    char *shared = map(fd, PAGE, RW, MAP_SHARED, 0), bytes[8];
    shared[10] = 'm';
    CHECK(at(other, 10) == 'm');
    CHECK(write(other, "wr", 2) == 2 && shared[0] == 'w' && shared[1] == 'r' && shared[10] == 'm');
    CHECK(pwrite(fd, "z", 1, 99) == 1 && shared[99] == 'z');
    CHECK(lseek(other, 9, SEEK_SET) == 9 && read(other, bytes, 2) == 2 && bytes[1] == 'm');

    char *private = map(other, PAGE, RW, MAP_PRIVATE, 0);
    CHECK(private[10] == 'm');
    private[10] = 'n';
    shared[11] = 's';
    CHECK(at(fd, 10) == 'm' && private[11] == 0);
    CHECK(munmap(private, PAGE) == 0);

    /* Shorter and longer again: what was cut off is gone. */
    CHECK(ftruncate(other, 50) == 0 && shared[99] == 0);
    shared[60] = 'x';
    CHECK(ftruncate(fd, 100) == 0 && shared[99] == 0 && at(fd, 99) == 0);
    CHECK(ftruncate(fd, 5) == 0 && shared[10] == 0 && shared[0] == 'w');
    close(open("beside", O_WRONLY | O_TRUNC));
    CHECK(shared[0] == 0);
    CHECK(munmap(shared, PAGE) == 0);
    close(fd);
    close(other);
}

static void without_name_or_descriptor(void)
{
    int fd = create("gone", PAGE);
    char *shared = map(fd, PAGE, RW, MAP_SHARED, 0);
    close(fd);
    CHECK(unlink("gone") == 0);
    CHECK(create("gone", 1) >= 0);
    shared[7] = 'g';
    CHECK(msync(shared, PAGE, MS_SYNC) == 0);
    pid_t pid = fork();
    if (pid == 0) {
        CHECK(shared[7] == 'g');
        shared[8] = 'h';
        _exit(0);
    }
    finished(pid);
    CHECK(shared[8] == 'h' && munmap(shared, PAGE) == 0);
}

static void changed_mappings(void)
{
    int fd = create("changed", 4 * PAGE);
    char *shared = map(fd, 3 * PAGE, RW, MAP_SHARED, PAGE);
    shared[0] = 'a';
    shared[PAGE] = 'b';
    shared[2 * PAGE] = 'c';
    CHECK(munmap(shared + PAGE, PAGE) == 0 && at(fd, 2 * PAGE) == 'b');
    shared[1] = 'd';
    shared[2 * PAGE + 1] = 'e';
    CHECK(msync(shared + 2 * PAGE, PAGE, MS_SYNC) == 0 && at(fd, 3 * PAGE + 1) == 'e');
    char *moved = mremap(shared, PAGE, 2 * PAGE, MREMAP_MAYMOVE);
    CHECK(moved != MAP_FAILED && moved[0] == 'a' && moved[1] == 'd' && moved[PAGE] == 'b');
    moved[PAGE + 1] = 'f';
    CHECK(at(fd, 2 * PAGE + 1) == 'f');
    /* Another mapping in its place, and the file keeps what it was given. */
    moved[2] = 'g';
    CHECK(mmap(moved, 2 * PAGE, RW, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0) == moved);
    CHECK(at(fd, PAGE + 2) == 'g' && moved[2] == 0);
    CHECK(munmap(moved, 2 * PAGE) == 0 && munmap(shared + 2 * PAGE, PAGE) == 0);
    close(fd);
}

/* A store counts as a write of the file, which others can tell. */
static void known_as_changed(void)
{
    const int F_FILE_VERSION = 0x4b01; /* F_KANDELO_FILE_VERSION */
    struct stat status;
    int fd = create("program", 8);
    CHECK(fchmod(fd, 04755) == 0);
    char *shared = map(fd, PAGE, RW, MAP_SHARED, 0);
    int version = fcntl(fd, F_FILE_VERSION);
    CHECK(version >= 0);
    shared[0] = 'v';
    /* A file of the host has no version so soon after a change. */
    CHECK(version == 0 || fcntl(fd, F_FILE_VERSION) != version);
    shared[1] = 'w';
    CHECK(msync(shared, PAGE, MS_SYNC) == 0);
    CHECK(fstat(fd, &status) == 0 && (status.st_mode & 07777) == 0755);
    CHECK(munmap(shared, PAGE) == 0);
    close(fd);
}

/* More than the kernel would keep a copy of. */
static void large_and_read_only(void)
{
    const size_t length = 20 << 20;
    int fd = create("large", length), reads = open("large", O_RDONLY), writes = open("large", O_WRONLY);
    CHECK(pwrite(fd, "end", 3, length - 3) == 3);
    char *shared = map(reads, length, PROT_READ, MAP_SHARED, 0);
    CHECK(memcmp(shared + length - 3, "end", 3) == 0);
    CHECK(pwrite(writes, "mid", 3, length / 2) == 3 && memcmp(shared + length / 2, "mid", 3) == 0);
    CHECK(munmap(shared, length) == 0);
    CHECK(mmap(0, PAGE, RW, MAP_SHARED, reads, 0) == MAP_FAILED && errno == EACCES);
    CHECK(mmap(0, PAGE, PROT_READ, MAP_SHARED, writes, 0) == MAP_FAILED && errno == EACCES);
    close(fd); close(reads); close(writes);
    CHECK(unlink("large") == 0);
}

int main(int argc, char **argv)
{
    CHECK(argc == 3);
    if (strcmp(argv[2], "execed") == 0) return 0;
    CHECK(chdir(argv[1]) == 0);
    int kept = create("kept", 8);
    char *shared = map(kept, PAGE, RW, MAP_SHARED, 0);
    two_processes(shared, kept);
    two_processes(map(-1, PAGE, RW, MAP_SHARED | MAP_ANONYMOUS, 0), -1);
    beside_descriptors();
    without_name_or_descriptor();
    changed_mappings();
    known_as_changed();
    large_and_read_only();

    /* Neither asks for the file to be written. */
    for (int executes = 0; executes < 2; executes++) {
        int fd = create(executes ? "execed" : "exited", 4);
        pid_t pid = fork();
        if (pid == 0) {
            memcpy(map(fd, PAGE, RW, MAP_SHARED, 0), "done", 4);
            if (executes) execl(argv[2], argv[0], argv[1], "execed", (char *)0);
            _exit(executes);
        }
        finished(pid);
        CHECK(at(fd, 3) == 'e');
    }
    memcpy(shared + 4, "main", 4);
    puts("SHARED_FILES_PASS");
    return 0;
}
