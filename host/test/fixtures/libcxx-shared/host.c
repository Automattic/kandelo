/* A C program, which has no C++ runtime. It loads the libraries it is given and
 * calls run() of each. */
#include <dlfcn.h>
#include <stdio.h>

int main(int argc, char **argv)
{
    for (int i = 1; i < argc; ++i) {
        void *library = dlopen(argv[i], RTLD_NOW);
        if (!library) return fprintf(stderr, "%s\n", dlerror()), 1;
        int (*run)(void) = (int (*)(void))dlsym(library, "run");
        int result = run ? run() : 0;
        if (result != 42) return fprintf(stderr, "%s returned %d\n", argv[i], result), 1;
        fflush(stdout);
    }
    return 0;
}
