/*
 * ldd: print the shared libraries a program or library loads, and where the
 * loader finds each. Linux, the BSDs and Solaris ship it with the system; build
 * tools such as GObject Introspection's scanner read it.
 *
 * WHY it reads the files: those systems have the dynamic loader itself print
 * the list, which runs part of the program. Kandelo's loader is inside each
 * program, so this reads what the linker recorded (docs/program-extensions.md)
 * and searches as libc/glue/dlopen.c does. The two orders must agree.
 */

/* The loader's own directories: LOADER3_LIBRARY_PATH in crates/program-abi. */
#define LDD_SYSTEM_PATH "/lib:/usr/local/lib:/usr/lib"

struct ldd_module {
    char *name;             /* as the module that needs it names it */
    char *path;             /* null when it is not found */
    char *run_path;         /* directories joined with ':', or null */
    char **needed;
    size_t needed_count;
    struct ldd_module *by;  /* the library that needs this one; null for the program */
    struct ldd_module *next;
};

static unsigned long long ldd_leb(FILE *file) {
    unsigned long long value = 0;
    for (int shift = 0, byte; (byte = getc(file)) != EOF; shift += 7) {
        if (shift < 64) value |= (unsigned long long)(byte & 0x7f) << shift;
        if (!(byte & 0x80)) break;
    }
    return value;
}

static void *ldd_memory(void *memory) {
    if (memory) return memory;
    perror("ldd");
    exit(1);
}

static void ldd_need(struct ldd_module *module, char *name) {
    module->needed = ldd_memory(realloc(module->needed, (module->needed_count + 1) * sizeof(char *)));
    module->needed[module->needed_count++] = name;
}

/* A string of `size` bytes from here. Null at the end of a damaged file. */
static char *ldd_text(FILE *file, size_t size) {
    if (size > 1 << 20) return NULL;
    char *text = ldd_memory(calloc(size + 1, 1));
    if (fread(text, 1, size, file) == size) return text;
    free(text);
    return NULL;
}

/* A library's list: subsections with a type and a size, 2 the libraries it
 * needs and 5 its run path. */
static void ldd_read_library(FILE *file, off_t end, struct ldd_module *module) {
    while (ftello(file) < end && !feof(file)) {
        int kind = getc(file);
        unsigned long long size = ldd_leb(file);
        off_t next = ftello(file) + (off_t)size;
        for (unsigned long long count = kind == 2 || kind == 5 ? ldd_leb(file) : 0; count && !feof(file); count--) {
            char *text = ldd_text(file, ldd_leb(file));
            if (!text) return;
            if (kind == 2) {
                ldd_need(module, text);
            } else {
                size_t length = module->run_path ? strlen(module->run_path) : 0;
                module->run_path = ldd_memory(realloc(module->run_path, length + strlen(text) + 2));
                sprintf(module->run_path + length, "%s%s", length ? ":" : "", text);
                free(text);
            }
        }
        fseeko(file, next, SEEK_SET);
    }
}

/* A program's list: the data segment that begins with KDL1. */
static int ldd_read_program(FILE *file, struct ldd_module *module) {
    for (unsigned long long count = ldd_leb(file); count && !feof(file); count--) {
        unsigned long long flags = ldd_leb(file);
        if (flags == 2) ldd_leb(file);
        if (flags != 1)
            for (int op; (op = getc(file)) != 0x0b && op != EOF;)
                if (op == 0x41 || op == 0x42 || op == 0x23) ldd_leb(file);
        unsigned long long size = ldd_leb(file);
        off_t start = ftello(file);
        unsigned header[6];
        if (size >= sizeof header && fread(header, 1, sizeof header, file) == sizeof header &&
            !memcmp(header, "KDL1", 4) && header[1] <= size) {
            fseeko(file, start, SEEK_SET);
            char *segment = ldd_text(file, size);
            if (!segment) return 0;
            const unsigned *names = (const unsigned *)(segment + sizeof header);
            for (unsigned i = 0; i < header[2] && sizeof header + (i + 1) * 4 <= size; i++)
                if (names[i] < size) ldd_need(module, ldd_memory(strdup(segment + names[i])));
            if (header[4] && header[4] < size) module->run_path = ldd_memory(strdup(segment + header[4]));
            free(segment);
            return 1;
        }
        fseeko(file, start + (off_t)size, SEEK_SET);
    }
    return 0;
}

/* Read what the module at `module->path` loads. Returns whether it is a
 * program or library that loads others, or a library that needs none. */
