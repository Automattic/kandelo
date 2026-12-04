/**
 * dlopen/dlsym/dlclose/dlerror implementation for WebAssembly dynamic linking.
 *
 * This replaces musl's ELF-based dynamic linker stubs with Wasm-native
 * implementations that use host imports for the actual Wasm module
 * compilation and instantiation.
 *
 * Flow:
 *   1. dlopen() reads the .so file via normal open/read/close syscalls
 *   2. Calls __wasm_dlopen_prepare() with the bytes in memory
 *   3. Host returns a private transaction token without entering guest code
 *   4. Each next step performs host-only compilation/instantiation as needed,
 *      then libc calls the returned initialization entry through the process
 *      table until the host atomically returns the public handle
 *   5. dlsym() calls __wasm_dlsym() host import to look up symbols
 *   6. For functions: returns the table index (== C function pointer)
 *   7. For data: returns the relocated memory address
 *
 * The SDK links this file into every executable as a lazy member ahead of
 * libc.a, so a program that calls any of these functions gets them, with or
 * without -ldl, instead of musl's static stubs, and a program that never
 * calls them gets none of this file. The SDK compiles its glue with hidden
 * visibility; these four are the public interface, so they are default and
 * a program linked with -rdynamic exports them to the modules it loads.
 */

#include <stddef.h>
#include <string.h>
#include <fcntl.h>
#include <unistd.h>
#include <sys/stat.h>
#include <stdlib.h>
#include <stdint.h>
#include <stdio.h>
#include <errno.h>
#include <limits.h>

/* wasm32posix-c++ hands this file to clang++, which compiles a .c input as
 * C++. Without C linkage, dlopen and friends would be defined under mangled
 * C++ names, and a C++ program's dlopen() would bind to musl's weak stub,
 * which only reports "Dynamic loading not supported". The host imports below
 * would be mangled the same way. */
