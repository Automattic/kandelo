// Continuations whose callers matter after a resume. On demand, only the
// function that suspended comes back at first; each caller follows when
// control returns to it, by a return or by an exception. Every scenario leaves
// callers saved while the functions they called run, suspend again, throw,
// fork or exit.
//
// WHY C++: destructors run while longjmp unwinds as a wasm exception. Without
// a C++ runtime, `terminate` is all it has to supply.
extern "C" {
#include "continuation.h"
}
#include <pthread.h>
#include <setjmp.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>

namespace std {
[[noreturn]] void terminate() noexcept { abort(); }
}

#define NOINLINE __attribute__((noinline))

static _Thread_local int suspends;
NOINLINE static void rest() {
  suspends++;
  kandelo_continuation_suspend();
}

// Results of every numeric type, and one returned through memory, each handed
// from a function that suspended to a caller that is still saved.
struct Large { long long parts[3]; };
static double level_double(int depth);
NOINLINE static int level_int(int depth) {
  if (depth == 0) {
    rest();
    rest();
    return 7;
  }
  return static_cast<int>(level_double(depth - 1)) + depth;
}
NOINLINE static long long level_long(int depth) {
  long long result = (1LL << 40) + level_int(depth);
  if (depth % 2) rest();
  return result;
}
NOINLINE static Large level_large(int depth) {
  Large result = {{level_long(depth), depth, -depth}};
  rest();
  return result;
}
NOINLINE static float level_float(int depth) {
  volatile Large large = level_large(depth);
  return static_cast<float>(large.parts[0] - (1LL << 40) + large.parts[1] + large.parts[2]);
}
NOINLINE static double level_double(int depth) {
  volatile double on_stack = depth * 0.5;
  double result = level_float(depth) + on_stack;
  return result - on_stack;
}

struct Result { long long value; int cleaned; int suspends; };

static void values(void *argument) {
  static_cast<Result *>(argument)->value = level_int(6);
}

// longjmp from a resumed function, past callers that are still saved, one of
// whose destructors suspends while the exception is held.
struct Job { Result result; jmp_buf target; };
struct Cleans {
  Job *job;
  bool suspends;
  ~Cleans() {
    if (suspends) rest();
    job->result.cleaned++;
  }
};
NOINLINE static int unwinds(Job *job, int depth) {
  if (depth == 0) {
    rest();
    longjmp(job->target, 5);
  }
  Cleans cleans{job, depth == 2};
  return unwinds(job, depth - 1) + depth;
}
NOINLINE static int catches(Job *job) {
  int jumped = setjmp(job->target);
  if (jumped == 0) return unwinds(job, 4);
  rest();
  return jumped * 100;
}
static void exceptions(void *argument) {
  Job *job = static_cast<Job *>(argument);
  // `catches` runs twice, so its functions are resumed by the same code twice.
  int first = catches(job);
  job->result.value = first + catches(job);
}

// A fork in a resumed function. Its callers are saved in both processes.
struct Fork { Result result; pid_t child; };
NOINLINE static int forks(Fork *job, int depth) {
  if (depth == 0) {
    rest();
    job->child = fork();
    if (job->child < 0) abort();
    rest();
    return job->child == 0 ? 1000 : 2000;
  }
  int result = forks(job, depth - 1) + depth;
  if (depth == 3) rest();
  return result;
}
static void forking(void *argument) {
  Fork *job = static_cast<Fork *>(argument);
  job->result.value = forks(job, 5);
}

// The process ends in a resumed function: no destructor of a saved caller is
// the program's to run.
struct Reports {
  ~Reports() { write(1, "destroyed\n", 10); }
};
NOINLINE static int exits(int depth) {
  if (depth == 0) {
    rest();
    _exit(9);
  }
  Reports reports;
  return exits(depth - 1) + depth;
}
static void exiting(void *) { exits(3); }

static int run(void (*entry)(void *), void *argument) {
  enum { SIZE = 128 * 1024 };
  char *stack = static_cast<char *>(aligned_alloc(16, SIZE));
  struct kandelo_continuation *continuation =
      kandelo_continuation_create(stack, stack + SIZE, entry, argument);
  if (!continuation) abort();
  int before = suspends, status;
  while ((status = kandelo_continuation_enter(continuation)) == 1) {}
  if (status != 0 || kandelo_continuation_destroy(continuation) != 0) abort();
  free(stack);
  return suspends - before;
}

static void *work(void *name) {
  Result value = {};
  int count = run(values, &value);
  Job job = {};
  int unwinding = run(exceptions, &job);
  printf("%s value %lld suspends %d, jumped %lld cleaned %d suspends %d\n",
         static_cast<const char *>(name), value.value, count, job.result.value,
         job.result.cleaned, unwinding);
  fflush(stdout);
  return nullptr;
}

int main() {
  char main_name[] = "main", thread_name[] = "thread";
  work(main_name);
  pthread_t thread;
  if (pthread_create(&thread, nullptr, work, thread_name) || pthread_join(thread, nullptr)) return 1;

  Fork job = {};
  int count = run(forking, &job);
  int status;
  if (job.child && (waitpid(job.child, &status, 0) != job.child || status != 0)) return 2;
  printf("%s value %lld suspends %d\n", job.child ? "parent" : "child", job.result.value, count);
  fflush(stdout);
  if (job.child == 0) _exit(0);

  pid_t child = fork();
  if (child == 0) {
    run(exiting, nullptr);
    _exit(1);
  }
  if (child < 0 || waitpid(child, &status, 0) != child) return 3;
  printf("exited %d\n", WIFEXITED(status) ? WEXITSTATUS(status) : -1);
  return 0;
}
