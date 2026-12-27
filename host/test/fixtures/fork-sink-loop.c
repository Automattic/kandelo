// A fork sink that forks in a loop, as a build tool's command loop does.
// repeat() is the sink: its children leave through _exit. The parent resumes
// each fork in generated code that runs the rest of repeat(), so the next
// fork is made from that code. The new code must replace it: were it called
// from it, one frame would stay on the engine's stack for each fork. The
// values kept across the fork make those frames large, so that they overflow
// the stack within these forks if they stay.
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

#define FORKS 1000
#define ROW(X, n) X(n##0) X(n##1) X(n##2) X(n##3) X(n##4) X(n##5) X(n##6) X(n##7)
#define VALUES(X) ROW(X, 0) ROW(X, 1) ROW(X, 2) ROW(X, 3) ROW(X, 4) ROW(X, 5) ROW(X, 6) ROW(X, 7) \
    ROW(X, 8) ROW(X, 9) ROW(X, 10) ROW(X, 11) ROW(X, 12) ROW(X, 13) ROW(X, 14) ROW(X, 15) \
    ROW(X, 16) ROW(X, 17) ROW(X, 18) ROW(X, 19) ROW(X, 20) ROW(X, 21) ROW(X, 22) ROW(X, 23) \
    ROW(X, 24) ROW(X, 25) ROW(X, 26) ROW(X, 27) ROW(X, 28) ROW(X, 29) ROW(X, 30) ROW(X, 31) \
    ROW(X, 32) ROW(X, 33) ROW(X, 34) ROW(X, 35) ROW(X, 36) ROW(X, 37) ROW(X, 38) ROW(X, 39)
#define DECLARE(n) double v##n = seed;
#define CHANGE(n) v##n = v##n * 0.5 + seed;
#define ADD(n) sum += v##n;

static volatile double seed = 1;

static double __attribute__((noinline)) repeat(void) {
    VALUES(DECLARE)
    for (int i = 0; i < FORKS; i++) {
        pid_t pid = fork();
        if (pid == 0) _exit(i & 63);
        int status = -1;
        if (pid < 0 || waitpid(pid, &status, 0) != pid || !WIFEXITED(status)
            || WEXITSTATUS(status) != (i & 63)) {
            return -1;
        }
        VALUES(CHANGE)
    }
    double sum = 0;
    VALUES(ADD)
    return sum;
}

int main(void) {
    printf("PRE_FORK\n");
    fflush(stdout);
    // Each value converges on 2.
    double sum = repeat();
    printf("SUM %.0f\n", sum);
    printf(sum == 640 ? "PASS\n" : "FAIL\n");
    return sum != 640;
}
