/* Guest-owned named-module mapping and lifetime. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <pthread.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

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
    uintptr_t table_base;
    uintptr_t memory_base;
    dev_t device;
    ino_t inode;
    int global;
    int reachable;
    enum module_state state;
    void *handle;
    unsigned references;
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

__attribute__((constructor(101)))
static void register_loader_atfork(void)
{
    if (pthread_atfork(lock_before_fork, unlock_modules, reset_after_fork)) abort();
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
            if (module->references || module->state != ACTIVE)
                retain_module(module);
        struct guest_module *dead = 0;
        for (struct guest_module *module = modules; module; module = module->next)
            if (!module->reachable) dead = module;
        if (!dead) return 0;

        dead->state = FINALIZING;
        if (dead->memory_base) __cxa_finalize((void *)(uintptr_t)dead->memory_base);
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

static struct guest_module *load_side(const char *path);

static struct guest_module *load_needed(const char *parent, const char *name)
{
    if (name[0] == '/') return load_side(name);
    const char *slash = strrchr(parent, '/');
    const char *prefixes[] = {parent, "/lib/", "/usr/lib/", "/usr/local/lib/"};
    size_t lengths[] = {slash ? (size_t)(slash - parent) + 1 : 0, 5, 9, 15};
    for (size_t i = 0; i < sizeof(lengths) / sizeof(lengths[0]); ++i) {
        char *path = join_path(prefixes[i], lengths[i], name);
        if (!path) {
            __kandelo_loader_set_error("cannot allocate dependency path: ", name);
            return 0;
        }
        /* Search only for a present entry. A present but invalid candidate
         * reports its actual error instead of falling through to another file. */
        if (access(path, F_OK) == 0) {
            struct guest_module *loaded = load_side(path);
            free(path);
            return loaded;
        }
        free(path);
    }
    __kandelo_loader_set_error("side module dependency not found: ", name);
    return 0;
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

/* Each Inspect row is the binding kind, the import module and the name.
 * `env` and GOT rows search the executable, then RTLD_GLOBAL modules, then
 * the module's own scope. A row from another module searches the same
 * order among libraries whose index declares that module. */
static int bind_imports(struct guest_module *module, const unsigned char *metadata,
                        size_t end, size_t imports)
{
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
            found = __kandelo_loader_find_executable_symbol(name, &address, &kind, &definition);
        if (found == 0)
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
        if (found == 0 && weak) continue;
        if (found != 1 || kind != (binding_kind == KANDELO_LOADER_BIND_DATA ? 2u : 1u) ||
            (kind == 1 && !address && provider != module)) {
            set_unresolved(module->path, import_module, name);
            return 0;
        }
        module->bindings[i] = (struct guest_binding){address, definition, provider};
    }
    return imports == end;
}

static struct guest_module *existing_module(struct guest_module *module, const char *path)
{
    if (module->state == ACTIVE) return module;
    __kandelo_loader_set_error("cyclic or reentrant side module dependency: ", path);
    return 0;
}

/* The host's reason for refusing a MAP or ADVANCE, which leads with the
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

    const uint32_t metadata_limit = 1024 * 1024;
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
        __kandelo_loader_set_error("side module inspection failed: ", path);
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

static struct guest_module *load_side(const char *path)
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
        status.st_size > 64 * 1024 * 1024) {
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

    file.size = status.st_size;
    int size = inspect_library(&file);
    if (size < 0) goto fail;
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
        module->dependencies[i] = load_needed(path, name);
        if (!module->dependencies[i]) goto fail;
    }
    module->index = metadata + end;
    module->index_size = index_size;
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
    int transaction = __kandelo_map_module_v3(packet, sizeof(packet),
        file.bytes ? KANDELO_LOADER_MAP : KANDELO_LOADER_MAP_VERSION);
    if (transaction <= 0) {
        set_refusal("side module mapping failed: ", path);
        goto fail;
    }
    close_library(&file);
    packet[0] = transaction;
    for (;;) {
        int entry = __kandelo_map_module_v3(packet, sizeof(packet), KANDELO_LOADER_ADVANCE);
        if (packet[3] > table_high_water) table_high_water = packet[3];
        __wasm_posix_signal_checkpoint();
        if (entry < 0) {
            set_refusal("side module activation failed: ", path);
            goto fail;
        }
        if (entry == 0) break;
        ((void (*)(void))(uintptr_t)entry)();
    }
    module->table_base = packet[1];
    module->memory_base = packet[2];
    module->state = ACTIVE;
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

/*
 * Load the library a dlopen name without a slash names. POSIX leaves the
 * search to the implementation; this is musl's (ldso/dynlink.c,
 * load_library and path_open): LD_LIBRARY_PATH unless the process is
 * set-user-ID or set-group-ID, then /lib:/usr/local/lib:/usr/lib. A
 * directory where the file is missing, not a directory, not searchable
 * or whose name is too long is skipped; any other open failure ends the
 * search, as in musl. Not read:
 * musl's /etc/ld-musl-<arch>.path. A program opens a library by name when
 * it does not know where the system put it: SDL opens libudev.so.1 this
 * way. A side module's own dependencies keep load_needed's search, which
 * starts in the directory of the module that needs them.
 */
static struct guest_module *load_searched(const char *name)
{
    size_t name_length = strlen(name);
    if (name_length <= NAME_MAX) {
        const char *env_path = issetugid() ? 0 : getenv("LD_LIBRARY_PATH");
        const char *paths[] = { env_path, "/lib:/usr/local/lib:/usr/lib" };
        for (size_t i = 0; i < sizeof(paths) / sizeof(paths[0]); ++i) {
            const char *s = paths[i];
            if (!s) continue;
            for (;;) {
                s += strspn(s, ":\n");
                size_t l = strcspn(s, ":\n");
                if (!l) break;
                const char *dir = s;
                s += l;
                if (l + 1 + name_length >= PATH_MAX) continue;
                char *path = malloc(l + 1 + name_length + 1);
                if (!path) {
                    __kandelo_loader_set_error("cannot allocate library path: ", name);
                    return 0;
                }
                memcpy(path, dir, l);
                path[l] = '/';
                memcpy(path + l + 1, name, name_length + 1);
                int fd = open(path, O_RDONLY | O_CLOEXEC);
                if (fd >= 0) {
                    close(fd);
                    struct guest_module *loaded = load_side(path);
                    free(path);
                    return loaded;
                }
                if (errno != ENOENT && errno != ENOTDIR && errno != EACCES &&
                    errno != ENAMETOOLONG) {
                    __kandelo_loader_set_error("cannot open side module: ", path);
                    free(path);
                    return 0;
                }
                free(path);
            }
        }
    }
    __kandelo_loader_set_error("library not found in the library search path: ", name);
    return 0;
}

static void *open_side(const char *path, int flags)
{
    if (!lock_modules()) return 0;
    struct guest_module *module = strchr(path, '/') ?
        load_side(path) : load_searched(path);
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
    if (flags != RTLD_NOW && flags != RTLD_LAZY &&
        flags != (RTLD_NOW | RTLD_GLOBAL) && flags != (RTLD_LAZY | RTLD_GLOBAL)) {
        __kandelo_loader_set_error("invalid dlopen flags", 0);
        return 0;
    }
    if (!path) return __kandelo_loader_open_main();
    static const struct loader_scope scope = { lookup_side, close_side };
    __kandelo_loader_set_scope(&scope);
    return open_side(path, flags);
}
