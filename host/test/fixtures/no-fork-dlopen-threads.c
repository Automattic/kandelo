/* A threaded main program without fork calls a plugin across threads.
 * Each pthread Worker has its own function table, so the call works only
 * if the Worker reconciles its table with the modules another thread
 * mapped. Modes:
 *   late:  the main thread loads the plugin, then a new thread calls it;
 *   early: a thread already running when the main thread loads it calls it;
 *   peer:  a thread loads the plugin and the main thread calls it.
 * Prints "<mode> value 42" or "<mode> refused: <dlerror>". */
#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t ready = PTHREAD_COND_INITIALIZER;
static const char *path;
static void *plugin;
static int (*value)(int);
static int started, loaded, result;

static int load(void)
{
    plugin = dlopen(path, RTLD_NOW);
    if (plugin) value = (int (*)(int))dlsym(plugin, "plugin_value");
    return plugin && value ? 0 : -1;
}

static void *call_late(void *unused)
{
    (void)unused;
    result = value(20);
    return NULL;
}

static void *call_early(void *unused)
{
    (void)unused;
    pthread_mutex_lock(&lock);
    started = 1;
    pthread_cond_broadcast(&ready);
    while (!loaded) pthread_cond_wait(&ready, &lock);
    pthread_mutex_unlock(&lock);
    if (value) result = value(20);
    return NULL;
}

static void *load_peer(void *unused)
{
    (void)unused;
    load();
    return NULL;
}

int main(int argc, char **argv)
{
    if (argc != 3) return 1;
    const char *mode = argv[1];
    path = argv[2];
    pthread_t thread;
    if (!strcmp(mode, "late")) {
        if (load() == 0 && (pthread_create(&thread, NULL, call_late, NULL) || pthread_join(thread, NULL)))
            return 3;
    } else if (!strcmp(mode, "early")) {
        if (pthread_create(&thread, NULL, call_early, NULL)) return 3;
        pthread_mutex_lock(&lock);
        while (!started) pthread_cond_wait(&ready, &lock);
        pthread_mutex_unlock(&lock);
        load();
        pthread_mutex_lock(&lock);
        loaded = 1;
        pthread_cond_broadcast(&ready);
        pthread_mutex_unlock(&lock);
        if (pthread_join(thread, NULL)) return 3;
    } else if (!strcmp(mode, "peer")) {
        if (pthread_create(&thread, NULL, load_peer, NULL) || pthread_join(thread, NULL)) return 3;
        if (value) result = value(20);
    } else {
        return 1;
    }
    if (!value) {
        printf("%s refused: %s\n", mode, dlerror());
        return 0;
    }
    printf("%s value %d\n", mode, result);
    return dlclose(plugin) ? 2 : 0;
}
