/* Symbol lookup against the linker-emitted executable index. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <string.h>
#include "kandelo-loader-wire.h"
#include "loader-internal.h"

/* The index wasm-ld writes (sdk/lld; layout in loader_v2,
 * crates/program-abi). A KDS1 index has a zero fourth word. In a KDS2
 * index it is the byte offset of the import modules the library provides:
 * a u32 count, then that many NUL-terminated names. */
struct dynsym_header {
    uint32_t magic;
    uint32_t size;
    uint32_t count;
    uint32_t provided_modules;
};

struct dynsym_entry {
    uint32_t name;
    uint32_t kind;
    uint64_t value;
};


/* wasm-ld's flags in the kind word of an executable's row: the symbol is
 * libc's, and it is private to libc (hidden, or a platform hook). */
#define ROW_LIBC 0x100u
#define ROW_PRIVATE 0x200u

extern const unsigned char __start_kandelo_dynsym[];
extern const unsigned char __stop_kandelo_dynsym[];

_Thread_local struct loader_error __kandelo_loader_error;
#define error_buffer __kandelo_loader_error.text
#define error_pending __kandelo_loader_error.pending

static void *const main_handle = (void *)(uintptr_t)1;
static unsigned open_count;

void __kandelo_loader_set_error(const char *message, const char *name)
{
    size_t length = strlen(message);
    memcpy(error_buffer, message, length);
    if (name) {
        size_t count = strnlen(name, sizeof(error_buffer) - 1 - length);
        memcpy(error_buffer + length, name, count);
        length += count;
    }
    error_buffer[length] = 0;
    error_pending = 1;
}

_Static_assert(sizeof(struct dynsym_header) == KANDELO_LOADER_INDEX_HEADER_BYTES, "dynsym header");
_Static_assert(sizeof(struct dynsym_entry) == KANDELO_LOADER_INDEX_ROW_BYTES, "dynsym row");
_Static_assert(offsetof(struct dynsym_header, provided_modules) ==
               KANDELO_LOADER_INDEX_PROVIDED_MODULES_OFFSET, "dynsym provided modules");

/* Read and check an index header. Returns the offset where the names
 * start, or 0 when the index is malformed. The provided-module list of a
 * KDS2 index lies after the rows and is checked whole here, so a lookup
 * never reads past the index. */
static size_t read_header(const unsigned char *base, size_t size, struct dynsym_header *header)
{
    if (size < sizeof(*header)) return 0;
    memcpy(header, base, sizeof(*header));
    if (header->size != size ||
        header->count > (size - sizeof(*header)) / sizeof(struct dynsym_entry))
        return 0;
    size_t string_start = sizeof(*header) + header->count * sizeof(struct dynsym_entry);
    if (header->magic == KANDELO_LOADER_INDEX_MAGIC_V1)
        return header->provided_modules == 0 ? string_start : 0;
    if (header->magic != KANDELO_LOADER_INDEX_MAGIC_V2 ||
        header->provided_modules < string_start ||
        header->provided_modules > size - sizeof(uint32_t))
        return 0;
    uint32_t count;
    size_t offset = header->provided_modules;
    memcpy(&count, base + offset, sizeof(count));
    offset += sizeof(count);
    for (uint32_t i = 0; i < count; ++i) {
        const unsigned char *end = offset < size ? memchr(base + offset, 0, size - offset) : 0;
        if (!end || end == base + offset) return 0;
        offset = end - base + 1;
    }
    return string_start;
}

int __kandelo_loader_index_provides(const unsigned char *base, size_t size, const char *module)
{
    struct dynsym_header header;
    if (!read_header(base, size, &header)) return -1;
    if (header.magic == KANDELO_LOADER_INDEX_MAGIC_V1) return 0;
    uint32_t count;
    size_t offset = header.provided_modules;
    memcpy(&count, base + offset, sizeof(count));
    offset += sizeof(count);
    for (uint32_t i = 0; i < count; ++i) {
        const char *candidate = (const char *)base + offset;
        if (!strcmp(candidate, module)) return 1;
        offset += strlen(candidate) + 1;
    }
    return 0;
}

int __kandelo_loader_find_symbol(const unsigned char *base, size_t size, const char *name,
                       uintptr_t *address, uint32_t *kind, const char **definition)
{
    struct dynsym_header header;
    size_t string_start = read_header(base, size, &header);
    if (!string_start) return -1;

    size_t first = 0;
    size_t end = header.count;
    while (first < end) {
        size_t middle = first + (end - first) / 2;
        struct dynsym_entry entry;
        memcpy(&entry, base + sizeof(header) + middle * sizeof(entry), sizeof(entry));
        if (entry.name < string_start || entry.name >= size)
            return -1;

        const char *candidate = (const char *)base + entry.name;
        if (!memchr(candidate, 0, size - entry.name))
            return -1;

        int order = strcmp(name, candidate);
        if (order < 0) {
            end = middle;
        } else if (order > 0) {
            first = middle + 1;
        } else {
            /* Kind 3 is a thread-local symbol: its value is an offset into
             * the module's thread-local block, which each thread has its
             * own of. The caller adds the calling thread's base. */
            uint32_t plain = entry.kind & ~(ROW_LIBC | ROW_PRIVATE);
            if ((plain < 1 || plain > 3) || entry.value > UINTPTR_MAX)
                return -1;
            *address = entry.value;
            *kind = entry.kind;
            if (definition) *definition = candidate;
            return 1;
        }
    }
    return 0;
}

