/*
 * A program linked with --max-memory= can use more than 2 GiB, and system
 * calls, signals, threads and fork accept addresses up there.
 *
 * WebAssembly hands a 32-bit address to JavaScript as a signed number, so host
 * code that forgets to convert it fails only at or above 2 GiB. The program
 * takes address space without touching it, so the test uses little memory.
 */
#define _GNU_SOURCE
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(what, condition)                       \
    do {                                             \
        if (!(condition)) {                          \
            printf("HIGH_MEMORY_FAIL: %s\n", what);  \
            return 1;                                \
        }                                            \
    } while (0)

static volatile sig_atomic_t *seen;

static void
on_signal(int number)
{
    *seen = number;
}

static void *
thread(void *argument)
{
    char local[16];
    strcpy(local, "thread");
    strcpy(argument, local);
    return argument;
}

int
main(void)
{
    enum { BLOCK = 256 << 20, STACK = 1 << 20 };
    char *high = NULL;
    while ((uintptr_t)high < 0x80000000u) {
        high = mmap(NULL, BLOCK, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        CHECK("an address at or above 2 GiB", high != MAP_FAILED);
    }

    int *ends = (int *)high;
    char *text = high + 64;
    CHECK("pipe", pipe(ends) == 0);
    CHECK("write", write(ends[1], strcpy(text, "above"), 6) == 6);
    CHECK("read", read(ends[0], text + 16, 6) == 6 && strcmp(text + 16, "above") == 0);
    CHECK("open", open(strcpy(text, "/dev/null"), O_RDONLY) >= 0);

    seen = (sig_atomic_t *)(high + 128);
    struct sigaction *action = (struct sigaction *)(high + 256);
    action->sa_handler = on_signal;
    CHECK("signal", sigaction(SIGUSR1, action, NULL) == 0 && raise(SIGUSR1) == 0 && *seen == SIGUSR1);

    pthread_attr_t attributes;
    pthread_t *id = (pthread_t *)(high + 512);
    void *result = NULL;
    pthread_attr_init(&attributes);
    pthread_attr_setstack(&attributes, high + STACK, STACK);
    CHECK("pthread_create", pthread_create(id, &attributes, thread, text) == 0);
    CHECK("pthread_join", pthread_join(*id, &result) == 0 && result == text && strcmp(text, "thread") == 0);

    int *status = (int *)(high + 1024);
    pid_t child = fork();
    if (child == 0)
        _exit(strcmp(text, "thread") == 0 ? 7 : 1);
    CHECK("fork", child > 0 && waitpid(child, status, 0) == child);
    CHECK("the child's memory", WIFEXITED(*status) && WEXITSTATUS(*status) == 7);

    printf("HIGH_MEMORY_PASS\n");
    return 0;
}
