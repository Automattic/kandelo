/* A program that can dlopen but never forks. For each library named on the
 * command line it prints either the library's plugin_value(20) or the
 * dlerror() text of the refused load. */
#include <dlfcn.h>
#include <errno.h>
#include <stdio.h>
#include <string.h>

typedef int (*value_fn)(int);

int main(int argc, char **argv) {
    for (int i = 1; i < argc; i++) {
        void *lib = dlopen(argv[i], RTLD_NOW);
        if (!lib) {
            printf("%s refused: %s\n", argv[i], dlerror());
            continue;
        }
        value_fn value = (value_fn)dlsym(lib, "plugin_value");
        int result = value ? value(20) : -2;
        printf("%s value %d", argv[i], result);
        if (result == -1) printf(" (%s)", strerror(errno));
        puts("");
        if (dlclose(lib) != 0) return 2;
    }
    return 0;
}
