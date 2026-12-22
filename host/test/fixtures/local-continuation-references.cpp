// A continuation suspends while its frames hold engine references: a funcref
// in a local, and the exception that a destructor's unwinding interrupts. The
// continuation is resumed in the parent and in a child forked while it is
// suspended.
//
// WHY C++: longjmp unwinds as a wasm exception, and the destructor runs from a
// catch that rethrows it afterwards. Clang 23 crashes on the C equivalent,
// __attribute__((cleanup)) with -fwasm-exceptions. Without a C++
// runtime, `terminate` is all it has to supply.
extern "C" {
#include "continuation.h"
}
#include <setjmp.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
#ifdef WITHOUT_FORK
#include <pthread.h>
#else
#include <sys/wait.h>
#endif

namespace std {
[[noreturn]] void terminate() noexcept { abort(); }
}

typedef int (*add_t)(int);
typedef int (*__funcref add_ref)(int);

static jmp_buf target;
static int cleaned;
static int result;

__attribute__((noinline)) static int add7(int x) { return x + 7; }
__attribute__((noinline)) static int add9(int x) { return x + 9; }
static add_t volatile chosen;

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

// Apart from `body`: clang cannot compile a funcref call beside setjmp.
__attribute__((noinline)) static int unwind_through_a_suspend(int value) {
  int jumped = setjmp(target);
  if (jumped == 0) leave(value);
  return jumped;
}

static void body(void *) {
  add_ref add = (add_ref)chosen;
  kandelo_continuation_suspend();
  result = add(1);
  result += unwind_through_a_suspend(30) * 100;
  kandelo_continuation_suspend();
  result += add(0);
}

static void finish(struct kandelo_continuation *continuation, const char *who) {
  int steps = 1;
  while (kandelo_continuation_enter(continuation) == 1) steps++;
  printf("%s steps %d cleaned %d result %d\n", who, steps, cleaned, result);
  fflush(stdout);
}

#ifdef WITHOUT_FORK
static void *run(void *who) {
  alignas(16) static char stack[65536];
  cleaned = result = 0;
  chosen = getpid() > 0 ? add7 : add9;
  struct kandelo_continuation *continuation =
      kandelo_continuation_create(stack, stack + sizeof stack, body, 0);
  if (kandelo_continuation_enter(continuation) != 1) return who;
  chosen = add9;
  finish(continuation, static_cast<const char *>(who));
  return kandelo_continuation_destroy(continuation) == 0 ? 0 : who;
}

int main() {
  char main_name[] = "main", thread_name[] = "thread";
  if (run(main_name)) return 1;
  pthread_t thread;
  void *failed;
  if (pthread_create(&thread, 0, run, thread_name) != 0) return 2;
  if (pthread_join(thread, &failed) != 0 || failed) return 3;
  return 0;
}
#else
int main() {
  alignas(16) static char stack[65536];
  chosen = getpid() > 0 ? add7 : add9;
  struct kandelo_continuation *continuation =
      kandelo_continuation_create(stack, stack + sizeof stack, body, 0);
  if (kandelo_continuation_enter(continuation) != 1) return 1;
  chosen = add9;
  pid_t child = fork();
  if (child < 0) return 2;
  if (child == 0) {
    finish(continuation, "child");
    _exit(0);
  }
  int status;
  if (waitpid(child, &status, 0) != child || status != 0) {
    printf("child status %#x\n", static_cast<unsigned>(status));
    return 3;
  }
  finish(continuation, "parent");
  return 0;
}
#endif