const char *__kandelo_loader_find_address(const unsigned char *base, size_t size, uint32_t kind,
                                          uintptr_t address, uintptr_t *symbol)
{
    if (!size) {
        base = __start_kandelo_dynsym;
        size = (uintptr_t)__stop_kandelo_dynsym - (uintptr_t)__start_kandelo_dynsym;
    }
    struct dynsym_header header;
    size_t string_start = read_header(base, size, &header);
    const char *found = 0;
    for (size_t i = 0; string_start && i < header.count; ++i) {
        struct dynsym_entry entry;
        memcpy(&entry, base + sizeof(header) + i * sizeof(entry), sizeof(entry));
        if ((entry.kind & ~ROW_LIBC) != kind || entry.value > address ||
            (kind == 1 && entry.value != address) || (found && entry.value <= *symbol) ||
            entry.name < string_start || entry.name >= size ||
            !memchr(base + entry.name, 0, size - entry.name))
            continue;
        found = (const char *)base + entry.name;
        *symbol = entry.value;
    }
    return found;
}

static int find_executable_row(const char *name, uintptr_t *address, uint32_t *kind,
                               const char **definition)
{
    size_t size = (uintptr_t)__stop_kandelo_dynsym - (uintptr_t)__start_kandelo_dynsym;
    return __kandelo_loader_find_symbol(__start_kandelo_dynsym, size, name, address, kind, definition);
}

int __kandelo_loader_find_executable_symbol(const char *name, uintptr_t *address,
                                  uint32_t *kind, const char **definition)
{
    int found = find_executable_row(name, address, kind, definition);
    if (found == 1 && (*kind & ROW_PRIVATE)) return 0;
    if (found == 1) *kind &= ~ROW_LIBC;
    return found;
}

int __kandelo_loader_find_libc_symbol(const char *name, uintptr_t *address,
                                  uint32_t *kind, const char **definition)
{
    static const char allocator[] = "malloc\0free\0calloc\0realloc\0aligned_alloc\0"
                                    "memalign\0posix_memalign\0malloc_usable_size\0";
    int found = find_executable_row(name, address, kind, definition);
    if (found != 1) return found;
    int libc = *kind & ROW_LIBC;
    *kind &= ~(ROW_LIBC | ROW_PRIVATE);
    for (const char *entry = allocator; !libc && *entry; entry += strlen(entry) + 1)
        libc = !strcmp(entry, name);
    return !!libc;
}

int __kandelo_loader_executable_provides(const char *module)
{
    size_t size = (uintptr_t)__stop_kandelo_dynsym - (uintptr_t)__start_kandelo_dynsym;
    return __kandelo_loader_index_provides(__start_kandelo_dynsym, size, module);
}

static const struct loader_scope *side_scope;

void __kandelo_loader_set_scope(const struct loader_scope *scope)
{
    __atomic_store_n(&side_scope, scope, __ATOMIC_RELEASE);
}

void *__kandelo_loader_open_main(void)
{
    unsigned count = __atomic_load_n(&open_count, __ATOMIC_RELAXED);
    do {
        if (count == UINT32_MAX) {
            __kandelo_loader_set_error("main handle reference count exhausted", 0);
            return 0;
        }
    } while (!__atomic_compare_exchange_n(&open_count, &count, count + 1, 1,
                                          __ATOMIC_RELAXED, __ATOMIC_RELAXED));
    return main_handle;
}

LOADER_PUBLIC void *dlsym(void *handle, const char *name)
{
    if (handle == RTLD_NEXT) {
        __kandelo_loader_set_error("RTLD_NEXT is unsupported", 0);
        return 0;
    }
    if (!name) {
        __kandelo_loader_set_error("invalid dynamic symbol name", 0);
        return 0;
    }

    int global_scope = handle == RTLD_DEFAULT ||
        (handle == main_handle && __atomic_load_n(&open_count, __ATOMIC_RELAXED));
    if (global_scope) {
        uintptr_t address = 0;
        uint32_t kind;
        int found = __kandelo_loader_find_executable_symbol(name, &address, &kind, 0);
        /* The calling thread's instance of a thread-local variable. */
        if (found == 1 && kind == 3) address += (uintptr_t)__builtin_wasm_tls_base();
        if (found == 1) return (void *)address;
        if (found != 0) {
            __kandelo_loader_set_error("invalid executable symbol index: ", name);
            return 0;
        }
    }

    const struct loader_scope *scope = __atomic_load_n(&side_scope, __ATOMIC_ACQUIRE);
    if (scope && (handle != main_handle || global_scope))
        return scope->lookup(handle, global_scope, name);
    __kandelo_loader_set_error(global_scope ? "symbol not found: " :
        "invalid dynamic loader handle", global_scope ? name : 0);
    return 0;
}

LOADER_PUBLIC int dlclose(void *handle)
{
    if (handle == main_handle) {
        unsigned count = __atomic_load_n(&open_count, __ATOMIC_RELAXED);
        while (count) {
            if (__atomic_compare_exchange_n(&open_count, &count, count - 1, 1,
                                            __ATOMIC_RELAXED, __ATOMIC_RELAXED))
                return 0;
        }
    } else {
        const struct loader_scope *scope = __atomic_load_n(&side_scope, __ATOMIC_ACQUIRE);
        if (scope) return scope->close(handle);
    }
    __kandelo_loader_set_error("invalid dynamic loader handle", 0);
    return -1;
}

LOADER_PUBLIC char *dlerror(void)
{
    if (!error_pending)
        return 0;
    error_pending = 0;
    return error_buffer;
}
