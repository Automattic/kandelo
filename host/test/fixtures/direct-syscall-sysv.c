/* WHY C: the probe shares a SysV segment the way C programs do.
 *
 * Two ordinary processes attach one segment and take turns over pipes. Each
 * has its own copy of the segment, which the kernel Worker makes agree at
 * every syscall boundary, so their pipe reads and writes must take the
 * channel. An in-thread read would return before the peer's stores arrive. */
#include <errno.h>
#include <stdio.h>
#include <sys/ipc.h>
#include <sys/shm.h>
#include <sys/wait.h>
#include <unistd.h>
#define ROUNDS 50
#define CHECK(e) do { if (!(e)) { fprintf(stderr, "FAIL %d errno=%d: %s\n", __LINE__, errno, #e); _exit(1); } } while (0)
int main(void) {
    int to[2], from[2];
    char byte = 0;
    CHECK(pipe(to) == 0 && pipe(from) == 0);
    int id = shmget(IPC_PRIVATE, 4096, IPC_CREAT | 0600);
    CHECK(id >= 0);
    volatile int *shared = shmat(id, NULL, 0);
    CHECK(shared != (void *)-1);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        CHECK(close(to[1]) == 0 && close(from[0]) == 0);
        for (int i = 1; i <= ROUNDS; i++) {
            CHECK(read(to[0], &byte, 1) == 1);
            CHECK(shared[0] == i);
            shared[1] = 1000 + i;
            CHECK(write(from[1], &byte, 1) == 1);
        }
        _exit(0);
    }
    CHECK(close(to[0]) == 0 && close(from[1]) == 0);
    for (int i = 1; i <= ROUNDS; i++) {
        shared[0] = i;
        CHECK(write(to[1], &byte, 1) == 1);
        CHECK(read(from[0], &byte, 1) == 1);
        CHECK(shared[1] == 1000 + i);
    }
    int status = 0;
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    CHECK(shmdt((void *)shared) == 0 && shmctl(id, IPC_RMID, NULL) == 0);
    /* Detached: back in-thread. */
    pid_t self = getpid();
    for (int i = 0; i < 100; i++) CHECK(getpid() == self);
    printf("ok\n");
    return 0;
}
