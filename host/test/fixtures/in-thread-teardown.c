/*
 * Sleep for ever in calls that run in the calling Worker, so that a host can
 * end the program while every thread is asleep in one:
 *
 *   sleep    the only thread, in nanosleep
 *   threads  the main thread in pthread_join, one thread each in nanosleep,
 *            poll, epoll_wait, select, a pipe read, an eventfd read, a
 *            condition wait and a Unix socket receive
 *
 * It prints "asleep" just before the last thread sleeps.
 */
#include <pthread.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

static int pipes[4][2], event, epoll, sockets[2];
static pthread_mutex_t mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t never = PTHREAD_COND_INITIALIZER;

static void sleep_for_ever(void) {
  struct timespec hour = { 3600, 0 };
  for (;;) nanosleep(&hour, NULL);
}

static void *wait_for_ever(void *argument) {
  char byte;
  uint64_t count;
  struct epoll_event ready;
  fd_set set;
  struct pollfd one = { pipes[0][0], POLLIN, 0 };
  for (;;) switch ((int)(intptr_t)argument) {
    case 0: sleep_for_ever(); break;
    case 1: poll(&one, 1, -1); break;
    case 2: epoll_wait(epoll, &ready, 1, -1); break;
    case 3: FD_ZERO(&set); FD_SET(pipes[2][0], &set); select(pipes[2][0] + 1, &set, NULL, NULL, NULL); break;
    case 4: read(pipes[3][0], &byte, 1); break;
    case 5: read(event, &count, sizeof count); break;
    case 6: pthread_mutex_lock(&mutex); pthread_cond_wait(&never, &mutex); pthread_mutex_unlock(&mutex); break;
    default: recv(sockets[0], &byte, 1, 0); break;
  }
  return NULL;
}

int main(int argc, char **argv) {
  if (argc == 2 && strcmp(argv[1], "threads") == 0) {
    pthread_t threads[8];
    for (int i = 0; i < 4; i++) if (pipe(pipes[i]) != 0) return 1;
    if ((event = eventfd(0, 0)) < 0 || (epoll = epoll_create1(0)) < 0) return 2;
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, sockets) != 0) return 3;
    struct epoll_event watch = { .events = EPOLLIN };
    if (epoll_ctl(epoll, EPOLL_CTL_ADD, pipes[1][0], &watch) != 0) return 4;
    for (intptr_t i = 0; i < 8; i++)
      if (pthread_create(&threads[i], NULL, wait_for_ever, (void *)i) != 0) return 5;
    usleep(100000);
    if (write(1, "asleep\n", 7) != 7) return 6;
    pthread_join(threads[0], NULL);
    return 7;
  }
  if (write(1, "asleep\n", 7) != 7) return 6;
  sleep_for_ever();
}
