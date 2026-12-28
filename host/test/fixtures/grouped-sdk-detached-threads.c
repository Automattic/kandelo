#include <errno.h>
#include <pthread.h>
#include <semaphore.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

/* Detached threads give back their own stacks when they end. Meanwhile
 * another thread maps the same memory again: nothing may write to it once it
 * was given back. All stacks together need four times the memory there is. */
#define CHECK(e) do { if (!(e)) { fprintf(stderr, "FAIL line=%d errno=%d: %s\n", __LINE__, errno, #e); _exit(1); } } while (0)

enum { THREADS = 512, AT_ONCE = 8, STACK = 1024 * 1024 };

static sem_t room;
static atomic_int done;

static void *end(void *argument) {
  volatile unsigned char used[STACK / 2];
  for (size_t i = 0; i < sizeof used; i += 4096) used[i] = 1;
  sem_post(&room);
  return argument;
}

static void *map_again(void *argument) {
  static unsigned char expected[STACK];
  memset(expected, 0xa5, sizeof expected);
  while (!atomic_load(&done)) {
    unsigned char *memory = mmap(NULL, STACK, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(memory != MAP_FAILED);
    memset(memory, 0xa5, STACK);
    for (int i = 0; i < 20; i++) CHECK(memcmp(memory, expected, STACK) == 0);
    CHECK(munmap(memory, STACK) == 0);
  }
  return argument;
}

int main(void) {
  pthread_t mapper;
  CHECK(sem_init(&room, 0, AT_ONCE) == 0);
  CHECK(pthread_create(&mapper, NULL, map_again, NULL) == 0);
  pthread_attr_t detached;
  CHECK(pthread_attr_init(&detached) == 0);
  CHECK(pthread_attr_setstacksize(&detached, STACK) == 0);
  CHECK(pthread_attr_setdetachstate(&detached, PTHREAD_CREATE_DETACHED) == 0);
  for (int i = 0; i < THREADS; i++) {
    pthread_t thread;
    CHECK(sem_wait(&room) == 0);
    CHECK((errno = pthread_create(&thread, &detached, end, NULL)) == 0);
  }
  for (int i = 0; i < AT_ONCE; i++) CHECK(sem_wait(&room) == 0);
  atomic_store(&done, 1);
  CHECK(pthread_join(mapper, NULL) == 0);
  printf("grouped-sdk-detached-threads PASS %d\n", THREADS);
  return 0;
}
