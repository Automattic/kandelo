/* Each thread has its own block for the variables of a library that another
 * thread loaded. This starts many threads, one after another, and counts how
 * many different blocks they had: a block that is not unmapped when its thread
 * ends is not used again. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

enum { THREADS = 30 };

static int *(*next_call)(void);
static int *blocks[THREADS];

/* Answers where the caller's variable is, if it had its first value. */
static int *use(void)
{
    int *mine = next_call();
    return *mine == 1 ? mine : 0;
}

static void *thread(void *slot)
{
    *(int **)slot = use();
    return 0;
}

static int few(void)
{
    int different = 0;
    for (int i = 0; i < THREADS; i++) {
        if (!blocks[i]) return 0;
        int known = 0;
        for (int j = 0; j < i; j++) known |= blocks[j] == blocks[i];
        different += !known;
    }
    return different <= THREADS / 3;
}

static int pthreads(void)
{
    for (int i = 0; i < THREADS; i++) {
        pthread_t id;
        if (pthread_create(&id, 0, thread, &blocks[i]) || pthread_join(id, 0)) return 0;
    }
    return few();
}

static int direct(void *slot)
{
    *(int **)slot = use();
    return 0;
}

/* Threads that end without pthread_exit, as a language's own runtime can make
 * them. libc's clone() makes no threads, so this uses what is below it. */
int __clone(int (*)(void *), void *, int, void *, ...);

static int clones(void)
{
    static _Alignas(16) char stack[65536];
    for (int i = 0; i < THREADS; i++) {
        static int running;
        running = 1;
        int flags = CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD | CLONE_SYSVSEM | CLONE_CHILD_CLEARTID;
        if (__clone(direct, stack + sizeof stack, flags, &blocks[i], 0, 0, &running) < 0) return 0;
        /* The kernel clears the word when the thread has ended. */
        while (__atomic_load_n(&running, __ATOMIC_SEQ_CST)) syscall(SYS_futex, &running, 0 /* FUTEX_WAIT */, 1, 0);
    }
    return few();
}

/* The child of a thread goes on with that thread's block, and owns it. */
static void *fork_here(void *library)
{
    int *mine = use(), status = 1;
    pid_t child = fork();
    if (child == 0) {
        if (next_call() != mine || *mine != 2 || !pthreads() || next_call() != mine) _exit(1);
        if (dlclose(library)) _exit(2);
        pthread_exit(0);
    }
    return (void *)(long)(mine && waitpid(child, &status, 0) == child && status == 0);
}

int main(void)
{
    void *library = dlopen("libcounter.so", RTLD_NOW);
    if (!library) {
        printf("dlopen: %s\n", dlerror());
        return 1;
    }
    next_call = (int *(*)(void))dlsym(library, "counter_next_call");
    int by_pthread = pthreads(), by_clone = clones();
    pthread_t id;
    void *by_child = 0;
    if (pthread_create(&id, 0, fork_here, library) || pthread_join(id, &by_child)) return 1;
    printf("pthread=%d clone=%d child=%d main=%d\n", by_pthread, by_clone, by_child != 0, use() != 0);
    return dlclose(library);
}