static int ldd_read(struct ldd_module *module) {
    FILE *file = fopen(module->path, "rb");
    char magic[8];
    int dynamic = 0;
    if (!file) return 0;
    if (fread(magic, 1, 8, file) == 8 && !memcmp(magic, "\0asm\1\0\0\0", 8)) {
        for (int section, first = 1; (section = getc(file)) != EOF; first = 0) {
            unsigned long long size = ldd_leb(file);
            off_t end = ftello(file) + (off_t)size;
            if (section == 11) {
                dynamic = ldd_read_program(file, module);
                break;
            }
            if (section == 0 && first) {
                char *name = ldd_text(file, ldd_leb(file));
                int library = name && streq(name, "dylink.0");
                free(name);
                if (library) {
                    ldd_read_library(file, end, module);
                    dynamic = 1;
                    break;
                }
            }
            fseeko(file, end, SEEK_SET);
        }
    }
    fclose(file);
    return dynamic;
}

/* The directory that holds `path`. */
static char *ldd_directory(const char *path) {
    const char *slash = strrchr(path, '/');
    if (!slash) return ldd_memory(strdup("."));
    return ldd_memory(strndup(path, slash == path ? 1 : slash - path));
}

/* The library `name` in one of the directories in `list`, or null. */
static char *ldd_search(const char *list, const char *holder, const char *name) {
    while (list && *(list += strspn(list, ":\n"))) {
        size_t length = strcspn(list, ":\n");
        char *path = NULL;
        size_t size = 0;
        FILE *out = ldd_memory(open_memstream(&path, &size));
        for (size_t i = 0; i < length;) {
            size_t token = !strncmp(list + i, "$ORIGIN", 7) ? 7 : !strncmp(list + i, "${ORIGIN}", 9) ? 9 : 0;
            if (holder && token) {
                char *origin = ldd_directory(holder);
                fputs(origin, out);
                free(origin);
                i += token;
            } else {
                fputc(list[i++], out);
            }
        }
        fprintf(out, "/%s", name);
        fclose(out);
        if (access(path, R_OK) == 0) return path;
        free(path);
        list += length;
    }
    return NULL;
}

static char *ldd_find(const char *name, const struct ldd_module *by, const struct ldd_module *program) {
    if (strchr(name, '/')) return access(name, R_OK) == 0 ? ldd_memory(strdup(name)) : NULL;
    char *path = NULL;
    if (by) {
        char *beside = ldd_directory(by->path);
        path = ldd_search(beside, NULL, name);
        free(beside);
    }
    if (!path) path = ldd_search(getenv("LD_LIBRARY_PATH"), NULL, name);
    for (; !path && by; by = by->by) path = ldd_search(by->run_path, by->path, name);
    if (!path) path = ldd_search(program->run_path, program->path, name);
    return path ? path : ldd_search(LDD_SYSTEM_PATH, NULL, name);
}

static int ldd_file(const char *path) {
    struct ldd_module *program = ldd_memory(calloc(1, sizeof *program)), *last = program;
    int rc = 0;
    program->path = ldd_memory(strdup(path));
    if (!ldd_read(program)) {
        fputs("\tnot a dynamic executable\n", stderr);
        return 1;
    }
    if (!program->needed_count) puts("\tstatically linked");
    for (struct ldd_module *by = program; by; by = by->next) {
        for (size_t i = 0; i < by->needed_count; i++) {
            struct ldd_module *known = program->next;
            while (known && !streq(known->name, by->needed[i])) known = known->next;
            if (known) continue;
            struct ldd_module *library = ldd_memory(calloc(1, sizeof *library));
            library->name = by->needed[i];
            library->by = by == program ? NULL : by;
            library->path = ldd_find(library->name, library->by, program);
            last = last->next = library;
            printf("\t%s => %s\n", library->name, library->path ? library->path : "not found");
            if (library->path) ldd_read(library);
            else rc = 1;
        }
    }
    return rc;
}

static int util_ldd(int argc, char **argv) {
    int rc = 0;
    if (argc < 2 || argv[1][0] == '-') {
        fputs("usage: ldd file...\n", stderr);
        return 1;
    }
    for (int i = 1; i < argc; i++) {
        if (argc > 2) printf("%s:\n", argv[i]);
        if (access(argv[i], R_OK) != 0) {
            fprintf(stderr, "ldd: %s: %s\n", argv[i], strerror(errno));
            rc = 1;
        } else {
            fflush(stdout);
            rc |= ldd_file(argv[i]);
        }
    }
    return rc;
}
