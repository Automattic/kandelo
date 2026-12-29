/* Guest-owned named-module mapping and lifetime. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>
#include <wordexp.h>

#include "kandelo-loader-wire.h"
#include "loader-internal.h"

/* Loader v3 (docs/program-extensions.md): the host binds an import another
 * module provides through the row's table slot, Inspect rows name their
 * import module, and a library the host already compiled is mapped by its
 * file version instead of its bytes. */
__attribute__((import_module("kandelo.loader.v3"), import_name("__kandelo_map_module_v3")))
extern int __kandelo_map_module_v3(uintptr_t *, uint32_t, int);
extern void __wasm_posix_signal_checkpoint(void);
extern void __cxa_finalize(void *);
extern void __kandelo_forget_fork_handlers(void *);

/* Kandelo's fcntl command (crates/shared, fcntl_cmd). Private to libc: the
 * answer only has a meaning to the loader interface. */
#define F_KANDELO_FILE_VERSION 0x4b01

enum module_state { LOADING, ACTIVE, FINALIZING };

struct guest_module;

/* The adapter reads this prefix from guest memory, including on fork attach.
 * A zero provider identifies the executable. Side providers are already mapped. */
struct guest_binding {
    uintptr_t address;
    const char *export_name;
    struct guest_module *provider;
};

struct guest_module {
    struct guest_binding *bindings;
    struct guest_module **dependencies;
    uint32_t binding_count;
    uint32_t dependency_count;
    uint32_t generation;
    uint32_t path_length;
    char *path;
    /* Inspect's answer. The symbol index is its last index_size bytes. */
    unsigned char *metadata;
    const unsigned char *index;
    size_t index_size;
    uintptr_t table_base, table_end;
    uintptr_t memory_base, memory_size;
    dev_t device;
    ino_t inode;
    int global;
    int reachable;
    enum module_state state;
    void *handle;
    unsigned references;
    /* The library's constructors, when they are libc's to run. */
    void (*constructors)(void);
    /* Set once they and those of the libraries it needs started to run. */
    int constructed;
    /* Never unloaded: RTLD_NODELETE, or linked with -Wl,-z,nodelete. */
    int keep;
    /* Loaded for a name without a slash. The name finds it again. */
    int named;
    /* libc.so, which supplies the libc functions the program lacks. */
    int libc;
    struct guest_module *next;
};
_Static_assert(sizeof(struct guest_binding) == 3 * sizeof(void *), "binding vector row size");
_Static_assert(offsetof(struct guest_module, generation) == 2 * sizeof(void *) + 8,
               "mapping descriptor generation offset");
_Static_assert(offsetof(struct guest_module, path) == 2 * sizeof(void *) + 16,
               "mapping descriptor path offset");

static struct guest_module *modules;
static size_t module_count;
static uint32_t generation;
static uintptr_t table_high_water;
static uintptr_t next_handle = 2;
static pthread_mutex_t modules_mutex = PTHREAD_MUTEX_INITIALIZER;
static _Thread_local unsigned lock_depth;

static int lock_modules(void)
{
    if (lock_depth == 0) {
        if (pthread_mutex_lock(&modules_mutex)) {
            __kandelo_loader_set_error("cannot lock the dynamic loader", 0);
            return 0;
        }
    }
    ++lock_depth;
    return 1;
}

static void unlock_modules(void)
{
    if (--lock_depth == 0) pthread_mutex_unlock(&modules_mutex);
}

/* The caller may already own the registry from a side initializer.
 * Pthread waiters from the parent cannot exist in the child's copy. */
static void lock_before_fork(void)
{
    if (!lock_modules()) abort();
}

static void reset_after_fork(void)
{
    pthread_mutex_t unlocked = PTHREAD_MUTEX_INITIALIZER;
    modules_mutex = unlocked;
    if (--lock_depth && pthread_mutex_lock(&modules_mutex)) abort();
}

struct library_block;
struct library_block **__kandelo_thread_blocks(char *variables);

__attribute__((constructor(101)))
static void register_loader_atfork(void)
{
    static int registered;
    /* Libraries the program was linked against load before this runs. */
    if (registered) return;
    registered = 1;
    __kandelo_thread_blocks(__builtin_wasm_tls_base());
    if (pthread_atfork(lock_before_fork, unlock_modules, reset_after_fork)) abort();
}

/* A thread's own block for the thread-local variables of a library that another
 * thread loaded. The host maps it when it makes the library's instance in the
 * thread, and unmaps it at dlclose. The mapping starts with this. */
struct library_block {
    struct library_block *next;
    size_t length;
};

/* The first word behind the thread-local variables that the kernel gives a
 * thread. The main thread's variables are where the linker put them, with other
 * data behind them. */
static char *main_variables;
static struct library_block *main_blocks;

/* Where the list of a thread starts, by the address of its variables. The host
 * calls this before a thread runs, so it must not use the stack, or a variable
 * of the thread. After a fork, the main thread has the variables of the thread
 * that forked, and with them its list. */
__attribute__((export_name("__kandelo_thread_blocks")))
struct library_block **__kandelo_thread_blocks(char *variables)
{
    /* No thread can be there before the main thread loaded a library or ran the
     * program's constructors. */
    if (!main_variables) main_variables = __builtin_wasm_tls_base();
    if (variables == main_variables) return &main_blocks;
    size_t size = (__builtin_wasm_tls_size() + 7) & ~(size_t)7;
    return (struct library_block **)(variables + size);
}

/* pthread_exit calls this last, with the thread's signals blocked. No code of a
 * library runs in the thread after it. */
void __dl_thread_cleanup(void)
{
    struct library_block **list = __kandelo_thread_blocks(__builtin_wasm_tls_base());
    struct library_block *block = *list;
    *list = 0;
    while (block) {
        struct library_block *next = block->next;
        munmap(block, block->length);
        block = next;
    }
}

/* For a thread that returned from its start routine without pthread_exit. */
__attribute__((export_name("__kandelo_release_thread_blocks")))
void __kandelo_release_thread_blocks(void)
{
    sigset_t all;
    sigfillset(&all);
    pthread_sigmask(SIG_BLOCK, &all, 0);
    __dl_thread_cleanup();
}

static void unlink_module(struct guest_module *module)
{
    struct guest_module **link = &modules;
    while (*link != module) link = &(*link)->next;
    *link = module->next;
    module->next = 0;
    --module_count;
}

static void append_module(struct guest_module *module)
{
    struct guest_module **link = &modules;
    while (*link) link = &(*link)->next;
    *link = module;
    ++module_count;
}

static void destroy_module_record(struct guest_module *module)
{
    free(module->metadata);
    free(module->bindings);
    free(module->dependencies);
    free(module->path);
    free(module);
}

static void retain_module(struct guest_module *module)
{
    if (!module || module->reachable) return;
    module->reachable = 1;
    if (module->dependencies) {
        for (uint32_t i = 0; i < module->dependency_count; ++i)
            retain_module(module->dependencies[i]);
    }
    if (module->bindings) {
        for (uint32_t i = 0; i < module->binding_count; ++i)
            retain_module(module->bindings[i].provider);
    }
}

/* The guest chooses retirement from explicit references and recorded edges.
 * Newest first keeps each consumer alive through its own finalizer. */