#ifdef __cplusplus
extern "C" {
#endif

#define KANDELO_DL_PUBLIC __attribute__((visibility("default")))

/* Host imports — implemented in worker-main.ts */
extern int __wasm_dlopen_main(void);
extern int __wasm_dlopen_prepare(const void *bytes, int len,
                                 const char *name, int name_len, int flags);
extern int __wasm_dlopen_next(int transaction, int *handle);
extern int __wasm_dlsym(int handle, const char *name, int name_len);
extern int __wasm_dlclose(int handle);
extern int __wasm_dlerror(char *buf, int buf_max);
extern void __wasm_posix_signal_checkpoint(void);

/* RTLD flags (match musl dlfcn.h) */
#ifndef RTLD_LAZY
#define RTLD_LAZY   1
#define RTLD_NOW    2
#define RTLD_NOLOAD 4
#define RTLD_GLOBAL 256
#define RTLD_LOCAL  0
#endif

static char dl_error_buf[256];
static int dl_error_set = 0;

static void set_dl_error(const char *msg) {
    size_t len = strlen(msg);
    if (len >= sizeof(dl_error_buf)) len = sizeof(dl_error_buf) - 1;
    memcpy(dl_error_buf, msg, len);
    dl_error_buf[len] = '\0';
    dl_error_set = 1;
}

/*
 * Open the library `name` names, and copy the path it was found at into
 * `resolved`. POSIX leaves the search for a name without a slash to the
 * implementation; this is musl's (ldso/dynlink.c, load_library and
 * path_open): LD_LIBRARY_PATH unless the process is set-user-ID or
 * set-group-ID, then /lib:/usr/local/lib:/usr/lib. A directory where the
 * file is missing, not a directory or not searchable is skipped; any other
 * open failure ends the search, as in musl. Not read: musl's
 * /etc/ld-musl-<arch>.path, and a loading module's rpath (side modules carry
 * none). A program opens a library by name when it does not know where the
 * system put it: SDL opens libudev.so.1 this way.
 *
 * Returns the descriptor, -1 when no directory has the file, or -2 when
 * the search stopped on an error.
 */
static int open_library(const char *name, char *resolved, size_t cap) {
    if (strchr(name, '/')) {
        size_t len = strlen(name);
        if (len >= cap) return -2;
        memcpy(resolved, name, len + 1);
        int fd = open(name, O_RDONLY | O_CLOEXEC);
        return fd >= 0 ? fd : (errno == ENOENT || errno == ENOTDIR ? -1 : -2);
    }
    if (strlen(name) > NAME_MAX) return -1;
    const char *env_path = issetugid() ? NULL : getenv("LD_LIBRARY_PATH");
    const char *paths[] = { env_path, "/lib:/usr/local/lib:/usr/lib" };
    for (size_t i = 0; i < sizeof paths / sizeof paths[0]; i++) {
        const char *s = paths[i];
        if (!s) continue;
        for (;;) {
            s += strspn(s, ":\n");
            size_t l = strcspn(s, ":\n");
            if (!l) break;
            if ((size_t)snprintf(resolved, cap, "%.*s/%s", (int)l, s, name) < cap) {
                int fd = open(resolved, O_RDONLY | O_CLOEXEC);
                if (fd >= 0) return fd;
                if (errno != ENOENT && errno != ENOTDIR && errno != EACCES) return -2;
            }
            s += l;
        }
    }
    return -1;
}

KANDELO_DL_PUBLIC void *dlopen(const char *path, int flags) {
    if (!path) {
        /* An empty host request returns an opaque handle for the main
         * program's global symbol scope. */
        int handle = __wasm_dlopen_main();
        if (handle <= 0) {
            int elen = __wasm_dlerror(dl_error_buf, (int)sizeof(dl_error_buf) - 1);
            if (elen > 0) {
                dl_error_buf[elen] = '\0';
                dl_error_set = 1;
            } else {
                set_dl_error("cannot open main program");
            }
            return NULL;
        }

        dl_error_set = 0;
        return (void *)(long)handle;
    }

    /* Find and open the file. A name without a slash is searched for, as
     * musl's loader does (path_open in ldso/dynlink.c). */
    char resolved[PATH_MAX];
    int fd = open_library(path, resolved, sizeof resolved);
    if (fd < 0) {
        set_dl_error(fd == -1 && !strchr(path, '/')
                         ? "library not found in the library search path"
                         : "cannot open library");
        return NULL;
    }
    path = resolved;

    /* Stat to get file size */
    struct stat st;
    if (fstat(fd, &st) < 0) {
        close(fd);
        set_dl_error("cannot stat library");
        return NULL;
    }

    if (st.st_size <= 0 || st.st_size > 64 * 1024 * 1024) {
        close(fd);
        set_dl_error("invalid library size");
        return NULL;
    }

    /* Allocate buffer and read file */
    void *buf = malloc((size_t)st.st_size);
    if (!buf) {
        close(fd);
        set_dl_error("out of memory");
        return NULL;
    }

    ssize_t total = 0;
    ssize_t target = (ssize_t)st.st_size;
    while (total < target) {
        ssize_t n = read(fd, (char *)buf + total, (size_t)(target - total));
        if (n <= 0) break;
        total += n;
    }
    close(fd);

    if (total != target) {
        free(buf);
        set_dl_error("read error");
        return NULL;
    }

    /*
     * The host owns module compilation and instance construction, but it must
     * not call back into Wasm while this import frame is active. Each returned
     * table entry has the canonical void(void) shape, so bootstrap,
     * relocations, constructors, and any fork continuation beneath them remain
     * an ordinary Wasm-to-Wasm call chain.
     */
    int transaction = __wasm_dlopen_prepare(
        buf, (int)st.st_size, path, (int)strlen(path), flags);
    __wasm_posix_signal_checkpoint();
    free(buf);

    if (transaction <= 0) {
        /* Get detailed error from host */
        int elen = __wasm_dlerror(dl_error_buf, (int)sizeof(dl_error_buf) - 1);
        if (elen > 0) {
            dl_error_buf[elen] = '\0';
            dl_error_set = 1;
        } else {
            set_dl_error("wasm instantiation failed");
        }
        return NULL;
    }

    int handle = 0;
    for (;;) {
        int entry = __wasm_dlopen_next(transaction, &handle);
        /*
         * WHY: the host may have used mmap or VFS channel requests while
         * advancing this transaction. Their completions are JavaScript-owned,
         * so deliver any caught signal only now, after the import returned and
         * before entering a guest initializer.
         */
        __wasm_posix_signal_checkpoint();
        if (entry < 0) {
            int elen = __wasm_dlerror(
                dl_error_buf, (int)sizeof(dl_error_buf) - 1);
            if (elen > 0) {
                dl_error_buf[elen] = '\0';
                dl_error_set = 1;
            } else {
                set_dl_error("wasm initialization failed");
            }
            return NULL;
        }
        if (entry == 0) break;
        ((void (*)(void))(uintptr_t)(unsigned int)entry)();
    }

    if (handle <= 0) {
        int elen = __wasm_dlerror(dl_error_buf, (int)sizeof(dl_error_buf) - 1);
        if (elen > 0) {
            dl_error_buf[elen] = '\0';
            dl_error_set = 1;
        } else {
            set_dl_error("wasm loader commit failed");
        }
        return NULL;
    }

    dl_error_set = 0;
    return (void *)(long)handle;
}

KANDELO_DL_PUBLIC void *dlsym(void *handle, const char *name) {
    if (!name) {
        set_dl_error("invalid arguments to dlsym");
        return NULL;
    }

    /* A zero handle is RTLD_DEFAULT: search the main program's global scope. */
    int h = (int)(long)handle;
    int result = __wasm_dlsym(h, name, (int)strlen(name));

    if (result == 0) {
        /* 0 is "not found" — functions are at table index >= 1 */
        int elen = __wasm_dlerror(dl_error_buf, (int)sizeof(dl_error_buf) - 1);
        if (elen > 0) {
            dl_error_buf[elen] = '\0';
            dl_error_set = 1;
        } else {
            set_dl_error("symbol not found");
        }
        return NULL;
    }

    dl_error_set = 0;
    return (void *)(long)result;
}

KANDELO_DL_PUBLIC int dlclose(void *handle) {
    if (!handle) return 0;
    int h = (int)(long)handle;
    int ret = __wasm_dlclose(h);
    __wasm_posix_signal_checkpoint();
    if (ret != 0) {
        set_dl_error("dlclose failed");
    } else {
        dl_error_set = 0;
    }
    return ret;
}

KANDELO_DL_PUBLIC char *dlerror(void) {
    if (!dl_error_set) return NULL;
    dl_error_set = 0;
    return dl_error_buf;
}

/* dladdr lives in libc (src/ldso/wasm32posix/dladdr.c in the musl overlay),
 * so programs with and without -ldl report addresses the same way. */

#ifdef __cplusplus
}
#endif
