// The main executable of host/test/grouped-side-modules.test.ts. It runs
// the same checks ordinary and grouped; the test compares the two
// transcripts line for line. argv[1] is the side module, argv[2] (when
// present) a side module the image installs without a grouped variant.
// With argv[3] "sample", the program instead pauses (one stdin byte) before
// and after each of two dlopens of argv[2] and after a fresh load of
// argv[1], so the test can read the memory group's accounting at each point.
#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>
#include <stdexcept>
#include <typeinfo>
#include "grouped-side-module-api.h"

Shape::~Shape() = default;
const char *Shape::label() const { return "shape"; }
Rect::Rect(int width, int height) : width(width), height(height) {}
Rect::~Rect() = default;
int Rect::area() const { return width * height; }
MainError::MainError(int code) : std::runtime_error("main-error"), code(code) {}
MainError::~MainError() = default;

namespace {
struct Square : Shape {
  explicit Square(int side) : side(side) {}
  int area() const override { return side * side; }
  const char *label() const override { return "square"; }
  int side;
};

int twice(int value) { return 2 * value; }
void throw_main(int value) { throw MainError(value); }

const SideApi *open_side(const char *path, void **handle) {
  *handle = dlopen(path, RTLD_NOW);
  if (!*handle) {
    printf("dlopen-failed %s\n", dlerror());
    return nullptr;
  }
  auto entry = reinterpret_cast<const SideApi *(*)()>(dlsym(*handle, "side_api"));
  if (!entry) {
    printf("dlsym-failed %s\n", dlerror());
    return nullptr;
  }
  return entry();
}

struct ThreadResult {
  const SideApi *api;
  int set;
  int initial;
  int after;
};

void *tls_thread(void *argument) {
  auto *result = static_cast<ThreadResult *>(argument);
  result->initial = result->api->tls_get();
  result->api->tls_set(result->set);
  result->after = result->api->tls_get();
  return nullptr;
}
}  // namespace

int main(int argc, char **argv) {
  if (argc < 2) return 2;
  setvbuf(stdout, nullptr, _IONBF, 0);
  void *handle = nullptr;
  if (argc > 3 && strcmp(argv[3], "sample") == 0) {
    char byte;
    // Read the library as libc's dlopen does, so the first sample already
    // holds the pages that ordinary file read takes.
    {
      struct stat st;
      int fd = open(argv[2], O_RDONLY);
      if (fd < 0 || fstat(fd, &st) != 0) return 5;
      char *bytes = static_cast<char *>(malloc(st.st_size));
      if (!bytes || read(fd, bytes, st.st_size) != st.st_size) return 5;
      close(fd);
      free(bytes);
    }
    printf("sample before\n");
    if (read(0, &byte, 1) != 1) return 5;
    void *missing = dlopen(argv[2], RTLD_NOW);
    printf("sample refused %s\n", missing ? "loaded" : "refused");
    if (read(0, &byte, 1) != 1) return 5;
    void *again = dlopen(argv[2], RTLD_NOW);
    printf("sample refused-again %s\n", again ? "loaded" : "refused");
    if (read(0, &byte, 1) != 1) return 5;
    const SideApi *loaded = open_side(argv[1], &handle);
    printf("sample loaded %d\n", loaded ? loaded->count() : -1);
    if (read(0, &byte, 1) != 1) return 5;
    return loaded && !missing && !again ? 0 : 6;
  }
  const SideApi *api = open_side(argv[1], &handle);
  if (!api) return 3;

  // Virtual calls both ways, typeinfo across the boundary.
  Shape *circle = api->make_circle(2);
  Square square(3);
  printf("vtable circle=%d/%s square=%d/%s\n", circle->area(), circle->label(),
         api->area_of(&square), api->label_of(&square));
  printf("rtti side-circle=%d main-square=%d\n", api->is_circle(circle), api->is_circle(&square));
  // The other way: this executable casts side-module objects to its own
  // Rect, walking Box's and Circle's typeinfo, and compares typeid.
  Shape *box = api->make_box(4);
  const Rect *box_as_rect = dynamic_cast<const Rect *>(box);
  printf("rtti main-box-as-rect=%d/%s main-circle-as-rect=%d typeid-box=%d\n",
         box_as_rect ? box_as_rect->area() : -1, box->label(),
         dynamic_cast<const Rect *>(circle) != nullptr, typeid(*box) == *api->box_type());
  delete box;
  delete circle;

  // The side module calls the main executable through the shared table.
  printf("callback %d\n", api->call_back(twice, 20));

  // Exceptions: thrown in the side module, caught here; thrown here (in a
  // callback the side module calls), caught in the side module.
  try {
    api->throw_from_side(5);
    printf("side-throw not-thrown\n");
  } catch (const std::out_of_range &error) {
    printf("side-throw caught %s\n", error.what());
  }
  printf("main-throw caught-in-side %d\n", api->catch_from_main(throw_main, 31));

  // Thread-local storage in the side module: each thread starts from the
  // initial image and keeps its own value.
  api->tls_set(11);
  ThreadResult results[2] = {{api, 100, 0, 0}, {api, 200, 0, 0}};
  pthread_t threads[2];
  for (int i = 0; i < 2; i++) pthread_create(&threads[i], nullptr, tls_thread, &results[i]);
  for (int i = 0; i < 2; i++) pthread_join(threads[i], nullptr);
  printf("tls main=%d t0=%d->%d t1=%d->%d\n", api->tls_get(), results[0].initial, results[0].after,
         results[1].initial, results[1].after);

  // fork: the child calls into the side module the parent loaded.
  printf("count parent=%d\n", api->count());
  fflush(stdout);
  pid_t child = fork();
  if (child == 0) {
    int count = api->count();
    int value = api->call_back(twice, 4);
    Shape *child_circle = api->make_circle(1);
    int area = child_circle->area();
    delete child_circle;
    printf("child count=%d callback=%d area=%d\n", count, value, area);
    _exit(count == 2 && value == 9 && area == 3 ? 0 : 1);
  }
  int status = 0;
  waitpid(child, &status, 0);
  printf("child status=%d\n", WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status));
  printf("count after-fork=%d\n", api->count());

  // dlclose, then a fresh load starts from the initial image again.
  printf("dlclose %d\n", dlclose(handle));
  api = open_side(argv[1], &handle);
  if (!api) return 4;
  printf("reopen count=%d tls=%d\n", api->count(), api->tls_get());
  dlclose(handle);

  if (argc > 2) {
    void *missing = dlopen(argv[2], RTLD_NOW);
    printf("no-variant %s\n", missing ? "loaded" : dlerror());
  }
  printf("grouped-side-module PASS\n");
  return 0;
}
