/* Forks deep in calls that cross source files, for sdk-lto.test.ts.
 *
 * main (here) -> walk (walk.c) -> a function pointer -> visit (visit.c) ->
 * fork. With link-time optimization the linker inlines some of these calls
 * across files, so the frames a fork child must rebuild are not the ones the
 * compiler saw. Each frame keeps values that the child checks on its way
 * back to main. walk.c and visit.c each define a file-local step(), and both
 * take its address: the linker has to rename them.
 */
#include <setjmp.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#include "sdk-lto.h"

#ifdef SDK_LTO_DLOPEN
/* walk.c and visit.c are a shared library, named by argv[1]. */
#include <dlfcn.h>
#define walk ((__typeof__(&walk))dlsym(library, "walk"))
#define walk_expected ((__typeof__(&walk_expected))dlsym(library, "walk_expected"))
#define visitor ((__typeof__(&visitor))dlsym(library, "visitor"))
#define leave ((__typeof__(&leave))dlsym(library, "leave"))
#endif

static jmp_buf env;

static int step(int value) { return value + 1000; }

int main(int argc, char **argv) {
    char name[32];
    snprintf(name, sizeof name, "main-%d", argc);
    int (*volatile own)(int) = step;

#ifdef SDK_LTO_DLOPEN
    void *library = dlopen(argv[1], RTLD_NOW);
    if (!library) {
        printf("FAIL %s\n", dlerror());
        return 1;
    }
#else
    (void)argv;
#endif

    int jumped = setjmp(env);
    if (jumped == 0) leave(env, argc + 6);
    if (jumped != argc + 6) {
        printf("FAIL longjmp returned %d\n", jumped);
        return 1;
    }

    int is_child = 0;
    int sum = walk(visitor(argc), 4, argc, &is_child);
    int expected = walk_expected(4, argc);
    int ok = sum == expected && own(argc) == argc + 1000;
    char again[32];
    snprintf(again, sizeof again, "main-%d", argc);
    ok = ok && strcmp(name, again) == 0;
    if (!ok) printf("FAIL %s: sum %d, expected %d\n", is_child ? "child" : "parent", sum, expected);
    fflush(stdout);
    if (is_child) _exit(ok ? 42 : 1);

    int status = 0;
    if (wait(&status) < 0 || !WIFEXITED(status) || WEXITSTATUS(status) != 42) {
        printf("FAIL child status %#x\n", status);
        return 1;
    }
    if (ok) printf("PASS sdk-lto\n");
    return ok ? 0 : 1;
}
