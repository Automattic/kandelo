/* Unloads a library that registered an atexit() handler, then loads it again
 * and exits with it loaded. */
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>

static void own(void) { puts("program's handler"); }

static void *load(void)
{
    void *library = dlopen("libleaving.so.1", RTLD_NOW);
    if (!library) exit((puts(dlerror()), 1));
    return library;
}

int main(void)
{
    atexit(own);
    void *library = load();
    ((void (*)(const char *))dlsym(library, "leaving_when"))("handler ran at dlclose");
    dlclose(library);
    puts("unloaded");
    load();
    return 0;
}