static int collect_modules(void)
{
    for (;;) {
        for (struct guest_module *module = modules; module; module = module->next)
            module->reachable = 0;
        for (struct guest_module *module = modules; module; module = module->next)
            if (module->references || module->keep || module->state != ACTIVE)
                retain_module(module);
        struct guest_module *dead = 0;
        for (struct guest_module *module = modules; module; module = module->next)
            if (!module->reachable) dead = module;
        if (!dead) return 0;

        dead->state = FINALIZING;
        if (dead->memory_base) {
            __cxa_finalize((void *)(uintptr_t)dead->memory_base);
            __kandelo_forget_fork_handlers((void *)(uintptr_t)dead->memory_base);
        }
        uintptr_t packet[] = {(uintptr_t)dead, 0, 0, 0};
        if (__kandelo_map_module_v3(packet, sizeof(packet), KANDELO_LOADER_RETIRE) < 0) {
            __kandelo_loader_set_error("cannot retire side module: ", dead->path);
            return -1;
        }
        unlink_module(dead);
        destroy_module_record(dead);
    }
}

/* `import_module` is null for an `env` or GOT row. A row from any other
 * import module resolves only in a library whose index declares that
 * module (KDS2, --kandelo-provide-import-module). */
static int find_module_symbol(const struct guest_module *module, const char *import_module,
                              const char *name, uintptr_t *address, uint32_t *kind,
                              const char **definition)
{
    if (import_module) {
        int provides = __kandelo_loader_index_provides(module->index, module->index_size,
                                                       import_module);
        if (provides != 1) return provides;
    }
    int found = __kandelo_loader_find_symbol(module->index, module->index_size, name,
                            address, kind, definition);
    /* A thread-local symbol's offset stays relative to the thread's block;
     * only dlsym resolves it (thread_local_address). */
    if (found == 1 && *kind != 3) {
        uintptr_t base = *kind == 1 ? module->table_base : module->memory_base;
        if (*address > UINTPTR_MAX - base) return -1;
        *address += base;
    }
    return found;
}

/* POSIX handle lookup walks the named object and its dependency closure in
 * breadth-first order. Deduplicate a dependency reached by several routes. */
static int find_in_scope(struct guest_module *const *roots, size_t root_count,
                         const char *import_module,
                         const char *name, uintptr_t *address, uint32_t *kind,
                         const char **definition,
                         struct guest_module **provider)
{
    if (!root_count) return 0;
    struct guest_module **queue = calloc(module_count, sizeof(*queue));
    if (!queue) return -1;
    size_t read_index = 0;
    size_t end = 0;
    int found = 0;
    for (;;) {
        for (size_t i = 0; i < root_count; ++i) {
            size_t known = 0;
            while (known < end && queue[known] != roots[i]) ++known;
            if (known == end) queue[end++] = roots[i];
        }
        if (read_index == end) break;
        struct guest_module *module = queue[read_index++];
        found = find_module_symbol(module, import_module, name, address, kind, definition);
        if (found) {
            *provider = module;
            break;
        }
        roots = module->dependencies;
        root_count = module->dependency_count;
    }
    free(queue);
    return found;
}

static int find_side_global_symbol(const char *import_module, const char *name,
                              uintptr_t *address, uint32_t *kind,
                              const char **definition,
                              struct guest_module **provider)
{
    int found;
    for (struct guest_module *module = modules; module; module = module->next) {
        if (module->state == ACTIVE && module->global) {
            found = find_module_symbol(module, import_module, name, address, kind, definition);
            if (found) {
                *provider = module;
                return found;
            }
        }
    }
    return 0;
}

static int read_leb(const unsigned char **at, const unsigned char *end, uint32_t *value)
{
    *value = 0;
    for (unsigned shift = 0; *at < end && shift < 35; shift += 7) {
        unsigned char byte = *(*at)++;
        *value |= (uint32_t)(byte & 0x7f) << shift;
        if (!(byte & 0x80)) return 1;
    }
    return 0;
}

/* The size of a library's data, as linked: the start of subsection 1 of
 * dylink.0, the file's first section, in the WebAssembly dynamic linking
 * convention. 0 if the file says nothing about it. */
static uint32_t library_data_size(int fd)
{
    unsigned char head[48];
    const unsigned char *at = head + 9, *end = head + sizeof(head);
    uint32_t length, size;
    if (pread(fd, head, sizeof(head), 0) != sizeof(head) || head[8] ||
        !read_leb(&at, end, &length) || memcmp(at, "\x08" "dylink.0" "\x01", 10)) return 0;
    at += 10;
    return read_leb(&at, end, &length) && read_leb(&at, end, &size) ? size : 0;
}

static char *join_path(const char *prefix, size_t prefix_length, const char *name)
{
    size_t length = strlen(name);
    if (prefix_length > SIZE_MAX - length - 1) return 0;
    char *path = malloc(prefix_length + length + 1);
    if (!path) return 0;
    memcpy(path, prefix, prefix_length);
    memcpy(path + prefix_length, name, length + 1);
    return path;
}

/* A library being loaded, and the one that needs it, up to the one the program
 * asked for: musl's needed_by. */
struct needer {
    const char *path;
    const struct needer *by;
};

static struct guest_module *load_side(const char *path, const struct needer *by);

static struct guest_module *load_searched(const char *name, const struct needer *by);

/* A library's own dependency: first the directory the library lies in, then
 * the search dlopen makes for a name, with the library's run path. */
static struct guest_module *load_needed(const struct needer *parent, const char *name)
{
    if (name[0] == '/') return load_side(name, parent);
    const char *slash = strrchr(parent->path, '/');
    char *path = join_path(parent->path, slash ? (size_t)(slash - parent->path) + 1 : 0, name);
    if (!path) {
        __kandelo_loader_set_error("cannot allocate dependency path: ", name);
        return 0;
    }
    /* A present but invalid candidate reports its actual error instead of
     * falling through to another file. */
    int beside = access(path, F_OK) == 0;
    struct guest_module *loaded = beside ? load_side(path, parent) : load_searched(name, parent);
    if (loaded) loaded->named = 1;
    free(path);
    return loaded;
}

static int read_word(const unsigned char *data, size_t end, size_t *offset,
                     uint32_t *word)
{
    if (*offset > end || end - *offset < sizeof(*word)) return 0;
    memcpy(word, data + *offset, sizeof(*word));
    *offset += sizeof(*word);
    return 1;
}

static const char *read_name(const unsigned char *data, size_t end, size_t *offset)
{
    uint32_t length;
    if (!read_word(data, end, offset, &length) || length < 2 ||
        length > end - *offset || memchr(data + *offset, 0, length) != data + *offset + length - 1)
        return 0;
    const char *name = (const char *)data + *offset;
    *offset += length;
    return name;
}

/* "unresolved side module binding: [<module>.]<name>: <path>". A row
 * from a provided import module is qualified, so dlerror says which module
 * had no provider, and every message ends with the library that needed the
 * binding, as dlerror does for any other load failure (set_refusal). */
static void set_unresolved(const char *path, const char *import_module, const char *name)
{
    char qualified[sizeof(__kandelo_loader_error.text)];
    size_t length = 0;
    const char *parts[] = {import_module, import_module ? "." : 0, name, path ? ": " : 0, path};
    for (size_t i = 0; i < sizeof(parts) / sizeof(parts[0]); ++i) {
        if (!parts[i]) continue;
        size_t count = strnlen(parts[i], sizeof(qualified) - 1 - length);
        memcpy(qualified + length, parts[i], count);
        length += count;
    }
    qualified[length] = 0;
    __kandelo_loader_set_error("unresolved side module binding: ", qualified);
}

/* Set while the libraries the program was linked against are mapped. Their
 * constructors run afterwards, so no program code runs meanwhile. */
static int starting;

