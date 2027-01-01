/* Forks below frames of a function so large that Kandelo generates the code
 * that resumes it apart from the frames around it, as an interpreter's loop
 * is. The same call is on the stack several times, between other frames, and
 * the child forks again from the code that resumed it. */
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>

/* Through memory, so that no optimizer meets one huge expression. */
static volatile unsigned mixed;
#define STEP mixed = mixed * 2654435761u + 12345;
#define STEPS_8 STEP STEP STEP STEP STEP STEP STEP STEP
#define STEPS_64 STEPS_8 STEPS_8 STEPS_8 STEPS_8 STEPS_8 STEPS_8 STEPS_8 STEPS_8
#define STEPS_1024 STEPS_64 STEPS_64 STEPS_64 STEPS_64 STEPS_64 STEPS_64 STEPS_64 STEPS_64 \
    STEPS_64 STEPS_64 STEPS_64 STEPS_64 STEPS_64 STEPS_64 STEPS_64 STEPS_64

static int forks;
static pid_t last;

static unsigned between(int depth, unsigned x);

__attribute__((noinline)) static unsigned large(int depth, unsigned x)
{
    for (int i = 0; i < 3; i++) {
        mixed = x;
        STEPS_1024
        x = mixed;
        if (i == 1)
            x += between(depth - 1, x);
        mixed = x;
        STEPS_1024
        x = mixed;
    }
    return x;
}

__attribute__((noinline)) static unsigned between(int depth, unsigned x)
{
    volatile unsigned kept = x;
    if (depth > 0)
        x = depth % 2 ? large(depth, x) : between(depth - 1, x + 1);
    else if (forks) {
        last = fork();
        if (last < 0)
            abort();
    }
    return x + kept;
}

int main(void)
{
    const unsigned expected = large(5, 7);
    forks = 1;
    const unsigned first = large(5, 7);
    const pid_t child = last;
    /* The child forks again, from the frames it resumed. */
    const unsigned second = child ? expected : large(5, 7);
    const pid_t grandchild = child ? 1 : last;
    if (first != expected || second != expected)
        return 1;
    if (!grandchild) {
        puts("GRANDCHILD: ok");
        fflush(stdout);
        _exit(0);
    }
    int status;
    if (wait(&status) != (child ? child : grandchild) || status != 0)
        return 2;
    puts(child ? "PARENT: ok" : "CHILD: ok");
    return 0;
}
