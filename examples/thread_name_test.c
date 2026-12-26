/*
 * Thread names are per thread, as on Linux, where prctl(PR_SET_NAME)
 * comes from: a thread that names itself keeps the process's name
 * (/proc/self/comm is the leader's), a new thread starts with its
 * creator's name, and each thread reads back its own.
 *
 * WHY C: SDL, SpiderMonkey and other C and C++ libraries name their
 * threads through pthread_setname_np() and prctl(); this calls them the
 * way those consumers do.
 */
#define _GNU_SOURCE

#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/prctl.h>
#include <unistd.h>

static char inherited[16];
static char renamed[16];
static int worker_failed;

static int read_comm(char *out, size_t size)
{
    int fd = open("/proc/self/comm", O_RDONLY);
    if (fd < 0) return -1;
    ssize_t length = read(fd, out, size - 1);
    close(fd);
    if (length < 0) return -1;
    out[length] = '\0';
    return 0;
}

static void *worker(void *argument)
{
    (void)argument;
    if (prctl(PR_GET_NAME, inherited, 0, 0, 0) != 0) worker_failed = 1;
    if (pthread_setname_np(pthread_self(), "audio-worker") != 0) worker_failed = 1;
    if (prctl(PR_GET_NAME, renamed, 0, 0, 0) != 0) worker_failed = 1;
    return NULL;
}

static int expect(const char *what, const char *actual, const char *expected)
{
    if (strcmp(actual, expected) == 0) return 0;
    printf("FAIL %s: got \"%s\", expected \"%s\"\n", what, actual, expected);
    return 1;
}

int main(void)
{
    char name[16] = {0};
    char comm[32];
    pthread_t thread;
    int failures = 0;

    if (prctl(PR_SET_NAME, "leader", 0, 0, 0) != 0) {
        perror("prctl(PR_SET_NAME)");
        return 1;
    }
    if (pthread_create(&thread, NULL, worker, NULL) != 0 || pthread_join(thread, NULL) != 0) {
        printf("FAIL could not run the worker thread\n");
        return 1;
    }
    if (worker_failed) {
        printf("FAIL the worker could not read or set its name\n");
        return 1;
    }
    if (prctl(PR_GET_NAME, name, 0, 0, 0) != 0 || read_comm(comm, sizeof comm) != 0) {
        perror("reading the leader's name");
        return 1;
    }
    failures += expect("new thread's name", inherited, "leader");
    failures += expect("worker's own name", renamed, "audio-worker");
    failures += expect("leader's name after the worker renamed itself", name, "leader");
    failures += expect("/proc/self/comm after the worker renamed itself", comm, "leader\n");
    if (failures) return 1;
    printf("PASS thread names are per thread\n");
    return 0;
}