/* The rest of libc. Kandelo links libc into the program, which contains only
 * the parts it uses itself. A module can need others: on Linux and the BSDs
 * libc is a shared library, and a module can call any function of it. Here
 * libc.so has all of libc, and is loaded the first time a module needs a
 * function that the program lacks.
 *
 * The process still has one copy of libc's state. In a program that can load
 * modules, the linker keeps each libc file that has state whole and lists its
 * symbols, so either the program supplies every function that uses a piece of
 * state or libc.so does. */
static const char libc_path[] = "/usr/lib/libc.musl-wasm"
#ifdef __wasm64__
    "64"
#else
    "32"
#endif
    ".so.1";
static struct guest_module *libc_module;

/* 1 when libc.so has the symbol, 0 when it does not or is not installed, and
 * -1 with an error set when it cannot be loaded. */
static int find_in_libc(const char *name, uintptr_t *address, uint32_t *kind,
                        const char **definition, struct guest_module **provider)
{
    if (!libc_module) {
        if (access(libc_path, F_OK)) return 0;
        struct guest_module *module = load_side(libc_path, 0);
        if (!module) return -1;
        module->keep = 1;
    }
    int found = find_module_symbol(libc_module, 0, name, address, kind, definition);
    if (found == 1) *provider = libc_module;
    return found;
}

/* The C++ runtime (libc++, libc++abi and the unwinder), likewise a shared
 * library on macOS, Linux and the BSDs, so that a C program can load a library
 * written in C++. A Kandelo program contains the parts of it that it uses, and
 * offers modules none of them unless it is linked with -rdynamic or against a
 * C++ library. Then a module takes all it needs from libc++.so. */
static const char libcxx_path[] = "/usr/lib/libc++.so.1";
static struct guest_module *libcxx_module;

/* Whether only the C++ runtime can have the symbol: a name of C++ code, or one
 * that compiled C++ code calls. The two exceptions are libc's. */
static int is_cxx_name(const char *name)
{
    if (!strcmp(name, "__cxa_atexit") || !strcmp(name, "__cxa_finalize")) return 0;
    return !strncmp(name, "_Z", 2) || !strncmp(name, "__cxa_", 6) ||
           !strncmp(name, "_Unwind_", 8) || !strcmp(name, "__gxx_personality_wasm0") ||
           !strcmp(name, "__dynamic_cast");
}

/* As find_in_libc, for the C++ runtime. */
static int find_in_libcxx(struct guest_module *module, const char *name, uintptr_t *address,
                          uint32_t *kind, const char **definition,
                          struct guest_module **provider)
{
    if (!is_cxx_name(name) || !strcmp(module->path, libcxx_path)) return 0;
    /* A program that offers a part of its own runtime has to offer the rest
     * too. A second copy beside it would have its own locale numbers and
     * caught exceptions, and the two would work on the same objects. */
    static const char *const offered[] = {
        "_Znwm", "__cxa_throw", "__cxa_begin_catch", "_ZSt9terminatev",
    };
    for (size_t i = 0; i < sizeof(offered) / sizeof(offered[0]); ++i) {
        uintptr_t ignored_address;
        uint32_t ignored_kind;
        const char *ignored_name;
        if (__kandelo_loader_find_executable_symbol(offered[i], &ignored_address, &ignored_kind,
                                                    &ignored_name)) return 0;
    }
    if (!libcxx_module) {
        /* The linker gives a program the runtime for the libraries it is
         * linked against, so those have no need of this. */
        if (starting || access(libcxx_path, F_OK)) return 0;
        struct guest_module *loaded = load_side(libcxx_path, 0);
        if (!loaded) return -1;
        loaded->keep = 1;
        libcxx_module = loaded;
    }
    int found = find_module_symbol(libcxx_module, 0, name, address, kind, definition);
    if (found == 1) *provider = libcxx_module;
    return found;
}

/* What libc.so needs that is in every program but not in libc.a. */
long __syscall0(long);
long __syscall1(long, long);
long __syscall2(long, long, long);
long __syscall3(long, long, long, long);
long __syscall4(long, long, long, long, long);
long __syscall5(long, long, long, long, long, long);
long __syscall6(long, long, long, long, long, long, long);
unsigned long __wasm_posix_caught_handler_depth(void);
void __wasm_posix_longjmp_cleanup(unsigned long);
int __kandelo_psync_enable(void);
long __kandelo_psync_call(unsigned, const void *, unsigned, clockid_t, const void *, int);
static uintptr_t __kandelo_thread_pointer(void) { return (uintptr_t)pthread_self(); }
extern char __stack_low[], __stack_high[];
static const struct { const char *name; void (*function)(void); } private_functions[] = {
#define ROW(name) {#name, (void (*)(void))name}
    ROW(__syscall0), ROW(__syscall1), ROW(__syscall2), ROW(__syscall3), ROW(__syscall4),
    ROW(__syscall5), ROW(__syscall6),
    {"__kandelo_caught_handler_depth", (void (*)(void))__wasm_posix_caught_handler_depth},
    {"__kandelo_longjmp_cleanup", (void (*)(void))__wasm_posix_longjmp_cleanup},
    ROW(__kandelo_thread_pointer), ROW(__kandelo_psync_enable),
    ROW(__kandelo_psync_call),
#undef ROW
};

/* musl calls some parts of libc through weak stand-ins that do nothing, so
 * that a program without the part does not contain it: exit flushes stdin only
 * in a program that uses stdin. In a program that can load modules, a module
 * may bring the part in later. References to a symbol that only the real part
 * defines link the parts that a module can bring in. Threads are not among
 * them: the linker keeps them in a program linked with -pthread or -ldl. The
 * loader itself is here too, because libc.so does not have it.
 *
 * bind_imports refers to this list, so it is in the programs that can load a
 * module. WHY not __attribute__((used)): many libraries have a function that
 * calls dlopen, and most programs never call that one. The linker drops it, and
 * the loader with all these parts has to go too. */
LOADER_PUBLIC void *__tls_symbol_address(const char *);
void __stack_chk_fail(void);
void __stdio_exit_needed(void);
void __vm_lock(void);
struct __locale_map;
const struct __locale_map *__get_locale(int, const char *);
static void *const linked_parts[] = {
    dlopen, dlsym, dlclose, dlerror, dladdr, __tls_symbol_address,
    at_quick_exit, ftrylockfile, pthread_key_create, setenv, sigaction,
    __stack_chk_fail, __stdio_exit_needed, __get_locale, __vm_lock,
    (void *)&stdin, (void *)&stdout, (void *)&stderr,
};

static int find_for_libc(const char *name, uintptr_t *address, uint32_t *kind,
                         const char **definition)
{
    int found = __kandelo_loader_find_libc_symbol(name, address, kind, definition);
    if (found) return found;
    for (size_t i = 0; i < sizeof(private_functions) / sizeof(private_functions[0]); ++i) {
        if (strcmp(private_functions[i].name, name)) continue;
        *address = (uintptr_t)private_functions[i].function;
        *kind = 1;
        *definition = private_functions[i].name;
        return 1;
    }
    char *end = !strcmp(name, "__stack_low") ? __stack_low :
                !strcmp(name, "__stack_high") ? __stack_high : 0;
    if (!end) return 0;
    *address = (uintptr_t)end;
    *kind = 2;
    *definition = name;
    return 1;
}

