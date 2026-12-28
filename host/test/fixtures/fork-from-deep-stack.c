// Forks from the deepest stack that the engine has room for.
//
// The child rebuilds its parent's stack and goes on in it, so where the parent
// can make a system call, the child must be able to. Every try runs in a
// process of its own: one that goes too deep dies with SIGSEGV, as any that
// runs out of stack, also if that happens in a function of the host, or its
// fork fails for want of memory. Halving finds the last level where neither
// happens, to the frame. A child that needs a little more than its parent dies
// only there or just before.
//
// With an argument it forks once, from that many levels.
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>

enum { RETURNED = 7, CHILD_DIED = 8, NO_ROOM = 9 };

// Volatile, or the compiler makes this a loop without a stack.
__attribute__((noinline)) static int fork_below(int levels) {
  volatile int here[4] = { levels, 1, 2, 3 };
  if (levels) {
    int result = fork_below(levels - 1);
    return here[0] == levels ? result : -1;
  }
  pid_t child = fork();
  if (child == 0) return RETURNED;
  if (child < 0 && errno == ENOMEM) return NO_ROOM;
  int status;
  return child > 0 && waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == RETURNED ? 0 : -1;
}

// Whether the stack has room for so many levels.
static int fork_from(int levels) {
  pid_t child = fork();
  if (child == 0) {
    int result = fork_below(levels);
    _exit(result == RETURNED || result == NO_ROOM ? result : result ? CHILD_DIED : 0);
  }
  int status;
  if (child < 0 || waitpid(child, &status, 0) != child) exit(1);
  if (WIFSIGNALED(status) && WTERMSIG(status) == SIGSEGV) return 0;
  if (WIFEXITED(status) && WEXITSTATUS(status) == NO_ROOM) return 0;
  if (status != 0) {
    printf("status %x after a fork from %d levels\n", status, levels);
    exit(1);
  }
  return 1;
}

int main(int argc, char **argv) {
  int only = argc > 1 ? atoi(argv[1]) : 0, room = 100, none = 200;
  if (only) {
    if (!fork_from(only)) return 1;
  } else {
    while (fork_from(none)) none = 2 * (room = none);
    while (none - room > 1) {
      int level = (room + none) / 2;
      if (fork_from(level)) room = level;
      else none = level;
    }
    if (room < 300) return 1;
    // A child that finds a little less room than its parent did.
    for (int i = 1; i <= 12; i++) fork_from(room - i);
  }
  puts("ok");
  return 0;
}
