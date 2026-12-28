/* Named on its link line: libsilent, libthree and libone. The program calls
 * only libsilent, which calls libone without recording that it needs it. */
#include <dlfcn.h>
#include <stdio.h>

int silent_value(void);

static int loaded(const char *name)
{
    void *library = dlopen(name, RTLD_NOW | RTLD_NOLOAD);
    if (library) dlclose(library);
    return library != 0;
}

int main(void)
{
    printf("silent=%d one=%d three=%d\n", silent_value(), loaded("libone.so.1"), loaded("libthree.so.1"));
    return 0;
}
