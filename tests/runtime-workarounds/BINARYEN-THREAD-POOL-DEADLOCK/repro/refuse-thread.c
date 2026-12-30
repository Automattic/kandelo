/*
 * Loaded into a program before it starts, this refuses one of its threads:
 * pthread_create number REFUSE_THREAD (from 1) returns EAGAIN, as a system
 * does that has no more threads or memory to give. REFUSE_THREAD=0 refuses
 * none. The program is ended by SIGALRM after TIME_LIMIT seconds.
 *
 * macOS: DYLD_INSERT_LIBRARIES. Linux: LD_PRELOAD.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <unistd.h>

typedef int create(pthread_t *, const pthread_attr_t *, void *(*)(void *), void *);

static atomic_int asked;

static int number(const char *name) {
    const char *value = getenv(name);
    return value ? atoi(value) : 0;
}

__attribute__((constructor)) static void limit_time(void) {
    alarm((unsigned)number("TIME_LIMIT"));
}

static int refuse_one(create *real, pthread_t *thread, const pthread_attr_t *attributes,
                      void *(*run)(void *), void *argument) {
    if (atomic_fetch_add(&asked, 1) + 1 != number("REFUSE_THREAD")) {
        return real(thread, attributes, run, argument);
    }
    static const char said[] = "refused a thread\n";
    (void)!write(2, said, sizeof said - 1);
    /* The threads made so far get as far as they can meanwhile. On a real
     * system the refused call takes time too, but not always enough. */
    usleep(300 * 1000);
    return EAGAIN;
}

#ifdef __APPLE__
static int replacement(pthread_t *thread, const pthread_attr_t *attributes,
                       void *(*run)(void *), void *argument) {
    /* dyld does not interpose the library that does the interposing. */
    return refuse_one(pthread_create, thread, attributes, run, argument);
}
__attribute__((used, section("__DATA,__interpose"))) static struct {
    const void *replacement, *replaced;
} interpose = { (const void *)replacement, (const void *)pthread_create };
#else
int pthread_create(pthread_t *thread, const pthread_attr_t *attributes,
                   void *(*run)(void *), void *argument) {
    return refuse_one((create *)dlsym(RTLD_NEXT, "pthread_create"), thread, attributes, run, argument);
}
#endif
