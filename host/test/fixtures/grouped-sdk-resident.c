#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define PAGE 65536
#define CHECK(expr) do { if (!(expr)) { \
    fprintf(stderr, "FAIL line=%d errno=%d: %s\n", __LINE__, errno, #expr); \
    return 1; } } while (0)

static int read_status(const char *path, char *buf, size_t cap) {
    for (int attempt = 0; attempt < 20; attempt++) {
        int fd = open(path, O_RDONLY);
        if (fd < 0) {
            if (errno == EAGAIN) continue;
            return -1;
        }
        size_t used = 0;
        int again = 0;
        while (used + 1 < cap) {
            ssize_t n = read(fd, buf + used, cap - 1 - used);
            if (n < 0) {
                if (errno == EAGAIN) { again = 1; break; }
                close(fd);
                return -1;
            }
            if (n == 0) break;
            used += (size_t)n;
        }
        close(fd);
        if (again) continue;
        buf[used] = 0;
        return 0;
    }
    errno = EAGAIN;
    return -1;
}

static int field(const char *status, const char *key, char *value, size_t cap) {
    size_t key_len = strlen(key);
    const char *line = status;
    while (*line) {
        if (strncmp(line, key, key_len) == 0 && line[key_len] == ':') {
            const char *start = line + key_len + 1;
            if (*start == '\t') start++;
            size_t n = 0;
            while (start[n] && start[n] != '\n' && n + 1 < cap) {
                value[n] = start[n];
                n++;
            }
            if (start[n] && start[n] != '\n') return -1;
            value[n] = 0;
            return 0;
        }
        const char *next = strchr(line, '\n');
        if (!next) break;
        line = next + 1;
    }
    errno = ENOENT;
    return -1;
}

static int parse_kib(const char *text, long *kib) {
    char *end = NULL;
    errno = 0;
    long value = strtol(text, &end, 10);
    if (end == text || errno != 0) return -1;
    while (*end == ' ') end++;
    if (strcmp(end, "kB") != 0) return -1;
    *kib = value;
    return 0;
}

static int self_field(char *status, size_t cap, const char *key, char *value, size_t value_cap) {
    CHECK(read_status("/proc/self/status", status, cap) == 0);
    CHECK(field(status, key, value, value_cap) == 0);
    return 0;
}

static int self_kib(char *status, size_t cap, const char *key, long *kib) {
    char value[64];
    if (self_field(status, cap, key, value, sizeof value) != 0) return 1;
    CHECK(parse_kib(value, kib) == 0);
    CHECK(*kib % 64 == 0);
    return 0;
}

static long long elapsed_ns(const struct timespec *start, const struct timespec *end) {
    return (end->tv_sec - start->tv_sec) * 1000000000LL + (end->tv_nsec - start->tv_nsec);
}

struct thread_arg {
    long before_map;
    long after_map;
};

static void *thread_read(void *argument) {
    struct thread_arg *arg = argument;
    char status[4096], value[64];
    if (read_status("/proc/self/status", status, sizeof status) != 0) return (void *)1;
    if (field(status, "VmRSS", value, sizeof value) != 0) return (void *)1;
    long kib = 0;
    if (parse_kib(value, &kib) != 0 || kib % 64 != 0) return (void *)1;
    arg->before_map = kib;
    unsigned char *page = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (page == MAP_FAILED) return (void *)1;
    page[0] = 7;
    if (read_status("/proc/self/status", status, sizeof status) != 0) return (void *)1;
    if (field(status, "VmRSS", value, sizeof value) != 0) return (void *)1;
    if (parse_kib(value, &kib) != 0) return (void *)1;
    arg->after_map = kib;
    return NULL;
}

