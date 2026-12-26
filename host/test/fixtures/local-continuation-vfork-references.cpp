// vfork() while a continuation holds an exception, and from a vfork child that
// resumes one. The child borrows this process's memory, but wasm references
// belong to the instance that holds them.
//
// WHY C++: as in local-continuation-references.cpp, a destructor suspends
// while longjmp's exception unwinds through it.
extern "C" {
#include "continuation.h"
}
#include <errno.h>
#include <setjmp.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>

namespace std {
[[noreturn]] void terminate() noexcept { abort(); }
}

static jmp_buf target;
static int cleaned;
static int result;

static void require(bool condition) {
  if (!condition) abort();
}

struct Suspends {
  int value;
  ~Suspends() {
    kandelo_continuation_suspend();
    cleaned += value;
  }
};

__attribute__((noinline)) static void leave(int value) {
  Suspends held{value};
  longjmp(target, held.value + 1);
}

__attribute__((noinline)) static int unwind_through_a_suspend(int value) {
  int jumped = setjmp(target);
  if (jumped == 0) leave(value);
  return jumped;
}

// Suspends holding an exception, then nothing, then another exception.
static void body(void *) {
  result = unwind_through_a_suspend(30) * 100;
  kandelo_continuation_suspend();
  result += unwind_through_a_suspend(40);
}

// The status of a vfork child that enters `continuation` `times` times.
__attribute__((noinline)) static int in_vfork_child(
    struct kandelo_continuation *continuation, int times) {
  pid_t child = vfork();
  if (child == 0) {
    for (int i = 0; i < times; i++)
      if (kandelo_continuation_enter(continuation) != 1) _exit(1);
    _exit(0);
  }
  int status;
  require(child > 0 && waitpid(child, &status, 0) == child);
  return status;
}

int main() {
  alignas(16) static char stack[65536];
  struct kandelo_continuation *continuation =
      kandelo_continuation_create(stack, stack + sizeof stack, body, 0);
  require(kandelo_continuation_enter(continuation) == 1 && cleaned == 0);

  // The child starts, although the continuation holds an exception.
  require(in_vfork_child(continuation, 0) == 0);
  // It has the exception too, and suspends again holding none.
  require(in_vfork_child(continuation, 1) == 0);
  require(cleaned == 30 && result == 3100);
  require(kandelo_continuation_enter(continuation) == 1);
  require(kandelo_continuation_enter(continuation) == 0);
  printf("cleaned %d result %d\n", cleaned, result);
  fflush(stdout);
  require(kandelo_continuation_destroy(continuation) == 0);

  // An exception the child suspends with could not reach this process. The
  // child ends, and the continuation with it.
  continuation = kandelo_continuation_create(stack, stack + sizeof stack, body, 0);
  require(kandelo_continuation_enter(continuation) == 1);
  int status = in_vfork_child(continuation, 2);
  require(WIFSIGNALED(status) && WTERMSIG(status) == SIGABRT);
  require(kandelo_continuation_enter(continuation) == -1 && errno == EINVAL);
  require(kandelo_continuation_destroy(continuation) == 0);
  puts("refused");
  return 0;
}
