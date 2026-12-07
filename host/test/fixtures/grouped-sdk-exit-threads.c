#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

/* exit() from the main thread while sibling pthreads are parked in channel
 * syscalls, issuing syscalls in a loop, or leaving through pthread_exit.
 * Process exit wakes each parked sibling with the exit-retirement marker,
 * which it follows into kernel_exit, while the group stop for the same exit
 * lands concurrently. Every sibling must unwind as part of that exit; none
 * may report a Worker failure. Several forked children repeat the race, then
 * the root process exits the same way. */
#define CHECK(e) do { if (!(e)) { fprintf(stderr, "FAIL line=%d errno=%d: %s\n", __LINE__, errno, #e); _exit(1); } } while (0)
#define CHILDREN 6

static int pipefd[2];
static pthread_barrier_t started;
static pthread_mutex_t mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t never = PTHREAD_COND_INITIALIZER;

static void *park_read(void *argument) {
  (void)argument;
  pthread_barrier_wait(&started);
  char byte;
  read(pipefd[0], &byte, 1);
  return NULL;
}

static void *park_poll(void *argument) {
  (void)argument;
  pthread_barrier_wait(&started);
  struct pollfd fd = { .fd = pipefd[0], .events = POLLIN };
  poll(&fd, 1, -1);
  return NULL;
}

static void *park_sleep(void *argument) {
  (void)argument;
  pthread_barrier_wait(&started);
  struct timespec delay = { .tv_sec = 600 };
  nanosleep(&delay, NULL);
  return NULL;
}

static void *park_cond(void *argument) {
  (void)argument;
  pthread_mutex_lock(&mutex);
  pthread_barrier_wait(&started);
  for (;;) pthread_cond_wait(&never, &mutex);
  return NULL;
}

static void *syscall_loop(void *argument) {
  (void)argument;
  pthread_barrier_wait(&started);
  for (;;) syscall(SYS_getppid);
  return NULL;
}

static void *leave(void *argument) {
  (void)argument;
  pthread_barrier_wait(&started);
  pthread_exit(NULL);
}

static void exit_with_threads(int status) {
  void *(*const bodies[])(void *) = {
    park_read, park_read, park_poll, park_sleep, park_cond, syscall_loop, syscall_loop, leave,
  };
  const unsigned count = sizeof bodies / sizeof bodies[0];
  CHECK(pthread_barrier_init(&started, NULL, count + 1) == 0);
  for (unsigned i = 0; i < count; i++) {
    /* Joinable, never joined: process exit ends them. */
    pthread_t thread;
    CHECK(pthread_create(&thread, NULL, bodies[i], NULL) == 0);
  }
  pthread_barrier_wait(&started);
  /* Let the parking threads reach their blocking syscalls. */
  struct timespec settle = { .tv_nsec = 20 * 1000 * 1000 };
  nanosleep(&settle, NULL);
  fflush(stdout);
  exit(status);
}

int main(void) {
  CHECK(pipe(pipefd) == 0);
  for (int i = 0; i < CHILDREN; i++) {
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) exit_with_threads(30 + i);
    int status = 0;
    CHECK(waitpid(child, &status, 0) == child);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 30 + i);
  }
  puts("grouped-sdk-exit-threads PASS");
  exit_with_threads(0);
}
