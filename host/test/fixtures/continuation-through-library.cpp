// Guest-local continuations that suspend while functions of side modules are
// on their stacks (continuation-library.cpp). The modules are loaded after a
// pthread starts, so that thread resumes in its own instances of them.
//
// usage: continuation-through-library LIBRARY OTHER_LIBRARY [fork|vfork|close]
#include "continuation-library.h"

#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#ifdef FORKS
#include <sys/wait.h>
#endif

enum { STACK_SIZE = 64 * 1024 };

// Steps, counted from 1, that run in a call from the first module and in one
// from the second module through the first.
static const int DEPTHS[] = {2, 9};

#define LOAD(library, name) reinterpret_cast<decltype(&name)>(load(library, #name))

struct Library {
  void *handle;
  decltype(&library_each) each;
  decltype(&library_each_by_name) each_by_name;
  decltype(&library_suspend) suspend;
  decltype(&library_through) through;
  decltype(&library_reference) reference;
  decltype(&library_unwind) unwind;
  decltype(&library_wide) wide;
};

static Library first, second;
static _Thread_local int pauses;
static _Thread_local int child_after;

[[noreturn]] static void fail(const char *what) {
  printf("failed: %s\n", what);
  fflush(stdout);
  _exit(1);
}

#ifdef FORKS
static pid_t child = -1;

static void wait_for(pid_t pid) {
  int status;
  if (pid < 0 || waitpid(pid, &status, 0) != pid || status != 0) fail("child");
}

static int fork_step(int i) {
  if (++pauses == child_after) child = fork();
  kandelo_continuation_suspend();
  return i * 10;
}

static int vfork_step(int i) {
  if (++pauses == child_after) {
    pid_t pid = vfork();
    if (pid == 0) _exit(0);
    wait_for(pid);
  }
  kandelo_continuation_suspend();
  return i * 10;
}
#endif

extern "C" __attribute__((used, visibility("default"), noinline)) int program_step(int i) {
  pauses++;
  kandelo_continuation_suspend();
  return i * 10;
}

static step_fn volatile step = program_step;

__attribute__((noinline)) static long long wide_step(double a, long long b, float c) {
  pauses++;
  kandelo_continuation_suspend();
  return static_cast<long long>(a * 2) + (b >> 40) + static_cast<long long>(c);
}

static void body(void *result) {
  volatile int kept = 5;
  int total = first.each(step, 1);                      // 3 pauses, 1060
  total += first.each_by_name(2);                       // 3, 2060
  total += first.suspend(kandelo_continuation_suspend, 3);  // 1, 4
  total += first.through(second.each, step, 4);         // 3, 4064
  total += second.reference(step);                      // 1, 47
  total += second.unwind(step, 6);                      // 1, 760
  total += static_cast<int>(second.wide(wide_step));    // 1, 5
  *static_cast<int *>(result) = total + kept;           // 13, 8005
}

struct Fiber {
  struct kandelo_continuation *continuation;
  char *stack;
  int total = -1;
};

static void start(Fiber &fiber) {
  fiber.stack = static_cast<char *>(malloc(STACK_SIZE));
  fiber.continuation = kandelo_continuation_create(
      fiber.stack, fiber.stack + STACK_SIZE, body, &fiber.total);
  if (!fiber.continuation) fail("create");
}

static bool enter(Fiber &fiber) {
  int state = kandelo_continuation_enter(fiber.continuation);
  if (state < 0) fail("enter");
  return state == 1;
}

static void finish(const char *who, Fiber &fiber) {
  while (enter(fiber)) {}
  printf("%s pauses %d total %d\n", who, pauses, fiber.total);
  fflush(stdout);
  if (kandelo_continuation_destroy(fiber.continuation) != 0) fail("destroy");
  free(fiber.stack);
}

// Two continuations suspend at different depths of the same functions.
static void run_two(const char *who) {
  Fiber one, two;
  pauses = 0;
  start(one);
  start(two);
  enter(one);
  for (int i = 0; i < 5; i++)
    if (!enter(one) || !enter(two)) fail("finished early");
  finish(who, one);
  finish(who, two);
}

static void *load(void *library, const char *name) {
  void *symbol = dlsym(library, name);
  if (!symbol) fail(name);
  return symbol;
}

static Library open_library(const char *path) {
  void *handle = dlopen(path, RTLD_NOW);
  if (!handle) {
    printf("%s\n", dlerror());
    _exit(3);
  }
  return {handle,
          LOAD(handle, library_each),
          LOAD(handle, library_each_by_name),
          LOAD(handle, library_suspend),
          LOAD(handle, library_through),
          LOAD(handle, library_reference),
          LOAD(handle, library_unwind),
          LOAD(handle, library_wide)};
}

static pthread_barrier_t started, loaded;

static void *thread_main(void *) {
  pthread_barrier_wait(&started);
  pthread_barrier_wait(&loaded);
  run_two("thread");
  return nullptr;
}

int main(int argc, char **argv) {
  if (argc < 3) return 2;
  const char *mode = argc > 3 ? argv[3] : "";
  pthread_t thread;
  bool threaded = !*mode;
  if (threaded &&
      (pthread_barrier_init(&started, nullptr, 2) || pthread_barrier_init(&loaded, nullptr, 2) ||
       pthread_create(&thread, nullptr, thread_main, nullptr)))
    return 2;
  if (threaded) pthread_barrier_wait(&started);
  first = open_library(argv[1]);
  second = open_library(argv[2]);

  if (!strcmp(mode, "close")) {
    run_two("before");
    if (dlclose(first.handle) || dlclose(second.handle)) fail("dlclose");
    first = open_library(argv[1]);
    second = open_library(argv[2]);
    run_two("after");
    return 0;
  }
  if (!strcmp(mode, "closed")) {
    // Returns into a library that is gone: the host must stop this.
    Fiber fiber;
    start(fiber);
    enter(fiber);
    if (dlclose(first.handle)) fail("dlclose");
    printf("closed\n");
    fflush(stdout);
    enter(fiber);
    printf("resumed\n");
    return 0;
  }
#ifdef FORKS
  if (!strcmp(mode, "vfork")) {
    for (int at : DEPTHS) {
      Fiber fiber;
      pauses = 0;
      child_after = at;
      step = vfork_step;
      start(fiber);
      finish("vfork", fiber);
    }
    return 0;
  }
  if (!strcmp(mode, "fork")) {
    for (int at : DEPTHS) {
      // Inside the continuation, with both modules' functions on its stack.
      Fiber fiber;
      pauses = 0;
      child_after = at;
      child = -1;
      step = fork_step;
      start(fiber);
      while (child < 0) enter(fiber);
      if (child == 0) {
        finish("child", fiber);
        _exit(0);
      }
      wait_for(child);
      finish("parent", fiber);
      // While it is suspended there.
      step = program_step;
      pauses = 0;
      start(fiber);
      while (pauses < at) enter(fiber);
      child = fork();
      if (child == 0) {
        finish("child", fiber);
        _exit(0);
      }
      wait_for(child);
      finish("parent", fiber);
    }
    return 0;
  }
#endif
  run_two("main");
  pthread_barrier_wait(&loaded);
  if (pthread_join(thread, nullptr)) return 5;
  return 0;
}