/* A program that never forks is linked without fork(), and libc.so leaves the
 * functions that fork to the program. Elsewhere a library that contains a call
 * of one loads into any program, and most programs never make that call. So
 * load it here too, and let the call fail as fork() does on a system without
 * it. A program linked with -ldl has the real functions.
 *
 * The host binds a library's direct calls of fork(), which fork
 * instrumentation has a part in, and takes this one from the program's export
 * (loader_v3::FORK_STAND_IN). The loader binds the rest. */
__attribute__((export_name("__kandelo_fork_unavailable"))) int __kandelo_fork_unavailable(void)
{
    errno = ENOSYS;
    return -1;
}
static int no_forkpty(int *terminal, char *name, const void *termios, const void *size)
{
    return __kandelo_fork_unavailable();
}
static int no_daemon(int keep_directory, int keep_streams) { return __kandelo_fork_unavailable(); }
static int no_wordexp(const char *words, void *result, int flags)
{
    __kandelo_fork_unavailable();
    return WRDE_NOSPACE;
}

static int find_fork_stand_in(const char *name, uintptr_t *address, uint32_t *kind,
                              const char **definition)
{
    static const struct { const char *name; void (*function)(void); } functions[] = {
        {"fork", (void (*)(void))__kandelo_fork_unavailable},
        {"vfork", (void (*)(void))__kandelo_fork_unavailable},
        {"_Fork", (void (*)(void))__kandelo_fork_unavailable},
        {"forkpty", (void (*)(void))no_forkpty},
        {"daemon", (void (*)(void))no_daemon},
        {"wordexp", (void (*)(void))no_wordexp},
    };
    for (size_t i = 0; i < sizeof(functions) / sizeof(functions[0]); ++i) {
        if (strcmp(functions[i].name, name)) continue;
        *address = (uintptr_t)functions[i].function;
        *kind = 1;
        *definition = functions[i].name;
        return 1;
    }
    return 0;
}

/* Each Inspect row is the binding kind, the import module and the name.
 * `env` and GOT rows search the executable, then RTLD_GLOBAL modules, then
 * the module's own scope. A row from another module searches the same
 * order among libraries whose index declares that module. */
static int bind_imports(struct guest_module *module, const unsigned char *metadata,
                        size_t end, size_t imports)
{
    (void)*(void *const volatile *)linked_parts;
    for (uint32_t i = 0; i < module->binding_count; ++i) {
        uint32_t binding_kind, kind;
        uintptr_t address;
        const char *definition;
        struct guest_module *provider = 0;
        if (!read_word(metadata, end, &imports, &binding_kind)) return 0;
        int weak = binding_kind & KANDELO_LOADER_BIND_WEAK;
        binding_kind &= ~KANDELO_LOADER_BIND_WEAK;
        const char *import_module = read_name(metadata, end, &imports);
        const char *name = import_module ? read_name(metadata, end, &imports) : 0;
        if (!name || binding_kind < KANDELO_LOADER_BIND_DIRECT ||
            binding_kind > KANDELO_LOADER_BIND_DATA) return 0;
        if (!strcmp(import_module, "env") || !strncmp(import_module, "GOT.", 4)) {
            import_module = 0;
        } else if (binding_kind != KANDELO_LOADER_BIND_DIRECT) {
            return 0;
        }
        int found = import_module ? __kandelo_loader_executable_provides(import_module) : 1;
        if (found == 1)
            found = module->libc ? find_for_libc(name, &address, &kind, &definition) :
                __kandelo_loader_find_executable_symbol(name, &address, &kind, &definition);
        if (found == 0 && !module->libc)
            found = find_side_global_symbol(import_module, name, &address, &kind, &definition,
                                            &provider);
        /* The local scope starts at the side module itself. wasm-ld can
         * emit an import alongside a definition of an interposable symbol.
         * Direct and GOT bindings must choose the same provider. */
        if (found == 0) {
            found = find_module_symbol(module, import_module, name, &address, &kind, &definition);
            if (found == 1) provider = module;
        }
        if (found == 0)
            found = find_in_scope(module->dependencies, module->dependency_count, import_module,
                                  name, &address, &kind, &definition, &provider);
        if (found == 0 && !import_module && !module->libc) {
            found = find_in_libcxx(module, name, &address, &kind, &definition, &provider);
            if (found < 0 && !weak) return 0;
            if (found < 0) found = 0;
        }
        if (found == 0 && !import_module && !module->libc) {
            found = find_in_libc(name, &address, &kind, &definition, &provider);
            if (found < 0 && !weak) return 0;
            if (found < 0) found = 0;
            if (found == 0) found = find_fork_stand_in(name, &address, &kind, &definition);
        }
        if (found == 0 && weak) continue;
        if (found != 1 || kind != (binding_kind == KANDELO_LOADER_BIND_DATA ? 2u : 1u) ||
            (kind == 1 && !address && provider != module)) {
            /* scripts/build-musl.sh names each libc by its internal headers. */
            if (module->libc && !strncmp(name, "__kandelo_libc_", 15))
                __kandelo_loader_set_error("the program was built with another libc than ", libc_path);
            else set_unresolved(module->path, import_module, name);
            return 0;
        }
        module->bindings[i] = (struct guest_binding){address, definition, provider};
    }
    return imports == end;
}

/* Run the constructors of the libraries a module needs, then its own. At start
 * a library's constructor can dlopen one whose turn has not come. */
static void construct(struct guest_module *module)
{
    if (module->constructed) return;
    module->constructed = 1;
    for (uint32_t i = 0; i < module->dependency_count; ++i)
        construct(module->dependencies[i]);
    if (module->constructors) module->constructors();
}

static struct guest_module *existing_module(struct guest_module *module, const char *path)
{
    if (module->state == ACTIVE) {
        if (!starting) construct(module);
        return module;
    }
    __kandelo_loader_set_error("cyclic or reentrant side module dependency: ", path);
    return 0;
}

/* The host's reason for refusing an INSPECT or MAP, which leads with the
 * boundary (a grouped process's missing variant, a variant naming other
 * bytes, a link on the variant's path). A grouped refusal ends with the
 * module's path; a reason that does not name it (an engine's link error)
 * gets ": <path>" appended, so dlerror always says which library failed.
 * Without a reason, the caller's generic message stands. */
static void set_refusal(const char *generic, const char *path)
{
    char reason[sizeof(__kandelo_loader_error.text)];
    uintptr_t packet[] = {(uintptr_t)reason, sizeof(reason), 0, 0};
    int length = __kandelo_map_module_v3(packet, sizeof(packet), KANDELO_LOADER_REASON);
    if (length > 0 && (size_t)length < sizeof(reason)) {
        reason[length] = 0;
        if (strstr(reason, path)) {
            __kandelo_loader_set_error(reason, 0);
        } else {
            /* set_error truncates the path to what fits after ": ". */
            if ((size_t)length + 2 < sizeof(reason)) memcpy(reason + length, ": ", 3);
            __kandelo_loader_set_error(reason, path);
        }
    } else {
        __kandelo_loader_set_error(generic, path);
    }
}

/* One library file while it loads. */
struct library_file {
    const char *path;
    int fd;
    uint32_t size;
    /* The kernel's name for the file's content, or 0 when it has none. */
    int version;
    /* Null when the host maps `version` from the module it holds. */
    unsigned char *bytes;
    unsigned char *metadata;
};

static int file_version(int fd)
{
    int version = fcntl(fd, F_KANDELO_FILE_VERSION);
    return version > 0 ? version : 0;
}

static void close_library(struct library_file *file)
{
    if (file->fd >= 0) close(file->fd);
    free(file->bytes);
    free(file->metadata);
    *file = (struct library_file){.fd = -1};
}

