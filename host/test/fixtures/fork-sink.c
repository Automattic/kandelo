// Fork sinks (docs/plans/2026-10-02-fork-sinks.md). spawn(), spawn_leaf()
// and vspawn() fork and their children always leave through _exit, so no
// child ever returns to their callers: the instrumenter makes them
// boundaries, and run_one() and main() above them stay uninstrumented. The
// parent resumes the sink's frame and the frames below it and the sink
// returns the pid normally; a child starts at the sink's frame. One child
// forks again through spawn_leaf(), so a sink-rooted child is itself the
// parent of a sink. Children only compute and _exit; the parent checks
// their statuses, which depend on the sinks' restored locals.
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

static volatile int seed = 7;

static pid_t __attribute__((noinline)) spawn_leaf(void) {
    int local = seed - 2;
    pid_t pid = fork();
    if (pid == 0) _exit(local);
    return pid;
}

static pid_t __attribute__((noinline)) spawn(int code) {
    int local = code;
    pid_t pid = fork();
    if (pid == 0) {
        if (code == 2) {
            pid_t grandchild = spawn_leaf();
            int status = -1;
            if (grandchild < 0 || waitpid(grandchild, &status, 0) != grandchild
                || !WIFEXITED(status)) {
                _exit(1);
            }
            local += WEXITSTATUS(status);
        }
        _exit(local * 3 + seed);
    }
    return pid;
}

static pid_t __attribute__((noinline)) vspawn(int code) {
    int local = code + 50;
    pid_t pid = vfork();
    if (pid == 0) _exit(local);
    return pid;
}

static int __attribute__((noinline)) run_one(int code, int use_vfork) {
    int above = code + 100;
    pid_t pid = use_vfork ? vspawn(code) : spawn(code);
    if (pid < 0) return -1;
    int status = -1;
    if (waitpid(pid, &status, 0) != pid) return -2;
    if (!WIFEXITED(status)) return -3;
    return WEXITSTATUS(status) + above;
}

int main(void) {
    printf("PRE_FORK\n");
    fflush(stdout);
    int failed = 0;
    for (int code = 1; code <= 3; code++) {
        // Code 2's child adds its grandchild's status, seed - 2.
        int expected = (code + (code == 2 ? seed - 2 : 0)) * 3 + seed + code + 100;
        int got = run_one(code, 0);
        printf("SINK %d: %d\n", code, got);
        if (got != expected) failed = 1;
    }
    int got = run_one(4, 1);
    printf("VFORK_SINK: %d\n", got);
    if (got != 4 + 50 + 4 + 100) failed = 1;
    printf(failed ? "FAIL\n" : "PASS\n");
    return failed;
}
