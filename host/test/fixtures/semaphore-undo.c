/* What a process did to a semaphore with SEM_UNDO is taken back when it ends,
 * however it ends. exec keeps it, a fork child starts without it, and threads
 * share it. Run with the path of this program as its argument. */
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/sem.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(e) do { if (!(e)) { printf("FAIL line %d: %s (%s)\n", __LINE__, #e, strerror(errno)); exit(1); } } while (0)

/* A program has to say this itself. */
union semun {
    int val;
    struct semid_ds *buf;
    unsigned short *array;
};

static int set;

static int change(int by, int flags)
{
    struct sembuf operation = { 0, by, flags };
    return semop(set, &operation, 1);
}

static int value(void)
{
    return semctl(set, 0, GETVAL);
}

static void *take(void *unused)
{
    CHECK(change(-1, SEM_UNDO) == 0);
    return unused;
}

/* Wait until a child has taken the semaphore. */
static void until_taken(void)
{
    CHECK(change(0, 0) == 0);
}

int main(int argc, char **argv)
{
    CHECK(argc >= 2);
    if (argc == 3) { /* after exec */
        set = atoi(argv[2]);
        CHECK(value() == 0);
        return 7;
    }
    int status;
    union semun one = { .val = 1 };
    CHECK((set = semget(IPC_PRIVATE, 1, IPC_CREAT | 0600)) >= 0);

    CHECK(semctl(set, 0, SETVAL, one) == 0);
    pid_t child = fork();
    if (child == 0) {
        take(0);
        for (;;) pause();
    }
    until_taken();
    CHECK(kill(child, SIGKILL) == 0);
    /* This one waits, and hears of the end by itself. */
    CHECK(change(-1, 0) == 0);
    CHECK(waitpid(child, &status, 0) == child && WIFSIGNALED(status));
    puts("a killed process gave the semaphore back");

    CHECK(change(1, 0) == 0);
    if ((child = fork()) == 0) {
        take(0);
        /* Its own child has nothing to take back. */
        pid_t grandchild = fork();
        if (grandchild == 0) _exit(0);
        CHECK(waitpid(grandchild, &status, 0) == grandchild && status == 0 && value() == 0);
        char number[16];
        snprintf(number, sizeof number, "%d", set);
        execl(argv[1], argv[1], argv[1], number, (char *)0);
        _exit(1);
    }
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 7 && value() == 1);
    puts("fork left it, exec kept it, exit gave it back");

    if ((child = fork()) == 0) {
        pthread_t thread;
        CHECK(pthread_create(&thread, 0, take, 0) == 0 && pthread_join(thread, 0) == 0);
        CHECK(value() == 0);
        _exit(0);
    }
    CHECK(waitpid(child, &status, 0) == child && status == 0 && value() == 1);
    puts("the end of a thread did not, the end of its process did");

    CHECK(semctl(set, 0, IPC_RMID) == 0);
    puts("PASS");
    return 0;
}