/* Metadata of a module the host holds for this version. Returns its size, or
 * zero when the file must be read. */
static int inspect_held(struct library_file *file)
{
    if (!file->version) return 0;
    uintptr_t packet[] = {file->version, 0, 0, 0};
    int size = __kandelo_map_module_v3(packet, sizeof(packet), KANDELO_LOADER_INSPECT_VERSION);
    if (size <= 0 || !(file->metadata = malloc(size))) return 0;
    packet[1] = (uintptr_t)file->metadata;
    packet[2] = size;
    if (__kandelo_map_module_v3(packet, sizeof(packet), KANDELO_LOADER_INSPECT_VERSION) == size)
        return size;
    free(file->metadata);
    file->metadata = 0;
    return 0;
}

static int read_library(struct library_file *file)
{
    uint32_t offset = 0;
    while (offset < file->size) {
        ssize_t count = read(file->fd, file->bytes + offset, file->size - offset);
        if (count < 0 && errno == EINTR) continue;
        if (count <= 0) return 0;
        /* A file whose content arrives on first use has a version only
         * then. Start over, so that the version covers every byte. */
        if (!offset && !file->version && (file->version = file_version(file->fd))) {
            if (lseek(file->fd, 0, SEEK_SET)) return 0;
            continue;
        }
        offset += count;
    }
    return 1;
}

/* Fill in the metadata and, unless the host holds the module, the bytes.
 * Returns the metadata size, or -1 with the loader error set. */
static int inspect_library(struct library_file *file)
{
    const char *path = file->path;
    file->version = file_version(file->fd);
    int size = inspect_held(file);
    if (size) return size;

    uint32_t metadata_limit = 1024 * 1024;
    file->bytes = malloc(file->size);
    file->metadata = malloc(metadata_limit);
    if (!file->bytes || !file->metadata) {
        __kandelo_loader_set_error("cannot allocate side module metadata: ", path);
        return -1;
    }
    if (!read_library(file)) {
        __kandelo_loader_set_error("cannot read side module: ", path);
        return -1;
    }
    uintptr_t packet[] = {(uintptr_t)file->bytes, file->size, (uintptr_t)file->metadata, metadata_limit};
    size = __kandelo_map_module_v3(packet, sizeof(packet), KANDELO_LOADER_INSPECT);
    if (size > 0 && (uint32_t)size > metadata_limit) {
        /* The metadata names every symbol the library imports and exports,
         * which takes megabytes for a large C++ library. */
        metadata_limit = size;
        free(file->metadata);
        file->metadata = malloc(metadata_limit);
        if (!file->metadata) {
            __kandelo_loader_set_error("cannot allocate side module metadata: ", path);
            return -1;
        }
        packet[2] = (uintptr_t)file->metadata;
        packet[3] = metadata_limit;
        size = __kandelo_map_module_v3(packet, sizeof(packet), KANDELO_LOADER_INSPECT);
    }
    if (size == -ENOEXEC) {
        __kandelo_loader_set_error(sizeof(uintptr_t) == 8
            ? "rebuild as a wasm64 Kandelo side module: "
            : "rebuild as a wasm32 Kandelo side module: ", path);
        return -1;
    }
    if (size == -EOPNOTSUPP) {
        // Each pthread Worker has its own function table; only the
        // instrumenter's table barriers keep them in step with mappings.
        __kandelo_loader_set_error("threaded program needs wasm-fork-instrument table barriers to load ", path);
        return -1;
    }
    if (size < 12 || (uint32_t)size > metadata_limit) {
        set_refusal("side module inspection failed: ", path);
        return -1;
    }
    /* Offer the module to other programs, unless the file changed during the
     * read. The host looks the file up again, so it needs a full path. */
    if (path[0] == '/' && file->version && file_version(file->fd) == file->version) {
        packet[0] = file->version;
        packet[1] = (uintptr_t)path;
        packet[2] = strlen(path);
        packet[3] = 0;
        __kandelo_map_module_v3(packet, sizeof(packet), KANDELO_LOADER_NAME_VERSION);
    }
    file->version = 0;
    unsigned char *metadata = realloc(file->metadata, size);
    if (metadata) file->metadata = metadata;
    return size;
}

static struct guest_module *load_side(const char *path, const struct needer *by)
{
    if (path[0] == '/') {
        for (struct guest_module *module = modules; module; module = module->next)
            if (!strcmp(module->path, path)) return existing_module(module, path);
    }

    struct guest_module *module = 0;
    struct library_file file = {.path = path, .fd = open(path, O_RDONLY)};
    int linked = 0;
    struct stat status;
    if (file.fd < 0 || fstat(file.fd, &status) < 0 || status.st_size <= 0 ||
        status.st_size > KANDELO_LOADER_MAX_LIBRARY_BYTES) {
        __kandelo_loader_set_error("cannot open side module: ", path);
        goto fail;
    }
    for (struct guest_module *candidate = modules; candidate; candidate = candidate->next) {
        if (candidate->device == status.st_dev && candidate->inode == status.st_ino) {
            close_library(&file);
            return existing_module(candidate, path);
        }
    }
    module = calloc(1, sizeof(*module));
    if (!module || !(module->path = strdup(path))) {
        __kandelo_loader_set_error("cannot allocate side module: ", path);
        goto fail;
    }
    module->device = status.st_dev;
    module->inode = status.st_ino;
    module->path_length = strlen(module->path);
    append_module(module);
    linked = 1;
    if (path == libc_path) module->libc = 1;

    file.size = status.st_size;
    int size = inspect_library(&file);
    if (size < 0) goto fail;
    module->memory_size = library_data_size(file.fd);
    close(file.fd);
    file.fd = -1;
    const unsigned char *metadata = module->metadata = file.metadata;
    file.metadata = 0;

    uint32_t index_size;
    size_t offset = 0;
    if (!read_word(metadata, size, &offset, &module->binding_count) ||
        !read_word(metadata, size, &offset, &index_size) ||
        !read_word(metadata, size, &offset, &module->dependency_count) ||
        module->binding_count > KANDELO_LOADER_MAX_IMPORTS ||
        module->dependency_count > KANDELO_LOADER_MAX_IMPORTS ||
        index_size < 16 || index_size > (uint32_t)size - offset)
        goto invalid;

    size_t end = size - index_size;
    // A valid edge list fits before the import list. Traverse it in the guest.
    if (module->dependency_count) {
        module->dependencies = calloc(module->dependency_count, sizeof(*module->dependencies));
        if (!module->dependencies) goto allocation_failure;
    }
    for (uint32_t i = 0; i < module->dependency_count; ++i) {
        const char *name = read_name(metadata, end, &offset);
        if (!name) goto invalid;
        module->dependencies[i] = load_needed(&(struct needer){path, by}, name);
        if (!module->dependencies[i]) goto fail;
    }
    module->index = metadata + end;
    module->index_size = index_size;
    uintptr_t constructors = 0;
    uint32_t constructors_kind;
    int constructs = __kandelo_loader_find_symbol(module->index, index_size, "__wasm_call_ctors",
                                                  &constructors, &constructors_kind, 0) == 1;
    if (module->binding_count) {
        module->bindings = calloc(module->binding_count, sizeof(*module->bindings));
        if (!module->bindings) goto allocation_failure;
    }
    if (!bind_imports(module, metadata, end, offset)) {
        if (!__kandelo_loader_error.pending) __kandelo_loader_set_error("invalid side module imports: ", path);
        goto fail;
    }

