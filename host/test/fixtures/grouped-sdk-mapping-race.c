/* Anonymous mapping churn in one replica and while other replicas run.
 *
 * 1. One thread: repeated mmap/munmap must hand back zeroed pages, even when
 *    the kernel reuses a frame it just released, and must not disturb a
 *    neighbouring mapping.
 * 2. Peers parked in futex waits: their wait nodes pin frames while the
 *    main thread unmaps and remaps memory around them.
 * 3. Peers running a compute loop: every mapping waits for them to reach a
 *    safe point.
 * 4. Every thread maps, fills, verifies and unmaps its own regions while
 *    all of them keep reading one stable shared mapping.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <unistd.h>
#include <time.h>

#define PAGE 65536
enum { peers = 3, churn = 24, race_iterations = 16, region = 2 * PAGE };

static _Atomic int failures;
#define CHECK(expr) do { if (!(expr)) { \
    fprintf(stderr, "FAIL line=%d errno=%d: %s\n", __LINE__, errno, #expr); \
    atomic_fetch_add(&failures, 1); } } while (0)

static int zeroed(const unsigned char *p, size_t length) {
    for (size_t i = 0; i < length; i += 64) if (p[i] || p[i + 63]) return 0;
    return 1;
}

static void churn_mappings(const char *phase) {
    unsigned char *keep = mmap(0, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(keep != MAP_FAILED);
    memset(keep, 0x5a, PAGE);
    for (int i = 0; i < churn; i++) {
        size_t length = (size_t)(1 + i % 3) * PAGE;
        unsigned char *p = mmap(0, length, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        CHECK(p != MAP_FAILED);
        if (p == MAP_FAILED) return;
        CHECK(zeroed(p, length));
        memset(p, 0xa5 ^ i, length);
        /* Grouped memory enforces protection; libc mprotect() is opt-in. */
        CHECK(syscall(SYS_mprotect, p, PAGE, PROT_READ) == 0);
        CHECK(p[0] == (unsigned char)(0xa5 ^ i));
        CHECK(munmap(p, length) == 0);
    }
    for (int i = 0; i < PAGE; i += 64) CHECK(keep[i] == 0x5a);
    CHECK(munmap(keep, PAGE) == 0);
    printf("%s-ok\n", phase);
}

static _Atomic int release_blocked;
static _Atomic int stop_busy;
static _Atomic int busy_ready;
static _Atomic unsigned long long sink;
static unsigned char *shared;
static _Atomic int race_start;

static void *blocked_peer(void *unused) {
    (void)unused;
    static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
    static pthread_cond_t cond = PTHREAD_COND_INITIALIZER;
    pthread_mutex_lock(&lock);
    while (!atomic_load(&release_blocked)) {
        struct timespec until = { 0, 0 };
        clock_gettime(CLOCK_REALTIME, &until);
        until.tv_nsec += 50000000;
        if (until.tv_nsec >= 1000000000) { until.tv_sec++; until.tv_nsec -= 1000000000; }
        pthread_cond_timedwait(&cond, &lock, &until);
    }
    pthread_mutex_unlock(&lock);
    return 0;
}

static void *busy_peer(void *unused) {
    (void)unused;
    unsigned long long value = 1;
    atomic_fetch_add(&busy_ready, 1);
    while (!atomic_load_explicit(&stop_busy, memory_order_relaxed)) {
        for (int i = 0; i < 1000; i++) value = value * 6364136223846793005ull + 1442695040888963407ull;
    }
    atomic_fetch_add(&sink, value);
    return 0;
}

static void check_shared(void) {
    for (int i = 0; i < region; i += 4096) CHECK(shared[i] == (unsigned char)(i >> 12));
}

static void *race_peer(void *argument) {
    unsigned char tag = (unsigned char)(uintptr_t)argument;
    while (!atomic_load(&race_start)) {}
    for (int i = 0; i < race_iterations; i++) {
        unsigned char *p = mmap(0, region, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        CHECK(p != MAP_FAILED);
        if (p == MAP_FAILED) break;
        CHECK(zeroed(p, region));
        for (int j = 0; j < region; j += 512) p[j] = tag;
        check_shared();
        for (int j = 0; j < region; j += 512) CHECK(p[j] == tag);
        CHECK(munmap(p, region) == 0);
    }
    return 0;
}

int main(void) {
    pthread_t threads[peers];
    churn_mappings("single");

    for (int i = 0; i < peers; i++) CHECK(pthread_create(&threads[i], 0, blocked_peer, 0) == 0);
    churn_mappings("blocked");
    atomic_store(&release_blocked, 1);
    for (int i = 0; i < peers; i++) CHECK(pthread_join(threads[i], 0) == 0);

    for (int i = 0; i < peers; i++) CHECK(pthread_create(&threads[i], 0, busy_peer, 0) == 0);
    while (atomic_load(&busy_ready) != peers) {}
    churn_mappings("busy");
    atomic_store(&stop_busy, 1);
    for (int i = 0; i < peers; i++) CHECK(pthread_join(threads[i], 0) == 0);

    shared = mmap(0, region, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(shared != MAP_FAILED);
    for (int i = 0; i < region; i += 4096) shared[i] = (unsigned char)(i >> 12);
    for (int i = 0; i < peers; i++) {
        CHECK(pthread_create(&threads[i], 0, race_peer, (void *)(uintptr_t)(i + 1)) == 0);
    }
    atomic_store(&race_start, 1);
    race_peer((void *)(uintptr_t)(peers + 1));
    for (int i = 0; i < peers; i++) CHECK(pthread_join(threads[i], 0) == 0);
    check_shared();
    puts("race-ok");

    if (atomic_load(&failures)) return 1;
    puts("grouped-sdk-mapping-race PASS");
    return 0;
}
