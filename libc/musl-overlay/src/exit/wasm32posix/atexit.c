/*
 * Adapted from musl src/exit/atexit.c. Preserve its reverse registration
 * order and lock while allowing a side image to drain its own callbacks.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdlib.h>
#include <stdint.h>
#include "libc.h"
#include "lock.h"
#include "fork_impl.h"

#define COUNT 32

static struct callbacks {
    struct callbacks *next;
    void (*function[COUNT])(void *);
    void *argument[COUNT];
    void *dso[COUNT];
} builtin, *head;

static int slot;
static volatile int lock[1];
volatile int *const __atexit_lockptr = lock;

static void call(void *function)
{
    ((void (*)(void))(uintptr_t)function)();
}

/* The loader's (libc/glue/dlopen.c), in a program that can load libraries. */
extern hidden __attribute__((__weak__)) int __kandelo_loader_dladdr(uintptr_t, Dl_info *);

/*
 * Whether a library being unloaded has the handler. atexit() names no library,
 * but once unloaded the library's code is gone, so its handlers run first, as
 * on glibc, macOS and the BSDs. musl's own dlclose() unloads nothing.
 *
 * WHY atexit() doesn't record the library: when a constructor calls it, the
 * loader may not know the library's address yet.
 */
static int belongs_to(const struct callbacks *block, int index, void *dso)
{
    if (block->dso[index] == dso) return 1;
    Dl_info library = {0};
    return block->function[index] == call && __kandelo_loader_dladdr &&
           __kandelo_loader_dladdr((uintptr_t)block->argument[index], &library) &&
           library.dli_fbase == dso;
}

void __cxa_finalize(void *dso)
{
    for (;;) {
        LOCK(lock);
        struct callbacks *block = head;
        int index = slot;
        while (block) {
            while (index > 0) {
                --index;
                if (block->function[index] && (!dso || belongs_to(block, index, dso)))
                    goto run;
            }
            block = block->next;
            index = COUNT;
        }
        UNLOCK(lock);
        return;
    run:;
        void (*function)(void *) = block->function[index];
        void *argument = block->argument[index];
        block->function[index] = 0;
        while (head) {
            while (slot > 0 && !head->function[slot - 1]) --slot;
            if (slot > 0 || head == &builtin) break;
            struct callbacks *empty = head;
            head = head->next;
            slot = COUNT;
            __libc_free(empty);
        }
        UNLOCK(lock);
        function(argument);
    }
}

void __funcs_on_exit(void)
{
    __cxa_finalize(0);
}

int __cxa_atexit(void (*function)(void *), void *argument, void *dso)
{
    LOCK(lock);

    if (!head) head = &builtin;
    if (slot == COUNT) {
        struct callbacks *new_head = __libc_calloc(1, sizeof(*new_head));
        if (!new_head) {
            UNLOCK(lock);
            return -1;
        }
        new_head->next = head;
        head = new_head;
        slot = 0;
    }
    head->function[slot] = function;
    head->argument[slot] = argument;
    head->dso[slot] = dso;
    ++slot;

    UNLOCK(lock);
    return 0;
}

int atexit(void (*function)(void))
{
    return __cxa_atexit(call, (void *)(uintptr_t)function, 0);
}
