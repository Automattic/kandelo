#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

/* exit() from the main thread while a second one computes. That thread waits
 * for no call, so only the stop of the program ends it. */
#define CHECK(e) do { if (!(e)) { fprintf(stderr, "FAIL line=%d errno=%d: %s\n", __LINE__, errno, #e); _exit(1); } } while (0)

static atomic_uint rounds;

static void *compute(void *argument) {
  (void)argument;
  for (;;) atomic_fetch_add(&rounds, 1);
}

int main(void) {
  pthread_t thread;
  CHECK(pthread_create(&thread, NULL, compute, NULL) == 0);
  while (atomic_load(&rounds) == 0) sched_yield();
  puts("grouped-sdk-exit-busy-thread PASS");
  exit(0);
}