int main(int argc, char **argv) {
    CHECK(argc >= 2 && (!strcmp(argv[1], "ordinary") || !strcmp(argv[1], "grouped")));
    int grouped = strcmp(argv[1], "grouped") == 0;
    char status[8192], value[64];
    CHECK(read_status("/proc/self/status", status, sizeof status) == 0);
    CHECK(field(status, "VmSize", value, sizeof value) == 0);

    if (!grouped) {
        CHECK(strcmp(value, "0 kB") == 0);
        char rss[64];
        CHECK(field(status, "VmRSS", rss, sizeof rss) == 0);
        CHECK(strcmp(rss, "unavailable") == 0);
        unsigned char *page = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        CHECK(page != MAP_FAILED);
        page[0] = 1;
        CHECK(munmap(page, PAGE) == 0);
        CHECK(read_status("/proc/self/status", status, sizeof status) == 0);
        CHECK(field(status, "VmRSS", rss, sizeof rss) == 0);
        CHECK(strcmp(rss, "unavailable") == 0);
        CHECK(field(status, "VmSize", value, sizeof value) == 0);
        CHECK(strcmp(value, "0 kB") == 0);
        puts("ordinary-vmrss-unavailable");
        puts("grouped-sdk-resident PASS");
        return 0;
    }

    long base_size = 0, base_rss = 0;
    CHECK(self_kib(status, sizeof status, "VmSize", &base_size) == 0);
    CHECK(self_kib(status, sizeof status, "VmRSS", &base_rss) == 0);

    unsigned char *region = mmap(NULL, 3 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(region != MAP_FAILED);
    region[0] = 1;
    region[PAGE] = 2;
    region[2 * PAGE] = 3;
    long mapped_size = 0, mapped_rss = 0;
    CHECK(self_kib(status, sizeof status, "VmSize", &mapped_size) == 0);
    CHECK(self_kib(status, sizeof status, "VmRSS", &mapped_rss) == 0);
    CHECK(mapped_size == base_size + 3 * 64);
    CHECK(mapped_rss == base_rss + 3 * 64);
    CHECK(munmap(region + PAGE, PAGE) == 0);
    long hole_size = 0, hole_rss = 0;
    CHECK(self_kib(status, sizeof status, "VmSize", &hole_size) == 0);
    CHECK(self_kib(status, sizeof status, "VmRSS", &hole_rss) == 0);
    CHECK(hole_size == mapped_size);
    CHECK(hole_rss == mapped_rss - 64);
    CHECK(madvise(region, PAGE, MADV_DONTNEED) == 0);
    long discarded_rss = 0;
    CHECK(self_kib(status, sizeof status, "VmRSS", &discarded_rss) == 0);
    CHECK(discarded_rss == hole_rss);
    printf("resident-hole vmsize=%ld vmrss=%ld\n", hole_size, hole_rss);

    unsigned char *none = mmap(NULL, PAGE, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(none != MAP_FAILED);
    long none_size = 0, none_rss = 0;
    CHECK(self_kib(status, sizeof status, "VmSize", &none_size) == 0);
    CHECK(self_kib(status, sizeof status, "VmRSS", &none_rss) == 0);
    CHECK(none_size >= hole_size);
    CHECK(none_rss == hole_rss + 64);
    CHECK(munmap(none, PAGE) == 0);

    unsigned char *shared = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    CHECK(shared != MAP_FAILED);
    shared[0] = 9;
    long shared_rss = 0;
    CHECK(self_kib(status, sizeof status, "VmRSS", &shared_rss) == 0);
    CHECK(shared_rss == none_rss);
    printf("resident-shared vmrss=%ld\n", shared_rss);

    struct thread_arg arg = { .before_map = -1, .after_map = -1 };
    pthread_t thread;
    CHECK(pthread_create(&thread, NULL, thread_read, &arg) == 0);
    void *thread_result = (void *)1;
    CHECK(pthread_join(thread, &thread_result) == 0);
    CHECK(thread_result == NULL);
    /* The new thread's stack is resident while it runs. Join may release
       only part of that stack. The page the thread mapped stays, and the
       process total never grows past the reading the thread just took. */
    long threaded_rss = 0;
    CHECK(self_kib(status, sizeof status, "VmRSS", &threaded_rss) == 0);
    CHECK(arg.before_map >= shared_rss);
    CHECK(arg.after_map == arg.before_map + 64);
    CHECK(threaded_rss >= shared_rss + 64);
    CHECK(threaded_rss <= arg.after_map);
    printf("resident-thread before=%ld live=%ld vmrss=%ld\n", shared_rss, arg.before_map, threaded_rss);

    long size_before_population = 0;
    CHECK(self_kib(status, sizeof status, "VmSize", &size_before_population) == 0);
    unsigned char *populated[32];
    for (int i = 0; i < 32; i++) {
        populated[i] = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        CHECK(populated[i] != MAP_FAILED);
        populated[i][0] = 1;
    }
    long populated_rss = 0;
    CHECK(self_kib(status, sizeof status, "VmRSS", &populated_rss) == 0);
    CHECK(populated_rss == threaded_rss + 32 * 64);
    struct timespec start, end;
    CHECK(clock_gettime(CLOCK_MONOTONIC, &start) == 0);
    for (int i = 0; i < 20; i++) CHECK(read_status("/proc/self/status", status, sizeof status) == 0);
    CHECK(clock_gettime(CLOCK_MONOTONIC, &end) == 0);
    long long query_ns = elapsed_ns(&start, &end) / 20;
    for (int i = 0; i < 32; i++) CHECK(munmap(populated[i], PAGE) == 0);
    long released_rss = 0, released_size = 0;
    CHECK(self_kib(status, sizeof status, "VmRSS", &released_rss) == 0);
    CHECK(self_kib(status, sizeof status, "VmSize", &released_size) == 0);
    CHECK(released_rss == threaded_rss);
    CHECK(released_size >= size_before_population);
    unsigned char *samples[20];
    CHECK(clock_gettime(CLOCK_MONOTONIC, &start) == 0);
    for (int i = 0; i < 20; i++) {
        samples[i] = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        CHECK(samples[i] != MAP_FAILED);
        samples[i][0] = 1;
    }
    for (int i = 0; i < 20; i++) CHECK(munmap(samples[i], PAGE) == 0);
    CHECK(clock_gettime(CLOCK_MONOTONIC, &end) == 0);
    long long map_ns = elapsed_ns(&start, &end) / 20;
    CHECK(self_kib(status, sizeof status, "VmRSS", &released_rss) == 0);
    CHECK(released_rss == threaded_rss);
    printf("resident-query-ns=%lld map-op-ns=%lld pages=%ld\n", query_ns, map_ns, populated_rss / 64);

    int pipefd[2], ackfd[2];
    CHECK(pipe(pipefd) == 0 && pipe(ackfd) == 0);
    long before_fork = 0;
    CHECK(self_kib(status, sizeof status, "VmRSS", &before_fork) == 0);
    CHECK(before_fork == threaded_rss);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        close(pipefd[0]);
        close(ackfd[1]);
        char child_status[8192], child_rss[64];
        if (read_status("/proc/self/status", child_status, sizeof child_status) != 0) _exit(2);
        if (field(child_status, "VmRSS", child_rss, sizeof child_rss) != 0) _exit(3);
        if (shared[0] != 9) _exit(4);
        if (dprintf(pipefd[1], "%s\n", child_rss) < 0) _exit(5);
        char ack = 0;
        if (read(ackfd[0], &ack, 1) != 1) _exit(6);
        unsigned char *private = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (private == MAP_FAILED) _exit(7);
        private[0] = 4;
        char grown[64];
        if (read_status("/proc/self/status", child_status, sizeof child_status) != 0) _exit(8);
        if (field(child_status, "VmRSS", grown, sizeof grown) != 0) _exit(9);
        if (dprintf(pipefd[1], "%s\n", grown) < 0) _exit(10);
        if (read(ackfd[0], &ack, 1) != 1) _exit(11);
        _exit(0);
    }
    close(pipefd[1]);
    close(ackfd[0]);
    /* Sample before fdopen. The copied child matches this reading. fdopen
       may then add a page to the parent alone. The child's later private
       page must leave the parent on whatever total it holds at the ack. */
    long parent_after_fork = 0;
    CHECK(self_kib(status, sizeof status, "VmRSS", &parent_after_fork) == 0);
    FILE *child_pipe = fdopen(pipefd[0], "r");
    CHECK(child_pipe != NULL);
    char at_fork[64];
    CHECK(fgets(at_fork, sizeof at_fork, child_pipe) != NULL);
    at_fork[strcspn(at_fork, "\n")] = 0;
    long parent_before_private = 0;
    CHECK(self_kib(status, sizeof status, "VmRSS", &parent_before_private) == 0);
    CHECK(write(ackfd[1], "k", 1) == 1);
    char after_private[64];
    CHECK(fgets(after_private, sizeof after_private, child_pipe) != NULL);
    after_private[strcspn(after_private, "\n")] = 0;
    long parent_after_private = 0;
    CHECK(self_kib(status, sizeof status, "VmRSS", &parent_after_private) == 0);
    char expected_fork[64], expected_private[64];
    snprintf(expected_fork, sizeof expected_fork, "%ld kB", before_fork);
    snprintf(expected_private, sizeof expected_private, "%ld kB", before_fork + 64);
    printf("resident-sibling before=%ld after-fork=%ld before-private=%ld after-private=%ld child-at=%s child-after=%s\n",
        before_fork, parent_after_fork, parent_before_private, parent_after_private, at_fork, after_private);
    CHECK(strcmp(at_fork, expected_fork) == 0);
    CHECK(strcmp(after_private, expected_private) == 0);
    CHECK(parent_after_fork % 64 == 0);
    CHECK(parent_before_private == parent_after_private);
    char path[64], child_text[64];
    snprintf(path, sizeof path, "/proc/%d/status", (int)child);
    CHECK(read_status(path, status, sizeof status) == 0);
    CHECK(field(status, "VmRSS", child_text, sizeof child_text) == 0);
    CHECK(strcmp(child_text, after_private) == 0);
    CHECK(shared[0] == 9);
    /* Drop the shared object before exit. Its page is resident while mapped,
       and the harness expects the pool to return to its idle page. */
    CHECK(munmap(shared, PAGE) == 0);
    CHECK(write(ackfd[1], "k", 1) == 1);
    int status_code = 0;
    CHECK(waitpid(child, &status_code, 0) == child);
    CHECK(WIFEXITED(status_code) && WEXITSTATUS(status_code) == 0);
    errno = 0;
    CHECK(open(path, O_RDONLY) < 0 && errno == ENOENT);
    puts("resident-exit reaped");
    puts("grouped-sdk-resident PASS");
    return 0;
}
