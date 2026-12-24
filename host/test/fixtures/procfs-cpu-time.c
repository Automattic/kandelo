/* /proc/stat, /proc/<pid>/stat and /proc/<pid>/statm report the CPU time and
 * size of a program that uses some, its own and another process's. A process's
 * entries belong to its effective user. */
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void fail(const char *what) { printf("FAIL %s\n", what); exit(1); }

static void spin(double seconds)
{
    struct timespec start, now;
    volatile unsigned work = 0;
    clock_gettime(CLOCK_MONOTONIC, &start);
    do {
        for (int i = 0; i < 100000; i++) work += i;
        clock_gettime(CLOCK_MONOTONIC, &now);
    } while (now.tv_sec - start.tv_sec + (now.tv_nsec - start.tv_nsec) / 1e9 < seconds);
}

static unsigned long long machine(unsigned long long *idle)
{
    unsigned long long user, nice, system;
    FILE *file = fopen("/proc/stat", "r");
    if (!file || fscanf(file, "cpu %llu %llu %llu %llu", &user, &nice, &system, idle) != 4)
        fail("/proc/stat");
    fclose(file);
    return user + nice + system;
}

static unsigned long process(int pid)
{
    char path[64], line[512];
    unsigned long user, system;
    snprintf(path, sizeof path, "/proc/%d/stat", pid);
    FILE *file = fopen(path, "r");
    if (!file || !fgets(line, sizeof line, file)) fail(path);
    fclose(file);
    if (sscanf(strrchr(line, ')'), ") %*c %*d %*d %*d %*d %*d %*u %*u %*u %*u %*u %lu %lu",
               &user, &system) != 2) fail("the fields of /proc/<pid>/stat");
    return user + system;
}

static unsigned long pages(int pid)
{
    char path[64];
    unsigned long size;
    snprintf(path, sizeof path, "/proc/%d/statm", pid);
    FILE *file = fopen(path, "r");
    if (!file || fscanf(file, "%lu", &size) != 1) fail(path);
    fclose(file);
    return size;
}

static uid_t owner(int pid)
{
    char path[64];
    struct stat by_path, by_fd;
    snprintf(path, sizeof path, "/proc/%d/stat", pid);
    FILE *file = fopen(path, "r");
    if (!file || stat(path, &by_path) || fstat(fileno(file), &by_fd)) fail(path);
    fclose(file);
    if (by_path.st_uid != by_fd.st_uid) fail("stat and fstat name different owners");
    return by_path.st_uid;
}

int main(void)
{
    unsigned long long idle, later_idle;
    unsigned long long busy = machine(&idle);
    unsigned long own = process(getpid());
    /* 0.3 s is 30 ticks; ask for fewer, as others share the processors. */
    spin(0.3);
    if (process(getpid()) < own + 20) fail("own CPU time did not grow");
    unsigned long long later = machine(&later_idle);
    if (later < busy + 20) fail("the machine's CPU time did not grow");
    if (later_idle < idle) fail("idle time went back");

    unsigned long size = pages(getpid());
    /* volatile: the compiler may otherwise drop an unused allocation. */
    char *volatile block = malloc(4 << 20);
    if (!block) fail("malloc");
    if (pages(getpid()) < size + 64) fail("the size did not grow by 4 MiB");

    int ready[2];
    char byte;
    if (pipe(ready)) fail("pipe");
    pid_t child = fork();
    if (child == 0) {
        if (setgid(1000) || setuid(1000)) _exit(1);
        spin(0.3);
        write(ready[1], "x", 1);
        pause();
        _exit(0);
    }
    if (read(ready[0], &byte, 1) != 1) fail("read");
    if (process(child) < 20) fail("the child's CPU time");
    if (pages(child) == 0) fail("the child's size");
    if (owner(getpid()) != geteuid()) fail("the owner of its own entries");
    if (owner(child) != 1000) fail("the owner of the child's entries");
    busy = machine(&idle);
    kill(child, SIGKILL);
    waitpid(child, NULL, 0);
    if (machine(&idle) < busy) fail("a reaped child's time went back");
    puts("PROCFS_CPU_TIME_PASS");
    return 0;
}
