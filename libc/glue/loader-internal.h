#ifndef KANDELO_LOADER_INTERNAL_H
#define KANDELO_LOADER_INTERNAL_H

#include <stddef.h>
#include <stdint.h>

#define LOADER_PUBLIC __attribute__((visibility("default")))
#define LOADER_INTERNAL __attribute__((visibility("hidden")))

struct loader_error {
    char text[192];
    int pending;
};

LOADER_INTERNAL extern _Thread_local struct loader_error __kandelo_loader_error;

struct loader_scope {
    void *(*lookup)(void *handle, int global_scope, const char *name);
    int (*close)(void *handle);
};

LOADER_INTERNAL void __kandelo_loader_set_error(const char *, const char *);
LOADER_INTERNAL int __kandelo_loader_find_symbol(const unsigned char *, size_t, const char *,
    uintptr_t *, uint32_t *, const char **);
/* The symbol an address belongs to, or null: the function (kind 1) at that
 * address, or the variable (kind 2) at it or nearest below it. An index of
 * size 0 is the program's. */
LOADER_INTERNAL const char *__kandelo_loader_find_address(const unsigned char *, size_t,
    uint32_t, uintptr_t, uintptr_t *);
LOADER_INTERNAL int __kandelo_loader_find_executable_symbol(const char *, uintptr_t *,
    uint32_t *, const char **);
/* The same for libc.so, which binds only to the program's libc: every libc
 * symbol the program lists, its private ones too, and the program's allocator. */
LOADER_INTERNAL int __kandelo_loader_find_libc_symbol(const char *, uintptr_t *,
    uint32_t *, const char **);
/* Whether an index (or the executable's) declares that its library
 * provides the named import module: 1 or 0, or -1 for a malformed index. */
LOADER_INTERNAL int __kandelo_loader_index_provides(const unsigned char *, size_t, const char *);
LOADER_INTERNAL int __kandelo_loader_executable_provides(const char *);
LOADER_INTERNAL void *__kandelo_loader_open_main(void);
LOADER_INTERNAL void __kandelo_loader_set_scope(const struct loader_scope *);

#endif
