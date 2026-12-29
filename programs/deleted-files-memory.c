/* Files that are open or mapped keep their contents while the kernel turns the
 * memory of many deleted files into one piece. It does that when a program is
 * loaded, so this one executes itself. */
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

enum { FILES = 3000, LENGTH = 1500, KEPT = 100, MAPPED = 20000 };

#define CHECK(condition) \
    do { \
        if (!(condition)) { \
            fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #condition); \
            perror("errno"); \
            exit(1); \
        } \
    } while (0)

static void fill(char *bytes, size_t length, int seed)
{
    for (size_t i = 0; i < length; i++)
        bytes[i] = (char)(seed * 31 + i * 7 + i / 251);
}

static void check(int fd, size_t length, int seed)
{
    char actual[MAPPED], expected[MAPPED];
    fill(expected, length, seed);
    CHECK(pread(fd, actual, sizeof(actual), 0) == (ssize_t)length);
    CHECK(memcmp(actual, expected, length) == 0);
}

static int create(const char *path, size_t length, int seed)
{
    char bytes[MAPPED];
    int fd = open(path, O_CREAT | O_EXCL | O_RDWR, 0600);
    CHECK(fd >= 0);
    fill(bytes, length, seed);
    CHECK(write(fd, bytes, length) == (ssize_t)length);
    return fd;
}

static void path_of(char *path, int file)
{
    sprintf(path, "/work/file%d", file);
}

int main(int argc, char **argv)
{
    char path[64], name[16];
    if (argc == 3) {
        /* The program that was loaded: what it inherited is still right. */
        check(atoi(argv[1]), LENGTH, 1);
        check(atoi(argv[2]), MAPPED, 2);
        return 0;
    }
    int deleted = create("/work/deleted", LENGTH, 1);
    CHECK(unlink("/work/deleted") == 0);
    int shared_file = create("/work/shared", MAPPED, 2);
    char *shared = mmap(NULL, MAPPED, PROT_READ | PROT_WRITE, MAP_SHARED, shared_file, 0);
    CHECK(shared != MAP_FAILED);
    int private_file = create("/work/private", MAPPED, 3);
    char *private = mmap(NULL, MAPPED, PROT_READ | PROT_WRITE, MAP_PRIVATE, private_file, 0);
    CHECK(private != MAP_FAILED);
    CHECK(unlink("/work/private") == 0);

    for (int round = 0; round < 3; round++) {
        for (int file = 0; file < FILES; file++) {
            path_of(path, file);
            CHECK(close(create(path, LENGTH, file)) == 0);
        }
        /* Every 30th file stays, between those that go. */
        for (int file = 0; file < FILES; file++) {
            path_of(path, file);
            if (file % (FILES / KEPT) != 0)
                CHECK(unlink(path) == 0);
        }
        char descriptor[16];
        sprintf(name, "%d", deleted);
        sprintf(descriptor, "%d", shared_file);
        pid_t child = fork();
        CHECK(child >= 0);
        if (child == 0) {
            execl("/bin/deleted-files-memory", "deleted-files-memory", name, descriptor, (char *)NULL);
            _exit(127);
        }
        int status;
        CHECK(waitpid(child, &status, 0) == child && status == 0);

        char expected[MAPPED];
        fill(expected, MAPPED, 2);
        CHECK(memcmp(shared, expected, MAPPED) == 0);
        /* A write through the mapping reaches the file, and the next one too. */
        shared[round] ^= 1;
        CHECK(msync(shared, MAPPED, MS_SYNC) == 0);
        char byte;
        CHECK(pread(shared_file, &byte, 1, round) == 1 && byte == shared[round]);
        shared[round] ^= 1;
        CHECK(msync(shared, MAPPED, MS_SYNC) == 0);
        fill(expected, MAPPED, 3);
        CHECK(memcmp(private, expected, MAPPED) == 0);
        check(deleted, LENGTH, 1);
        check(shared_file, MAPPED, 2);
        check(private_file, MAPPED, 3);
        for (int file = 0; file < FILES; file += FILES / KEPT) {
            path_of(path, file);
            int fd = open(path, O_RDONLY);
            CHECK(fd >= 0);
            check(fd, LENGTH, file);
            CHECK(close(fd) == 0 && unlink(path) == 0);
        }
    }
    puts("contents stayed the same");
    return 0;
}
