#include <dlfcn.h>
#include <pthread.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define CHECK(test) do { if (!(test)) { \
    static const char message[] = "FAIL: " #test "\n"; \
    write(STDERR_FILENO, message, sizeof(message) - 1); \
    exit(1); \
} } while (0)

static void *handle;
static int (*next_call)(void);

static void *load(void *path) {
    handle = dlopen(path, RTLD_NOW);
    if (!handle) {
        const char *error = dlerror();
        if (error) write(STDERR_FILENO, error, strlen(error));
        exit(2);
    }
    int (*read_tls)(void) = (int (*)(void))dlsym(handle, "read_tls");
    CHECK(read_tls && read_tls() == 7);
    next_call = (int (*)(void))dlsym(handle, "next_call");
    CHECK(next_call && next_call() == 41);
    CHECK(write(STDOUT_FILENO, "loader call\n", 12) == 12);
    return NULL;
}

static void *call(void *unused) {
    CHECK(next_call() == 43);
    return NULL;
}

int main(int argc, char **argv) {
    CHECK(argc == 2);
    pthread_t thread;
    CHECK(pthread_create(&thread, NULL, load, argv[1]) == 0);
    CHECK(pthread_join(thread, NULL) == 0);
    CHECK(next_call() == 42);
    CHECK(pthread_create(&thread, NULL, call, NULL) == 0);
    CHECK(pthread_join(thread, NULL) == 0);
    CHECK(dlclose(handle) == 0);
    CHECK(write(STDOUT_FILENO, "pthread dlopen PASS\n", 20) == 20);
    return 0;
}
