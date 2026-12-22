// vfork several frames deep. The child resumes from the parent's saved
// frames without consuming them and leaves through _exit with a value it
// reads from those frames' restored locals; the parent, parked until then,
// resumes the same frames afterwards and checks its own locals. POSIX leaves
// a vfork child's other actions undefined, so the child only reads.
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

static int __attribute__((noinline)) vfork_below(int depth, int *child_status) {
    int local = depth * 11;
    if (depth > 0) return vfork_below(depth - 1, child_status) + local;
    pid_t pid = vfork();
    if (pid == 0) _exit(local + 40);
    if (pid < 0) return -1000;
    int status = -1;
    if (waitpid(pid, &status, 0) != pid) return -2000;
    *child_status = status;
    return local;
}

int main(void) {
    printf("PRE_VFORK\n");
    fflush(stdout);
    int status = -1;
    // 11 * (1 + 2 + 3 + 4) = 110 from the frames above the vfork.
    int sum = vfork_below(4, &status);
    printf("PARENT: sum=%d\n", sum);
    if (sum != 110 || !WIFEXITED(status) || WEXITSTATUS(status) != 40) {
        printf("FAIL: sum=%d status=%d\n", sum, status);
        return 1;
    }
    printf("PASS\n");
    return 0;
}
