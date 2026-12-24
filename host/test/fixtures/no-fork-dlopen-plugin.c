/* A side module for no-fork-dlopen-main.c. Built with -DPLUGIN_FORKS it
 * imports fork, so a main program without the fork entry must refuse it. */
#include "abi_constants.h"

#ifdef PLUGIN_FORKS
extern int fork(void);
#endif

int plugin_value(int x) {
#ifdef PLUGIN_FORKS
    if (fork() < 0) return -1;
#endif
    return x + 22;
}

/* Runs `callback` below a frame of this library. */
int plugin_call(int (*callback)(int), int x) {
    volatile int kept = x;
    int result = callback(x);
    return result + kept;
}

__attribute__((export_name("__abi_version")))
unsigned __abi_version(void) { return WASM_POSIX_ABI_VERSION; }
