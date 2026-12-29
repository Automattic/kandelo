/* Uses parts of libc that host.c does not contain. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <link.h>
#include <locale.h>
#include <regex.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#ifdef FORKS
#include <pty.h>
#include <sys/wait.h>
#include <unistd.h>
#include <wordexp.h>
/* Runs a child with fork(), one with vfork(), and one on a terminal with
 * forkpty(). */
static int check_forks(void)
{
    void *volatile kept[] = {(void *)daemon, (void *)wordexp, (void *)_Fork};
    if (!kept[0] || !kept[1] || !kept[2]) return 1;
    int status, terminal;
    pid_t child = fork();
    if (!child) {
        void *volatile memory = malloc(1);
        free(memory);
        _exit(memory ? 4 : 1);
    }
    if (child < 0 || waitpid(child, &status, 0) != child || WEXITSTATUS(status) != 4) return 4;
    child = vfork();
    if (!child) _exit(5);
    if (child < 0 || waitpid(child, &status, 0) != child || WEXITSTATUS(status) != 5) return 2;
    child = forkpty(&terminal, 0, 0, 0);
    if (!child) _exit(isatty(0) ? 6 : 7);
    if (child < 0 || waitpid(child, &status, 0) != child || WEXITSTATUS(status) != 6) return 3;
    return close(terminal);
}
#endif
#ifdef THREADS
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdint.h>
#include <sys/mman.h>
#include <unistd.h>
static pthread_key_t key;
static long destroyed;
static void destroy(void *value) { destroyed = (long)value; }
static void *thread(void *argument)
{
    pthread_setspecific(key, (void *)7);
    return (void *)strlen(argument);
}

/* A detached thread gives back its own stack when it ends. Until then nothing
 * else can be mapped there. */
static _Atomic uintptr_t detached_stack;
static void *detached(void *argument)
{
    char here;
    atomic_store(&detached_stack, (uintptr_t)&here);
    return argument;
}
static int check_detached(void)
{
    pthread_t created;
    if (pthread_create(&created, 0, detached, 0) || pthread_detach(created)) return 1;
    uintptr_t stack, page = sysconf(_SC_PAGESIZE);
    while (!(stack = atomic_load(&detached_stack))) sched_yield();
    void *wanted = (void *)(stack & -page), *got;
    while ((got = mmap(wanted, page, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0)) != wanted) {
        if (got == MAP_FAILED || munmap(got, page)) return 2;
        sched_yield();
    }
    return munmap(got, page);
}
#endif

static int compare(const void *a, const void *b) { return *(const int *)a - *(const int *)b; }
static int count(struct dl_phdr_info *info, size_t size, void *data) { return ++*(int *)data, 0; }

/* dladdr() tells this library, the program and neither of them apart. */
int library_table[4] = {1, 2, 3, 4};
static int library_private[4] = {5, 6, 7, 8};
int run(void);
static int check_dladdr(void *program)
{
    static int zero[1024];
    Dl_info info;
    if (!dladdr((void *)run, &info) || strncmp(info.dli_fname, "/usr/lib/library", 16) ||
        !info.dli_sname || strcmp(info.dli_sname, "run") || info.dli_saddr != (void *)run) return 1;
    void *again = dlopen(info.dli_fname, RTLD_NOW | RTLD_NOLOAD);
    if (!again || dlsym(again, "run") != (void *)run || dlclose(again)) return 2;
    if (!dladdr((void *)check_dladdr, &info) || strncmp(info.dli_fname, "/usr/lib/library", 16) ||
        info.dli_sname || info.dli_saddr) return 3;
    if (!dladdr(library_table + 2, &info) || strncmp(info.dli_fname, "/usr/lib/library", 16) ||
        strcmp(info.dli_sname, "library_table") || info.dli_saddr != library_table) return 4;
    if (!dladdr(library_private, &info) || strncmp(info.dli_fname, "/usr/lib/library", 16)) return 5;
    if (!dladdr(zero + 1023, &info) || strncmp(info.dli_fname, "/usr/lib/library", 16)) return 6;
    if (!dladdr(dlsym(program, "getenv"), &info) || strncmp(info.dli_fname, "/usr/bin/host", 13) ||
        strcmp(info.dli_sname, "getenv")) return 7;
    if (!dladdr(dlsym(program, "environ"), &info) || strncmp(info.dli_fname, "/usr/bin/host", 13)) return 8;
    void *heap = malloc(1);
    int none = !dladdr(heap, &info) && !dladdr(&heap, &info) && !dladdr(0, &info);
    free(heap);
    return none ? 0 : 9;
}

static void at_exit(void) { puts("atexit"); }

int run(void)
{
    /* The loader is the program's, which itself never calls dlclose(). */
    void *program = dlopen(0, RTLD_NOW);
    if (!program || !dlsym(program, "getenv")) return 5;
    int wrong = check_dladdr(program);
    if (wrong) return 100 + wrong;
    if (dlclose(program)) return 5;
    if (dlopen("/nonexistent.so", RTLD_NOW) || !dlerror()) return 6;
    int objects = 0;
    if (dl_iterate_phdr(count, &objects) || !objects) return 8;

    int numbers[] = {3, 1, 2};
    qsort(numbers, 3, sizeof *numbers, compare);
    char *text;
    if (asprintf(&text, "%d%d%d %.2Lf %s", numbers[0], numbers[1], numbers[2], 1.25L,
                 strerror(ENOENT)) < 0) return 1;
    puts(text);
    free(text);

    time_t zero = 0;
    struct tm tm;
    char date[32];
    strftime(date, sizeof date, "%Y-%m-%d", gmtime_r(&zero, &tm));
    regex_t pattern;
    if (regcomp(&pattern, "^a+b$", REG_EXTENDED | REG_NOSUB)) return 2;
    int matches = !regexec(&pattern, "aab", 0, 0, 0) && regexec(&pattern, "aac", 0, 0, 0);
    regfree(&pattern);
    printf("%s %d %s %g\n", date, matches, setlocale(LC_ALL, 0), strtod("2.5", 0));

    FILE *file = tmpfile();
    char line[16] = "";
    if (!file || fputs("file", file) < 0 || fseek(file, 0, SEEK_SET) || !fgets(line, sizeof line, file))
        return 3;
    fclose(file);
    puts(line);
#ifdef FORKS
    fflush(stdout);
    int failed = check_forks();
    if (failed) return 200 + failed;
    puts("forked");
#endif
#ifdef THREADS
    pthread_t created;
    void *result;
    if (pthread_key_create(&key, destroy) || pthread_create(&created, 0, thread, "five!") ||
        pthread_join(created, &result)) return 4;
    printf("thread %ld %ld\n", (long)result, destroyed);
    if (check_detached()) return 7;
#endif
    srand48(5);
    atexit(at_exit);
    setenv("SET_BY_LIBRARY", "yes", 1);
    printf("written at exit\n");
    open("/nonexistent", O_RDONLY);
    return 42;
}