    if (generation == UINT32_MAX) {
        __kandelo_loader_set_error("side module generation exhausted", 0);
        goto fail;
    }
    module->generation = ++generation;
    uintptr_t packet[] = {
        file.bytes ? (uintptr_t)file.bytes : (uintptr_t)file.version,
        file.bytes ? file.size : 0, (uintptr_t)module, table_high_water};
    int refused = __kandelo_map_module_v3(packet, sizeof(packet),
        file.bytes ? KANDELO_LOADER_MAP : KANDELO_LOADER_MAP_VERSION);
    if (packet[3] > table_high_water) table_high_water = packet[3];
    __wasm_posix_signal_checkpoint();
    if (refused) {
        set_refusal("side module mapping failed: ", path);
        goto fail;
    }
    close_library(&file);
    module->table_base = packet[1];
    module->table_end = packet[3];
    module->memory_base = packet[2];
    /* Constructors are ordinary code: the host has finished with the module, so
     * they may start threads, fork and open libraries. */
    if (constructs) module->constructors = (void (*)(void))(constructors + module->table_base);
    /* Start-up libraries run theirs after all of them are bound. */
    if (!starting) construct(module);
    module->state = ACTIVE;
    module->keep = __kandelo_loader_index_provides(module->index, module->index_size,
                                                   "kandelo.nodelete") == 1;
    /* All start-up libraries share one scope. In it already, this library's
     * definition also serves a later library that has its own copy of the
     * same C++ type information or inline variable. */
    if (starting && !module->libc) module->global = 1;
    if (module->libc) libc_module = module;
    unlink_module(module);
    append_module(module);
    return module;

invalid:
    __kandelo_loader_set_error("invalid side module metadata: ", path);
    goto fail;
allocation_failure:
    __kandelo_loader_set_error("cannot allocate side module bindings: ", path);
fail:
    close_library(&file);
    if (module) {
        if (linked) unlink_module(module);
        destroy_module_record(module);
    }
    return 0;
}

static void promote_global(struct guest_module *module)
{
    if (module->global) return;
    module->global = 1;
    for (uint32_t i = 0; i < module->dependency_count; ++i)
        promote_global(module->dependencies[i]);
}

/* The libraries the program was linked against, its references to them and
 * its run path. wasm-ld writes this segment (sdk/lld) only for such a
 * program. */
extern __attribute__((weak)) unsigned char __start_kandelo_dynlink[];
extern __attribute__((weak)) void __kandelo_set_got(void);
extern __attribute__((weak)) void __wasm_apply_data_relocs(void);

struct dynlink_header {
    uint32_t magic, size, library_count, symbol_count, run_path, copies;
    uint32_t libraries[];
};

/* The program's code and data read `address`, its slot for the symbol. */
struct dynlink_symbol {
    uint32_t name, kind;
    uint64_t address;
};

/* A library variable whose address the program's code fixes, so the program
 * holds it: `size` bytes at `address`. Every library uses that one, because
 * the program is searched first. */
struct dynlink_copies {
    uint32_t count, reserved;
    struct {
        uint32_t name, size;
        uint64_t address;
    } rows[];
};

static const char *dynlink_text(uint32_t offset)
{
    return (const char *)__start_kandelo_dynlink + offset;
}

static const char *program_run_path(void)
{
    if (!__start_kandelo_dynlink) return 0;
    uint32_t offset = ((struct dynlink_header *)__start_kandelo_dynlink)->run_path;
    return offset ? dynlink_text(offset) : 0;
}

/* The strings of a dylink.0 run path, each followed by a colon. */
static char *join_run_path(const unsigned char *at, const unsigned char *end)
{
    uint32_t count, length;
    char *list = malloc(end - at + 1), *out = list;
    if (!list || !read_leb(&at, end, &count)) count = 0;
    while (count-- && read_leb(&at, end, &length) && length <= (size_t)(end - at)) {
        memcpy(out, at, length);
        out += length;
        *out++ = ':';
        at += length;
    }
    if (list) *out = 0;
    return list;
}

/*
 * The run path in a library's file (-Wl,-rpath), or null. wasm-ld writes it
 * where the WebAssembly dynamic linking convention puts it: subsection 5 of
 * dylink.0, the file's first section. The caller frees it.
 */
static char *library_run_path(const char *path)
{
    unsigned char head[16];
    const unsigned char *at = head + 9;
    unsigned char *section = 0;
    char *list = 0;
    uint32_t size;
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return 0;
    if (pread(fd, head, sizeof(head), 0) == sizeof(head) && !head[8] &&
        read_leb(&at, head + sizeof(head), &size) && size <= 64 * 1024 * 1024 &&
        (section = malloc(size)) && pread(fd, section, size, at - head) == (ssize_t)size) {
        const unsigned char *end = section + size;
        at = section;
        if (size > 9 && !memcmp(at, "\x08" "dylink.0", 9)) at += 9;
        else at = end;
        while (at < end && !list) {
            unsigned char kind = *at++;
            if (!read_leb(&at, end, &size) || size > (size_t)(end - at)) break;
            if (kind == 5) list = join_run_path(at, at + size);
            at += size;
        }
    }
    free(section);
    close(fd);
    return list;
}

/* The program's file, as the holder of a run path. */
static const char program_file[] = "/proc/self/exe";

/*
 * The run path directory of `length` bytes at `directory`, with $ORIGIN and
 * ${ORIGIN} replaced by the directory of `holder`, the file with that run
 * path, as in musl (fixup_rpath). Null when that directory is not known, or for
 * a set-ID program, whose file another user may have linked elsewhere. The
 * caller frees it.
 *
 * WHY: POSIX has neither run paths nor $ORIGIN. The System V ABI defines both
 * for ELF; Linux, the BSDs and illumos support them, and macOS calls the same
 * thing @loader_path. Projects such as LLVM and Rust write $ORIGIN into
 * programs whose libraries lie beside them, so that the directory can be moved,
 * and CMake has settings for it. Without it each such project would need a
 * patch to find its libraries on Kandelo.
 */
static char *run_path_directory(const char *directory, size_t length, const char *holder)
{
    char *path = strndup(directory, length);
    char *found = path;
    while (path && (found = strchr(found, '$'))) {
        size_t token = !strncmp(found, "$ORIGIN", 7) ? 7 : !strncmp(found, "${ORIGIN}", 9) ? 9 : 0;
        char program[PATH_MAX];
        const char *file = holder == program_file ? program : holder;
        ssize_t size = !token || issetugid() ? -1
            : file == holder ? (ssize_t)strlen(holder) : readlink(holder, program, sizeof program);
        const char *slash = size > 0 ? memrchr(file, '/', size) : 0;
        char *expanded = slash ? malloc(slash - file + strlen(path) + 1) : 0;
        if (expanded) {
            size_t before = found - path, origin = slash - file;
            memcpy(expanded, path, before);
            memcpy(expanded + before, file, origin);
            strcpy(expanded + before + origin, found + token);
            found = expanded + before + origin;
        }
        free(path);
        path = expanded;
    }
    return path;
}

/* Look for `name`, which `by` needs, in the colon-separated directories of
 * `list`: the run path of the file `holder`, or a plain list if that is null.
 * Returns whether the search ends here, with the library in `*loaded`, or null
 * there and an error set. */
