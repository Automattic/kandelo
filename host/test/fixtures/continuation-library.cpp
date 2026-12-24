// A side module for continuation-through-library.cpp. Each function calls back
// into the program with something of its own that must be
// there afterwards. Built twice, so that one module can call the other.
//
// WHY C++: see local-continuation-references.cpp.
#include "abi_constants.h"
#include "continuation-library.h"
#include <setjmp.h>

namespace std {
[[noreturn]] void terminate() noexcept { __builtin_trap(); }
}

typedef int (*__funcref step_ref)(int);

// This module's data and its thread's jump buffer.
static int cleaned;
static _Thread_local jmp_buf target;

__attribute__((noinline)) static int add7(int x) { return x + 7; }
static step_fn volatile chosen = add7;

struct Steps {
  step_fn step;
  int value;
  ~Steps() { cleaned += step(value); }
};

__attribute__((noinline)) static void leave(step_fn step, int value) {
  Steps held{step, value};
  longjmp(target, held.value + 1);
}

extern "C" {

int library_each(step_fn step, int n) {
  volatile int kept = n * 1000;
  int sum = 0;
  for (int i = 1; i <= 3; i++) sum += step(i);
  return sum + kept;
}

int library_each_by_name(int n) {
  volatile int kept = n * 1000;
  int sum = 0;
  for (int i = 1; i <= 3; i++) sum += program_step(i);
  return sum + kept;
}

// Calls kandelo_continuation_suspend itself, which returns to unwind.
int library_suspend(suspend_fn suspend, int n) {
  volatile int kept = n;
  suspend();
  return kept + 1;
}

int library_through(each_fn inner, step_fn step, int n) {
  volatile int kept = n;
  return inner(step, n) + kept;
}

int library_reference(step_fn step) {
  step_ref add = (step_ref)chosen;
  int stepped = step(4);
  return add(stepped);
}

// The destructor steps from a catch that holds the exception it interrupts.
int library_unwind(step_fn step, int value) {
  int jumped = setjmp(target);
  if (jumped == 0) leave(step, value);
  int result = jumped * 100 + cleaned;
  cleaned = 0;
  return result;
}

// No function or call of the program has this type.
long long library_wide(wide_fn step) {
  volatile double kept = 0.5;
  return step(kept, 1LL << 40, 2.0f) + 1;
}

__attribute__((export_name("__abi_version")))
unsigned __abi_version(void) { return WASM_POSIX_ABI_VERSION; }
}
