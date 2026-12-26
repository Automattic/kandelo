#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <setjmp.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

/* `/shared` is a directory of the machine that runs the kernel. */
static int use_shared_directory(void)
{
    char text[32] = "";
    struct stat status, again;
    int fd = open("/shared/from-host", O_RDWR | O_APPEND);
    if (fd < 0 || read(fd, text, sizeof text) != 5 || memcmp(text, "host\n", 5))
        return 20;
    if (write(fd, "guest\n", 6) != 6 || lseek(fd, 0, SEEK_CUR) != 11 || pread(fd, text, 6, 5) != 6 ||
        memcmp(text, "guest\n", 6) || close(fd))
        return 21;

    if (mkdir("/shared/deep", 0700) || mkdir("/shared/deep/er", 0750) || chdir("/shared/deep/er"))
        return 22;
    fd = open("made", O_CREAT | O_EXCL | O_RDWR, 0640);
    if (fd < 0 || pwrite(fd, "0123456789", 10, 0) != 10 || ftruncate(fd, 4) || fsync(fd) ||
        fstat(fd, &status) || status.st_size != 4 || (status.st_mode & 07777) != 0640 || status.st_uid)
        return 23;
    if (fchmod(fd, 04711) || chown("made", 7, 8) || stat("/shared/deep/er/../er/made", &again) ||
        (again.st_mode & 07777) != 0711 || again.st_uid != 7 || again.st_gid != 8 ||
        again.st_ino != status.st_ino || again.st_dev != status.st_dev)
        return 24;
    if (open("made", O_CREAT | O_EXCL | O_WRONLY, 0600) >= 0 || errno != EEXIST)
        return 25;

    if (symlink("er/made", "../link") || readlink("../link", text, sizeof text) != 7 || memcmp(text, "er/made", 7) ||
        stat("../link", &again) || again.st_ino != status.st_ino || lstat("../link", &again) || !S_ISLNK(again.st_mode))
        return 26;
    if (link("made", "second") || rename("made", "/shared/renamed") || unlink("second") ||
        stat("made", &again) == 0 || errno != ENOENT)
        return 27;
    if (rename("/shared/renamed", "/renamed") == 0 || errno != EXDEV)
        return 28;
    const struct timespec times[2] = { { .tv_sec = 5, .tv_nsec = 6 }, { .tv_sec = -7, .tv_nsec = 8 } };
    if (utimensat(AT_FDCWD, "/shared/renamed", times, 0) || stat("/shared/renamed", &again) ||
        again.st_atim.tv_sec != 5 || again.st_mtim.tv_sec != -7 || again.st_mtim.tv_nsec != 8)
        return 29;

    /* The link leaves the directory natively. Here it names the guest's own /probe-outside, which is missing. */
    if (open("/shared/escape", O_RDONLY) >= 0 || errno != ENOENT)
        return 30;
    if (rmdir("/shared/deep") == 0 || errno != ENOTEMPTY || chdir("/") || rmdir("/shared/deep/er"))
        return 31;

    DIR *directory = opendir("/shared");
    int found = 0;
    for (struct dirent *entry; directory && (entry = readdir(directory));) {
        if (!strcmp(entry->d_name, "deep"))
            found |= entry->d_type == DT_DIR ? 1 : 64;
        if (!strcmp(entry->d_name, "renamed"))
            found |= entry->d_ino == status.st_ino ? 2 : 64;
        if (!strcmp(entry->d_name, "from-host") || !strcmp(entry->d_name, "escape"))
            found |= entry->d_name[0] == 'f' ? 4 : 8;
    }
    if (!directory || closedir(directory) || found != 15)
        return 32;
    return 0;
}

int main(int argc, char **argv)
{
    if (argc == 1 && !strcmp(argv[0], "terminate-guest")) {
        raise(SIGTERM);
        return 8;
    }
    if (argc == 2 && !strcmp(argv[0], "build-guest")) {
        const char *environment = getenv("KANDELO_BUILD_TEST");
        if (strcmp(argv[1], "arg with spaces") || !environment || strcmp(environment, "guest environment"))
            return 4;
        jmp_buf jump;
        int jumped = setjmp(jump);
        if (jumped == 0)
            longjmp(jump, 13);
        if (jumped != 13)
            return 6;
        if (write(STDOUT_FILENO, argv[1], strlen(argv[1])) != (ssize_t)strlen(argv[1]) ||
            write(STDERR_FILENO, environment, strlen(environment)) != (ssize_t)strlen(environment))
            return 5;
        return 7;
    }
    if (argc == 1 && !strcmp(argv[0], "deferred-guest")) {
        char text[32];
        int fd = open("/deferred", O_RDONLY);
        ssize_t count = read(fd, text, sizeof text);
        if (count < 0)
            return errno == EIO ? 41 : 42;
        return write(STDOUT_FILENO, text, count) == count ? 0 : 43;
    }
    if (argc == 2 && !strcmp(argv[0], "saved-guest")) {
        /* Print what earlier guests added, then add a line. */
        char text[64];
        int fd = open("/probe", O_RDWR);
        ssize_t count = read(fd, text, sizeof text);
        if (count < 0 || write(STDOUT_FILENO, text, count) != count)
            return 51;
        ssize_t length = strlen(argv[1]);
        return write(fd, argv[1], length) == length && write(fd, "\n", 1) == 1 && close(fd) == 0 ? 0 : 52;
    }
    if (argc == 1 && !strcmp(argv[0], "directory-guest"))
        return use_shared_directory();
    char buffer[8];
    int fd = open("/probe", O_RDONLY);
    if (fd < 0)
        return 1;
    struct stat metadata;
    /* The runner's image packs /probe into one 4 KiB direct block. */
    if (fstat(fd, &metadata) != 0 || metadata.st_blksize <= 0 ||
        metadata.st_blocks != 4096 / 512)
        return 9;
    if (read(fd, buffer, sizeof buffer) != sizeof buffer ||
        memcmp(buffer, "kandelo\n", sizeof buffer) != 0 || close(fd) != 0)
        return 2;

    const struct timespec delay = { .tv_nsec = 10000000 };
    if (nanosleep(&delay, 0) != 0)
        return 3;
    struct timespec thread_time, process_time;
    if (clock_gettime(CLOCK_THREAD_CPUTIME_ID, &thread_time) != 0 ||
        clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &process_time) != 0)
        return 9;
    if (process_time.tv_sec < thread_time.tv_sec ||
        (process_time.tv_sec == thread_time.tv_sec && process_time.tv_nsec < thread_time.tv_nsec))
        return 10;
    return 0;
}
