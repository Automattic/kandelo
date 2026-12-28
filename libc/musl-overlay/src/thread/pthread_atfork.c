/*
 * Adapted from musl src/thread/pthread_atfork.c. As on glibc and FreeBSD, the
 * handlers of an unloaded library are forgotten, and no lock is held while a
 * handler runs. musl's own dlclose() unloads nothing.
 *
 * WHY no lock: the loader's handler takes the loader's lock. In another thread
 * dlopen() may hold that one, running a constructor that calls
 * pthread_atfork().
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include "libc.h"
#include "lock.h"

typedef void (*handler)(void);

/* Newest first. */
static struct atfork_funcs {
    handler prepare, parent, child;
    unsigned long id;
    struct atfork_funcs *next;
} *funcs;

static unsigned long last_id;
/* The newest registration when the fork in progress began. Later ones had no
 * chance to prepare for it. */
static unsigned long prepared;
static volatile int lock[1];

/* Before a fork (who < 0) runs the prepare handlers, newest first, and returns
 * with the lock held. After it, runs the parent's or the child's handlers,
 * oldest first. Any handler may register others or unload a library, so each
 * step searches the list again. */
void __fork_handler(int who)
{
    if (who < 0) {
        LOCK(lock);
        unsigned long newest = last_id;
        for (unsigned long id = newest + 1;;) {
            struct atfork_funcs *p = funcs;
            while (p && p->id >= id) p = p->next;
            if (!p) break;
            id = p->id;
            handler prepare = p->prepare;
            if (!prepare) continue;
            UNLOCK(lock);
            prepare();
            LOCK(lock);
        }
        prepared = newest;
    } else {
        unsigned long newest = prepared;
        for (unsigned long id = 0;;) {
            struct atfork_funcs *next = 0;
            for (struct atfork_funcs *p = funcs; p && p->id > id; p = p->next)
                if (p->id <= newest) next = p;
            if (!next) break;
            id = next->id;
            handler after = who ? next->child : next->parent;
            if (!after) continue;
            UNLOCK(lock);
            after();
            LOCK(lock);
        }
        UNLOCK(lock);
    }
}

int pthread_atfork(handler prepare, handler parent, handler child)
{
    struct atfork_funcs *new = __libc_malloc(sizeof *new);
    if (!new) return ENOMEM;
    new->prepare = prepare;
    new->parent = parent;
    new->child = child;
    LOCK(lock);
    new->id = ++last_id;
    new->next = funcs;
    funcs = new;
    UNLOCK(lock);
    return 0;
}

/* The loader's (libc/glue/dlopen.c), in a program that can load libraries. */
extern hidden __attribute__((__weak__)) int __kandelo_loader_dladdr(uintptr_t, Dl_info *);

static int belongs_to(handler function, void *dso)
{
    Dl_info library = {0};
    return function && __kandelo_loader_dladdr &&
           __kandelo_loader_dladdr((uintptr_t)function, &library) &&
           library.dli_fbase == dso;
}

/* The loader calls this when it unloads a library. */
void __kandelo_forget_fork_handlers(void *dso)
{
    LOCK(lock);
    for (struct atfork_funcs **link = &funcs, *p; (p = *link);) {
        if (belongs_to(p->prepare, dso) || belongs_to(p->parent, dso) || belongs_to(p->child, dso)) {
            *link = p->next;
            __libc_free(p);
        } else {
            link = &p->next;
        }
    }
    UNLOCK(lock);
}
