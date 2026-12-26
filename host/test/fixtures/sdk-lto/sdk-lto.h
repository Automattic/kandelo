/* What the source files of the sdk-lto.test.ts program share. */
#include <setjmp.h>

typedef int (*visit_fn)(int depth, int seed, int *is_child);

/* walk.c */
int walk(visit_fn visit, int depth, int seed, int *is_child);
int walk_expected(int depth, int seed);

/* visit.c */
visit_fn visitor(int seed);
_Noreturn void jump(jmp_buf env, int value);
void leave(jmp_buf env, int value);
