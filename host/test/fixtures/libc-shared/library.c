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
#ifdef THREADS
#include <pthread.h>
static pthread_key_t key;
static long destroyed;
static void destroy(void *value) { destroyed = (long)value; }
static void *thread(void *argument)
{
    pthread_setspecific(key, (void *)7);
    return (void *)strlen(argument);
}
#endif

static int compare(const void *a, const void *b) { return *(const int *)a - *(const int *)b; }
static int count(struct dl_phdr_info *info, size_t size, void *data) { return ++*(int *)data, 0; }
static void at_exit(void) { puts("atexit"); }

int run(void)
{
    /* The loader is the program's, which itself never calls dlclose(). */
    void *program = dlopen(0, RTLD_NOW);
    if (!program || !dlsym(program, "getenv") || dlclose(program)) return 5;
    if (dlopen("/nonexistent.so", RTLD_NOW) || !dlerror()) return 6;
    Dl_info info;
    int objects = 0;
    if (!dladdr((void *)run, &info) || strncmp(info.dli_fname, "/usr/bin/host", 13)) return 7;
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
#ifdef THREADS
    pthread_t created;
    void *result;
    if (pthread_key_create(&key, destroy) || pthread_create(&created, 0, thread, "five!") ||
        pthread_join(created, &result)) return 4;
    printf("thread %ld %ld\n", (long)result, destroyed);
#endif
    atexit(at_exit);
    setenv("SET_BY_LIBRARY", "yes", 1);
    printf("written at exit\n");
    open("/nonexistent", O_RDONLY);
    return 42;
}
