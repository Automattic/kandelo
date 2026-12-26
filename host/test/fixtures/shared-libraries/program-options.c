/* What link options ask of a library: --version-script, --as-needed and
 * -z nodelete, and what dlopen's RTLD_NOLOAD and RTLD_NODELETE do. */
#include <dlfcn.h>
#include <stdio.h>

int one_value(void);
int one_value_plus(int more);

static int loaded(const char *name)
{
    void *library = dlopen(name, RTLD_NOW | RTLD_NOLOAD);
    if (library) dlclose(library);
    return library != 0;
}

static int open_and_close(const char *name, const char *symbol, int flags)
{
    void *library = dlopen(name, RTLD_NOW | flags);
    if (!library) { printf("dlopen: %s\n", dlerror()); return -1; }
    int (*value)(void) = (int (*)(void))dlsym(library, symbol);
    int result = value ? value() : -1;
    if (dlsym(library, "helper")) result = -2;
    dlclose(library);
    return result;
}

int main(void)
{
    printf("linked: one=%d two=%d value=%d\n", loaded("libone.so.1"), loaded("libtwo.so.1"), one_value());
    /* probe.c, linked before this file, declares the function otherwise. */
    printf("beside a configure check: value=%d\n", one_value_plus(4));
    int value = open_and_close("libtwo.so.1", "two_value", 0);
    printf("nodelete library: value=%d stays=%d by path=%d\n", value, loaded("libtwo.so.1"),
           loaded("/usr/lib/libtwo.so.1"));
    value = open_and_close("libthree.so.1", "three_value", 0);
    printf("ordinary library: value=%d stays=%d\n", value, loaded("libthree.so.1"));
    value = open_and_close("libthree.so.1", "three_value", RTLD_NODELETE);
    printf("RTLD_NODELETE: value=%d stays=%d\n", value, loaded("libthree.so.1"));
    dlopen("libthree.so.1", RTLD_GLOBAL);
    printf("no mode: %s\n", dlerror());
    return 0;
}