static int search_directories(const char *list, const char *holder, const char *name,
                              const struct needer *by, struct guest_module **loaded)
{
    size_t name_length = strlen(name);
    *loaded = 0;
    for (;;) {
        list += strspn(list, ":\n");
        size_t length = strcspn(list, ":\n");
        if (!length) return 0;
        const char *directory = list;
        list += length;
        char *expanded = 0;
        if (holder && memchr(directory, '$', length)) {
            directory = expanded = run_path_directory(directory, length, holder);
            if (!expanded) continue;
            length = strlen(expanded);
        }
        int fits = length + 1 + name_length < PATH_MAX;
        char *path = fits ? malloc(length + 1 + name_length + 1) : 0;
        if (path) {
            memcpy(path, directory, length);
            path[length] = '/';
            memcpy(path + length + 1, name, name_length + 1);
        }
        free(expanded);
        if (!fits) continue;
        if (!path) {
            __kandelo_loader_set_error("cannot allocate library path: ", name);
            return 1;
        }
        int fd = open(path, O_RDONLY | O_CLOEXEC);
        int missing = fd < 0 && (errno == ENOENT || errno == ENOTDIR || errno == EACCES ||
                                 errno == ENAMETOOLONG);
        if (fd >= 0) {
            close(fd);
            *loaded = load_side(path, by);
        } else if (!missing) {
            __kandelo_loader_set_error("cannot open side module: ", path);
        }
        free(path);
        if (!missing) return 1;
    }
}

/* A loaded library that was looked for by this name. */
static struct guest_module *find_named(const char *name)
{
    for (struct guest_module *module = modules; module; module = module->next) {
        const char *slash = strrchr(module->path, '/');
        if (module->named && !strcmp(slash ? slash + 1 : module->path, name)) return module;
    }
    return 0;
}

/*
 * Load the library a name without a slash names. POSIX leaves the search to
 * the implementation; this is musl's (ldso/dynlink.c, load_library and
 * path_open): a library already loaded for the same name, so that a process
 * has one of it wherever each user would search, then LD_LIBRARY_PATH unless the process is set-user-ID or
 * set-group-ID, then the run path (-Wl,-rpath) of the library that needs it,
 * of the library that needs that one and so on, then the program's, then
 * /lib:/usr/local/lib:/usr/lib. A directory where the file is missing, not a
 * directory, not searchable or whose name is too long is skipped; any other
 * open failure ends the search, as in musl. Not read: musl's
 * /etc/ld-musl-<arch>.path. A program opens a library by name when it does not
 * know where the system put it: SDL opens libudev.so.1 this way. A library's
 * own dependencies are first looked for beside it (load_needed).
 */
static struct guest_module *load_searched(const char *name, const struct needer *by)
{
    struct guest_module *loaded = find_named(name);
    if (loaded) return existing_module(loaded, name);
    if (strlen(name) <= NAME_MAX) {
        const char *list = issetugid() ? 0 : getenv("LD_LIBRARY_PATH");
        if (list && search_directories(list, 0, name, by, &loaded)) return loaded;
        for (const struct needer *library = by; library; library = library->by) {
            char *run_path = library_run_path(library->path);
            int found = run_path && search_directories(run_path, library->path, name, by, &loaded);
            free(run_path);
            if (found) return loaded;
        }
        list = program_run_path();
        if (list && search_directories(list, program_file, name, by, &loaded)) return loaded;
        if (search_directories(KANDELO_LOADER_LIBRARY_PATH, 0, name, by, &loaded))
            return loaded;
    }
    __kandelo_loader_set_error("library not found in the library search path: ", name);
    return 0;
}

/* RTLD_NOLOAD: the library when it is loaded already, and never an error to
 * the program beyond the null handle. */
static struct guest_module *find_loaded(const char *path)
{
    struct stat status;
    struct guest_module *found = 0;
    if (!strchr(path, '/')) {
        found = find_named(path);
    } else if (!stat(path, &status)) {
        for (struct guest_module *module = modules; module && !found; module = module->next)
            if (module->device == status.st_dev && module->inode == status.st_ino) found = module;
    }
    if (found && found->state == ACTIVE) return found;
    __kandelo_loader_set_error("library not already loaded: ", path);
    return 0;
}

static void *open_side(const char *path, int flags)
{
    if (!lock_modules()) return 0;
    int named = !strchr(path, '/');
    struct guest_module *module = flags & RTLD_NOLOAD ? find_loaded(path) :
        named ? load_searched(path, 0) : load_side(path, 0);
    if (module && named) module->named = 1;
    void *handle = 0;
    if (module) {
        if (module->references == UINT32_MAX) {
            __kandelo_loader_set_error("side module reference count exhausted: ", path);
        } else {
            if (!module->references) {
                if (next_handle == UINTPTR_MAX) {
                    __kandelo_loader_set_error("dynamic loader handle space exhausted", 0);
                    goto finish;
                }
                module->handle = (void *)next_handle++;
            }
            if (flags & RTLD_GLOBAL) promote_global(module);
            if (flags & RTLD_NODELETE) module->keep = 1;
            ++module->references;
            handle = module->handle;
        }
    }
finish:
    if (!handle) {
        struct loader_error error = __kandelo_loader_error;
        collect_modules();
        __kandelo_loader_error = error;
    }
    unlock_modules();
    return handle;
}

/* POSIX dlsym of a thread-local object names the calling thread's instance.
 * The host knows the calling thread's block for each mapped module (the
 * module's __tls_base in this thread's instance). */
static void *thread_local_address(struct guest_module *module, uintptr_t offset,
                                  const char *name)
{
    uintptr_t packet[] = {(uintptr_t)module, 0, 0, 0};
    if (__kandelo_map_module_v3(packet, sizeof(packet), KANDELO_LOADER_TLS_BASE) < 0 ||
        !packet[1] || offset > UINTPTR_MAX - packet[1]) {
        __kandelo_loader_set_error("no thread-local block for symbol: ", name);
        return 0;
    }
    return (void *)(packet[1] + offset);
}

static struct guest_module *resolve_handle(const void *handle)
{
    for (struct guest_module *module = modules; module; module = module->next)
        if (module->handle == handle && module->state == ACTIVE && module->references) return module;
    return 0;
}
static void *lookup_side(void *handle, int global_scope, const char *name)
{
    if (!lock_modules()) return 0;
    uintptr_t address = 0;
    uint32_t kind;
    struct guest_module *provider = 0;
    int found;
    if (global_scope) {
        found = find_side_global_symbol(0, name, &address, &kind, 0, &provider);
        if (found == 0) {
            found = find_in_libc(name, &address, &kind, 0, &provider);
            if (found < 0) {
                /* The error says why libc.so could not be loaded. */
                unlock_modules();
                return 0;
            }
        }
    } else {
        struct guest_module *module = resolve_handle(handle);
        if (!module) {
            unlock_modules();
            __kandelo_loader_set_error("invalid dynamic loader handle", 0);
            return 0;
        }
        found = find_module_symbol(module, 0, name, &address, &kind, 0);
        if (found) provider = module;
        if (found == 0)
            found = find_in_scope(module->dependencies, module->dependency_count, 0,
                                  name, &address, &kind, 0, &provider);
    }
    void *result = 0;
    if (found == 1 && kind == 3)
        result = thread_local_address(provider, address, name);
    else if (found == 1)
        result = (void *)address;
    else
        __kandelo_loader_set_error(found < 0 ? "invalid side symbol index: " : "symbol not found: ", name);
    unlock_modules();
    return result;
}

static int close_side(void *handle)
{
    if (!lock_modules()) return -1;
    struct guest_module *module = resolve_handle(handle);
    if (!module) {
        unlock_modules();
        __kandelo_loader_set_error("invalid dynamic loader handle", 0);
        return -1;
    }
    --module->references;
    int status = collect_modules();
    unlock_modules();
    return status;
}

