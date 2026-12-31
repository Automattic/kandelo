/* WHY C: these are the calls a C program makes, through musl's threads.
 *
 * Threads that wait in the kernel while another one forks. Their results come
 * after the fork, into pages that were the parent's alone when the calls
 * began: only the parent may see them. */
#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { PAGE = 65536, WAITS = 5, ROUNDS = 3 };
#define CHECK(e) do { if (!(e)) { fprintf(stderr, "FAIL line=%d errno=%d: %s\n", __LINE__, errno, #e); _exit(1); } } while (0)

struct wait { int fds[2]; unsigned char *at; int set; pid_t child; };

static void *in_read(void *argument) {
    struct wait *wait = argument;
    CHECK(read(wait->fds[0], wait->at, 5) == 5 && memcmp(wait->at, "hello", 5) == 0);
    return NULL;
}
static void *in_epoll(void *argument) {
    struct wait *wait = argument;
    struct epoll_event *event = (struct epoll_event *)wait->at;
    CHECK(epoll_wait(wait->set, event, 1, -1) == 1 && event->data.u64 == 77);
    return NULL;
}
static void *in_poll(void *argument) {
    struct wait *wait = argument;
    struct pollfd *polled = (struct pollfd *)wait->at;
    CHECK(poll(polled, 1, -1) == 1 && polled->revents == POLLIN);
    return NULL;
}
static void *in_sigwait(void *argument) {
    struct wait *wait = argument;
    sigset_t one;
    siginfo_t *info = (siginfo_t *)wait->at;
    sigemptyset(&one);
    sigaddset(&one, SIGUSR1);
    CHECK(sigwaitinfo(&one, info) == SIGUSR1 && info->si_signo == SIGUSR1);
    return NULL;
}
static void *in_wait(void *argument) {
    struct wait *wait = argument;
    int *status = (int *)wait->at;
    CHECK(waitpid(wait->child, status, 0) == wait->child && WIFEXITED(*status) && WEXITSTATUS(*status) == 9);
    return NULL;
}

static void one_round(unsigned char *at) {
    static void *(*const kinds[WAITS])(void *) = { in_read, in_epoll, in_poll, in_sigwait, in_wait };
    struct wait waits[WAITS];
    pthread_t threads[WAITS];
    unsigned char seen[WAITS][64];
    int go[2], hold[2];
    CHECK(pipe(go) == 0 && pipe(hold) == 0);
    memset(at, 'P', WAITS * PAGE);
    for (int i = 0; i < WAITS; i++) {
        waits[i].at = at + i * PAGE;
        CHECK(pipe(waits[i].fds) == 0);
    }
    struct epoll_event event = { .events = EPOLLIN, .data.u64 = 77 };
    CHECK((waits[1].set = epoll_create1(0)) >= 0 && epoll_ctl(waits[1].set, EPOLL_CTL_ADD, waits[1].fds[0], &event) == 0);
    *(struct pollfd *)waits[2].at = (struct pollfd){ .fd = waits[2].fds[0], .events = POLLIN };
    CHECK((waits[4].child = fork()) >= 0);
    if (waits[4].child == 0) { char byte; CHECK(read(hold[0], &byte, 1) == 1); _exit(9); }
    for (int i = 0; i < WAITS; i++) CHECK((errno = pthread_create(&threads[i], NULL, kinds[i], &waits[i])) == 0);
    /* Not a wait for a fact: the test holds whether or not they all wait by
     * now, and is worth more if they do. */
    nanosleep(&(struct timespec){ 0, 30 * 1000 * 1000 }, NULL);
    for (int i = 0; i < WAITS; i++) memcpy(seen[i], waits[i].at, 64);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        char byte;
        CHECK(read(go[0], &byte, 1) == 1);
        for (int i = 0; i < WAITS; i++) CHECK(memcmp(waits[i].at, seen[i], 64) == 0);
        _exit(8);
    }
    CHECK(write(waits[0].fds[1], "hello", 5) == 5);
    CHECK(write(waits[1].fds[1], "x", 1) == 1 && write(waits[2].fds[1], "x", 1) == 1);
    CHECK(kill(getpid(), SIGUSR1) == 0);
    CHECK(write(hold[1], "x", 1) == 1);
    for (int i = 0; i < WAITS; i++) CHECK((errno = pthread_join(threads[i], NULL)) == 0);
    CHECK(write(go[1], "x", 1) == 1);
    int status;
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 8);
    for (int i = 0; i < WAITS; i++) CHECK(close(waits[i].fds[0]) == 0 && close(waits[i].fds[1]) == 0);
    CHECK(close(waits[1].set) == 0 && close(go[0]) == 0 && close(go[1]) == 0 && close(hold[0]) == 0 && close(hold[1]) == 0);
}

int main(void) {
    sigset_t one;
    sigemptyset(&one);
    sigaddset(&one, SIGUSR1);
    CHECK(sigprocmask(SIG_BLOCK, &one, NULL) == 0);
    unsigned char *at = mmap(NULL, WAITS * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(at != MAP_FAILED);
    for (int round = 0; round < ROUNDS; round++) one_round(at);
    printf("grouped-sdk-fork-during-calls PASS %d\n", ROUNDS);
    return 0;
}
