// Recursion that ends the engine's stack, with system calls on the way.
//
// Each case runs in a child, which must die with SIGSEGV like any program that
// runs out of stack. The computer must go on, so the parent reports each death
// and makes calls of its own between them.
//
// A child calls from its first level on, or from a level near the last one that
// a silent child reached. The second kind meets kernel code that has not run in
// its Worker yet, and for a thread also the attach of its kernel instance.
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <sys/random.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int kind, file, pipes[2], sockets[2], epoll, event;
static unsigned from;
static volatile unsigned *deepest;
static char buffer[4096];
static char control[256] __attribute__((aligned(16)));
static struct timespec moment;

static int pass_descriptor(void) {
  static struct msghdr m;
  static struct iovec v;
  int passed = -1;
  v.iov_base = buffer;
  v.iov_len = 10;
  memset(&m, 0, sizeof m);
  m.msg_iov = &v;
  m.msg_iovlen = 1;
  m.msg_control = control;
  m.msg_controllen = CMSG_SPACE(sizeof file);
  struct cmsghdr *c = CMSG_FIRSTHDR(&m);
  c->cmsg_level = SOL_SOCKET;
  c->cmsg_type = SCM_RIGHTS;
  c->cmsg_len = CMSG_LEN(sizeof file);
  memcpy(CMSG_DATA(c), &file, sizeof file);
  sendmsg(sockets[0], &m, 0);
  m.msg_controllen = sizeof control;
  int got = recvmsg(sockets[1], &m, 0);
  if ((c = CMSG_FIRSTHDR(&m))) {
    memcpy(&passed, CMSG_DATA(c), sizeof passed);
    close(passed);
  }
  return got;
}

static int locks(unsigned n) {
  static struct flock l;
  l.l_type = F_WRLCK;
  l.l_start = n % 97;
  l.l_len = 1;
  fcntl(file, F_SETLK, &l);
  l.l_type = F_UNLCK;
  return fcntl(file, F_SETLK, &l);
}

#define KINDS 21
__attribute__((noinline)) static unsigned call(unsigned n) {
  static struct pollfd p[3];
  static struct epoll_event e[4];
  static fd_set readable;
  static struct timeval now;
  int pair[2], fd;
  void *map;
  switch (kind) {
    case 0: return getppid();
    case 1: return pread(file, buffer, sizeof buffer, 0);
    case 2: return pwrite(file, buffer, sizeof buffer, 0);
    case 3:
      if ((fd = open("/tmp/a/b/../b/file", O_RDWR | O_CREAT, 0600)) >= 0) close(fd);
      return fd;
    case 4: write(pipes[1], buffer, 100); return read(pipes[0], buffer, 100);
    case 5:
      p[0].fd = pipes[0]; p[1].fd = sockets[0]; p[2].fd = event;
      p[0].events = p[1].events = p[2].events = POLLIN;
      return poll(p, 3, 0);
    case 6:
      FD_ZERO(&readable); FD_SET(pipes[0], &readable); FD_SET(sockets[0], &readable);
      return select(64, &readable, 0, 0, &now);
    case 7: return epoll_wait(epoll, e, 4, 0);
    case 8: send(sockets[0], buffer, 200, 0); return recv(sockets[1], buffer, 200, 0);
    case 9: return pass_descriptor();
    case 10:
      map = mmap(0, 65536, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
      return map == MAP_FAILED ? 0 : munmap(map, 65536);
    case 11: return locks(n);
    case 12: return clock_gettime(CLOCK_REALTIME, &moment);
    case 13: return getrandom(buffer, 64, 0);
    case 14: moment.tv_sec = 0; moment.tv_nsec = 1; return nanosleep(&moment, 0);
    case 15: return kill(getpid(), SIGUSR1);
    case 16: fd = dup(file); lseek(fd, 3, SEEK_SET); fcntl(fd, F_SETFD, FD_CLOEXEC); return close(fd);
    case 17: return access("/tmp/a/b/file", R_OK);
    case 18: e[0].events = EPOLLIN; epoll_ctl(epoll, EPOLL_CTL_ADD, pipes[0], e); return epoll_ctl(epoll, EPOLL_CTL_DEL, pipes[0], 0);
    case 19: if (pipe(pair) == 0) { close(pair[0]); close(pair[1]); } return 0;
    case 20: p[0].fd = pipes[0]; p[0].events = POLLIN; return poll(p, 1, n % 512 == 0);
  }
  return 0;
}

__attribute__((noinline)) static unsigned descend(unsigned n) {
  unsigned result = n >= from ? call(n) : 0;
  *deepest = n;
  return (descend(n + 1) * 7u) ^ result ^ n;
}

static void *thread(void *unused) {
  (void)unused;
  return (void *)(size_t)descend(0);
}

static void caught(int signal) { (void)signal; }

// Returns the last level the child reached.
static unsigned run(int which, unsigned level, int threaded) {
  fflush(stdout);
  pid_t child = fork();
  if (child == 0) {
    kind = which;
    from = level;
    signal(SIGUSR1, caught);
    file = open("/tmp/a/b/file", O_RDWR | O_CREAT, 0600);
    pipe(pipes);
    socketpair(AF_UNIX, SOCK_STREAM, 0, sockets);
    epoll = epoll_create1(0);
    event = eventfd(0, 0);
    if (!threaded) _exit(descend(0) & 1);
    pthread_t t;
    if (pthread_create(&t, 0, thread, 0)) _exit(90);
    pthread_join(t, 0);
    _exit(91);
  }
  int status = 0;
  if (child < 0 || waitpid(child, &status, 0) != child) {
    printf("no child: %d\n", errno);
    exit(1);
  }
  if (!WIFSIGNALED(status) || WTERMSIG(status) != SIGSEGV) {
    printf("call %d from level %u%s: status %x at level %u\n", which, level, threaded ? " in a thread" : "", status, *deepest);
    exit(1);
  }
  return *deepest;
}

int main(int argc, char **argv) {
  int first = argc > 1 ? atoi(argv[1]) : 0, last = argc > 2 ? atoi(argv[2]) : KINDS - 1;
  deepest = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  mkdir("/tmp", 0777);
  mkdir("/tmp/a", 0777);
  mkdir("/tmp/a/b", 0777);
  for (int threaded = 0; threaded < 2; threaded++) {
    unsigned levels = run(0, ~0u, threaded);
    if (levels < 100) { printf("only %u levels\n", levels); return 1; }
    for (int i = first; i <= last; i++) {
      // A thread differs only in how it gets its kernel instance.
      if (threaded && i % 6 != 0) continue;
      run(i, 0, threaded);
      for (unsigned part = 4; part <= 16; part *= 2) run(i, levels - levels / part, threaded);
    }
  }
  printf("ok\n");
  return 0;
}