LOADER_PUBLIC void *dlopen(const char *path, int flags)
{
    /* As in glibc: one of the two binding modes, and only known options. */
    int mode = flags & ~(RTLD_GLOBAL | RTLD_NOLOAD | RTLD_NODELETE);
    if (mode != RTLD_NOW && mode != RTLD_LAZY) {
        __kandelo_loader_set_error("invalid dlopen flags", 0);
        return 0;
    }
    if (!path) return __kandelo_loader_open_main();
    static const struct loader_scope scope = { lookup_side, close_side };
    __kandelo_loader_set_scope(&scope);
    return open_side(path, flags);
}

static struct dynlink_symbol *program_symbols(uint32_t *count)
{
    struct dynlink_header *header = (void *)__start_kandelo_dynlink;
    *count = header->symbol_count;
    return (void *)(__start_kandelo_dynlink +
                    ((sizeof(*header) + 4 * header->library_count + 7) & ~7ul));
}

static _Noreturn void start_failure(void)
{
    const char *parts[] = {program_invocation_name,
        ": error while loading shared libraries: ", dlerror(), "\n"};
    for (size_t i = 0; i < sizeof(parts) / sizeof(parts[0]); ++i)
        if (parts[i]) write(2, parts[i], strlen(parts[i]));
    _exit(127);
}

/* The module whose static data contains the address, or null for the program,
 * whose static data is below every module. */
static struct guest_module *module_at(const void *address)
{
    struct guest_module *found = 0;
    for (struct guest_module *module = modules; module; module = module->next)
        if (module->memory_base <= (uintptr_t)address &&
            (!found || module->memory_base > found->memory_base)) found = module;
    return found;
}

extern char __global_base[], __data_end[];

/* What dladdr() (libc's, which refers to this weakly) can't know: the library
 * an address is in, if any, and the symbol there. A function's address is its
 * table slot, below all data. Returns whether a library has the address. */
LOADER_INTERNAL int __kandelo_loader_dladdr(uintptr_t address, Dl_info *info)
{
    uint32_t kind = address < (uintptr_t)__global_base ? 1 : 2;
    uintptr_t symbol = 0, base = 0;
    struct guest_module *found = 0;
    if (!lock_modules()) return 0;
    /* The highest base: a library whose constructor loaded another one shares
     * the end of its table slots. */
    for (struct guest_module *module = modules; module; module = module->next) {
        uintptr_t start = kind == 1 ? module->table_base : module->memory_base;
        uintptr_t end = kind == 1 ? module->table_end : start + module->memory_size;
        if (start && start <= address && address < end && start > base) {
            found = module;
            base = start;
        }
    }
    if (found) {
        info->dli_fname = found->path;
        info->dli_fbase = (void *)found->memory_base;
    }
    if (found || address < (uintptr_t)__data_end)
        info->dli_sname = __kandelo_loader_find_address(found ? found->index : 0,
            found ? found->index_size : 0, kind, address - base, &symbol);
    if (info->dli_sname) info->dli_saddr = (void *)(symbol + base);
    unlock_modules();
    return !!found;
}

/* Where a module uses a thread-local variable that another module defines,
 * wasm-ld puts a call of this (sdk/lld, Ctx::KandeloThreadLocal). It returns
 * the calling thread's instance. The caller keeps the address, so this runs
 * once for each variable in each thread. The name is in the calling module,
 * which finds the variable as it finds the other symbols it imports. */
LOADER_PUBLIC void *__tls_symbol_address(const char *name)
{
    struct loader_error error = __kandelo_loader_error;
    uintptr_t address = 0;
    uint32_t kind = 0;
    struct guest_module *provider = 0;
    if (!lock_modules()) start_failure();
    struct guest_module *module = module_at(name);
    int found = __kandelo_loader_find_executable_symbol(name, &address, &kind, 0);
    if (found == 0) found = find_side_global_symbol(0, name, &address, &kind, 0, &provider);
    if (found == 0 && module)
        found = find_in_scope(&module, 1, 0, name, &address, &kind, 0, &provider);
    void *result = 0;
    if (found == 1 && kind == 3)
        result = provider ? thread_local_address(provider, address, name) :
            (char *)__builtin_wasm_tls_base() + address;
    else
        set_unresolved(module ? module->path : 0, 0, name);
    unlock_modules();
    if (!result) start_failure();
    __kandelo_loader_error = error;
    return result;
}

/* wasm-ld calls this in __wasm_call_ctors: after the C++ library's own
 * initializers, which are in the program and which library constructors may
 * need, and before every constructor of the program. */
LOADER_INTERNAL void __kandelo_start_libraries(void)
{
    const struct dynlink_header *header = (void *)__start_kandelo_dynlink;
    static const struct loader_scope scope = { lookup_side, close_side };
    register_loader_atfork();
    __kandelo_loader_set_scope(&scope);
    struct guest_module **roots = calloc(header->library_count, sizeof(*roots));
    if (!roots || !lock_modules()) {
        __kandelo_loader_set_error("cannot allocate the library list", 0);
        start_failure();
    }
    starting = 1;
    for (uint32_t i = 0; i < header->library_count; ++i) {
        const char *name = dynlink_text(header->libraries[i]);
        roots[i] = strchr(name, '/') ? load_side(name, 0) : load_searched(name, 0);
        if (!roots[i]) start_failure();
        /* A reference no dlclose can drop. */
        if (!roots[i]->references++) roots[i]->handle = (void *)next_handle++;
        roots[i]->named = 1;
        promote_global(roots[i]);
    }
    starting = 0;

    /* The final binding follows the search order: the libraries in link
     * order, breadth first. */
    uint32_t count;
    struct dynlink_symbol *symbols = program_symbols(&count);
    for (uint32_t i = 0; i < count; ++i) {
        const char *name = dynlink_text(symbols[i].name);
        uintptr_t address;
        uint32_t kind;
        struct guest_module *provider;
        int found = find_in_scope(roots, header->library_count, 0, name, &address, &kind, 0, &provider);
        if (found != 1 || kind != symbols[i].kind) {
            __kandelo_loader_set_error(found == 1 ? "symbol has the wrong kind: " :
                                       "symbol not found: ", name);
            start_failure();
        }
        symbols[i].address = address;
    }
    const struct dynlink_copies *copies =
        header->copies ? (void *)(__start_kandelo_dynlink + header->copies) : 0;
    for (uint32_t i = 0; copies && i < copies->count; ++i) {
        const char *name = dynlink_text(copies->rows[i].name);
        uintptr_t address;
        uint32_t kind;
        struct guest_module *provider;
        int found = find_in_scope(roots, header->library_count, 0, name, &address, &kind, 0, &provider);
        if (found != 1 || kind != 2) {
            __kandelo_loader_set_error("variable not found: ", name);
            start_failure();
        }
        /* The library's initial value. Its relocations are already applied and
         * no constructor has run. */
        memcpy((void *)(uintptr_t)copies->rows[i].address, (void *)address,
               copies->rows[i].size);
    }
    __kandelo_set_got();
    /* Not guarded by its address: wasm-ld defines it only after resolving
     * weak references, so the address of this weak symbol would be null. */
    __wasm_apply_data_relocs();
    free(roots);
    /* The list has the order in which mapping finished: dependencies first.
     * A constructor may dlopen, which changes the list. */
    for (struct guest_module *module = modules; module;) {
        int ran = !module->constructed;
        construct(module);
        module = ran ? modules : module->next;
    }
    unlock_modules();
}
