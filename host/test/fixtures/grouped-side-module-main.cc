// The main executable of host/node/test/grouped-side-modules.test.ts. It runs
// the same checks ordinary and grouped; the test compares the two
// transcripts line for line. argv[1] is the side module, argv[2] (when
// present) a side module the image installs without a grouped variant.
// With argv[3] "sample", the program instead pauses (one stdin byte) before
// and after each of two dlopens of argv[2] and after a fresh load of
// argv[1], so the test can read the memory group's accounting at each point.
#include <dlfcn.h>
#include <errno.h>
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

// dlsym of a thread-local symbol on a pthread names that thread's object,
// not the main thread's.
struct DlsymThread {
  const SideApi *api;
  void *handle;
  void *main_address;
  int named = 0;
};

void *dlsym_thread(void *argument) {
  auto *probe = static_cast<DlsymThread *>(argument);
  void *exported = dlsym(probe->handle, "side_tls_exported");
  probe->named = exported != nullptr && exported == probe->api->exported_tls_address() &&
                 exported != probe->main_address;
  return nullptr;
}

// Bytes the process has mapped, from /proc/self/maps; -1 if unreadable.
long mapped_bytes() {
  FILE *maps = fopen("/proc/self/maps", "r");
  if (!maps) return -1;
  long total = 0;
  unsigned long start, end;
  char line[512];
  while (fgets(line, sizeof line, maps)) {
    if (sscanf(line, "%lx-%lx", &start, &end) == 2) total += static_cast<long>(end - start);
  }
  fclose(maps);
  return total;
}

// A thread that starts before the module is loaded, then uses it. Its
// first use is a dlsym of a thread-local symbol, before any call into the
// module, so the loader must answer this thread's block for a module this
// thread has not yet called (review 9h M9).
struct LateThread {
  pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
  pthread_cond_t ready = PTHREAD_COND_INITIALIZER;
  const SideApi *api = nullptr;
  void *handle = nullptr;
  void *main_address = nullptr;
  int initial = 0;
  int after = 0;
  int named = 0;
};

void *late_thread(void *argument) {
  auto *late = static_cast<LateThread *>(argument);
  pthread_mutex_lock(&late->lock);
  while (!late->api) pthread_cond_wait(&late->ready, &late->lock);
  const SideApi *api = late->api;
  pthread_mutex_unlock(&late->lock);
  void *exported = dlsym(late->handle, "side_tls_exported");
  late->initial = api->tls_get();
  api->tls_set(300);
  late->after = api->tls_get();
  late->named = exported != nullptr && exported == api->exported_tls_address() &&
                exported != late->main_address;
  return nullptr;
}

// Whether `address` lies in a mapping of /proc/self/maps; -1 if unreadable.
int mapped(const void *address) {
  FILE *maps = fopen("/proc/self/maps", "r");
  if (!maps) return -1;
  unsigned long start, end, at = reinterpret_cast<unsigned long>(address);
  char line[512];
  int found = 0;
  while (fgets(line, sizeof line, maps)) {
    if (sscanf(line, "%lx-%lx", &start, &end) == 2 && start <= at && at < end) found = 1;
  }
  fclose(maps);
  return found;
}

// The size of the mapping that holds `address`, from /proc/self/maps; -1
// if unreadable or unmapped.
long mapping_size(const void *address) {
  FILE *maps = fopen("/proc/self/maps", "r");
  if (!maps) return -1;
  unsigned long start, end, at = reinterpret_cast<unsigned long>(address);
  char line[512];
  long size = -1;
  while (fgets(line, sizeof line, maps)) {
    if (sscanf(line, "%lx-%lx", &start, &end) == 2 && start <= at && at < end) {
      size = static_cast<long>(end - start);
    }
  }
  fclose(maps);
  return size;
}

// A thread with its own block of a module this thread will close.
struct HolderThread {
  pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
  pthread_cond_t changed = PTHREAD_COND_INITIALIZER;
  const SideApi *api = nullptr;
  int *block = nullptr;
  bool ready = false;
  bool closed = false;
  int after = -2;
};

void *holder_thread(void *argument) {
  auto *holder = static_cast<HolderThread *>(argument);
  int *block = holder->api->tls_address();
  pthread_mutex_lock(&holder->lock);
  holder->block = block;
  holder->ready = true;
  pthread_cond_broadcast(&holder->changed);
  while (!holder->closed) pthread_cond_wait(&holder->changed, &holder->lock);
  pthread_mutex_unlock(&holder->lock);
  // A loader call brings this thread's view up to the dlclose, which
  // unmaps its block; then the block's page is checked before the thread
  // exits (exit would unmap it too).
  dlsym(RTLD_DEFAULT, "side_api");
  holder->after = mapped(block);
  return nullptr;
}

// A thread that sets its own value and forks: the child keeps it, and the
// forking thread's block is the child's own. A dlsym of a thread-local
// symbol names it, and the child's dlclose unmaps it.
struct ForkThread {
  const SideApi *api;
  void *handle;
  int status = -1;
};

void *fork_thread(void *argument) {
  auto *forking = static_cast<ForkThread *>(argument);
  forking->api->tls_set(500);
  fflush(stdout);
  pid_t child = fork();
  if (child == 0) {
    int value = forking->api->tls_get();
    int *block = forking->api->tls_address();
    void *exported = dlsym(forking->handle, "side_tls_exported");
    int named = exported != nullptr && exported == forking->api->exported_tls_address();
    int before = mapped(block);
    int closed = dlclose(forking->handle);
    int after = mapped(block);
    printf("tls-fork child=%d dlsym=%d dlclose=%d mapped=%d->%d\n", value, named, closed, before, after);
    // `named` is reported, and checked by
    // dlsym_of_a_thread_local_symbol_names_the_calling_threads_object.
    _exit(value == 500 && named && closed == 0 && before == 1 && after == 0 ? 0 : 1);
  }
  // A failed fork reports its errno: waitpid(-1) would leave status 0.
  if (child < 0) {
    forking->status = 1000 + errno;
    return nullptr;
  }
  int status = 0;
  if (waitpid(child, &status, 0) != child) {
    forking->status = 2000 + errno;
    return nullptr;
  }
  forking->status = WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
  return nullptr;
}

// A pthread loads the module and uses it; the thread then exits.
struct LoaderThread {
  const char *path;
  void *handle = nullptr;
  const SideApi *api = nullptr;
  int count = 0;
  int initial = 0;
  int after = 0;
  int callback = 0;
};

void *loader_thread(void *argument) {
  auto *loader = static_cast<LoaderThread *>(argument);
  loader->api = open_side(loader->path, &loader->handle);
  if (!loader->api) return nullptr;
  loader->count = loader->api->count();
  loader->initial = loader->api->tls_get();
  loader->api->tls_set(41);
  loader->after = loader->api->tls_get();
  loader->callback = loader->api->call_back(twice, 5);
  return nullptr;
}

// argv[3] "thread-load": the module is first loaded by a pthread, which
// calls it and exits; then the main thread and a second pthread call it,
// and the main thread closes it.
int thread_load(const char *path) {
  LoaderThread loader;
  loader.path = path;
  pthread_t loader_id;
  if (pthread_create(&loader_id, nullptr, loader_thread, &loader) != 0) return 7;
  if (pthread_join(loader_id, nullptr) != 0) return 7;
  if (!loader.api) return 3;
  printf("thread-load loader count=%d tls=%d->%d callback=%d\n", loader.count, loader.initial,
         loader.after, loader.callback);
  const SideApi *api = loader.api;
  Shape *circle = api->make_circle(2);
  printf("thread-load main count=%d tls=%d callback=%d circle=%d/%s\n", api->count(), api->tls_get(),
         api->call_back(twice, 6), circle->area(), circle->label());
  delete circle;
  api->tls_set(43);
  ThreadResult second = {api, 42, 0, 0};
  pthread_t second_id;
  if (pthread_create(&second_id, nullptr, tls_thread, &second) != 0) return 7;
  if (pthread_join(second_id, nullptr) != 0) return 7;
  printf("thread-load second tls=%d->%d count=%d main=%d\n", second.initial, second.after, api->count(),
         api->tls_get());
  printf("thread-load dlclose %d\n", dlclose(loader.handle));
  printf("grouped-side-module PASS\n");
  return 0;
}
}  // namespace

int main(int argc, char **argv) {
  if (argc < 2) return 2;
  setvbuf(stdout, nullptr, _IONBF, 0);
  void *handle = nullptr;
  if (argc > 3 && strcmp(argv[3], "thread-load") == 0) return thread_load(argv[1]);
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
    // A grouped refusal of another library (argv[4]) first. The process's
    // first loader operation, whichever it is, creates the dlopen archive
    // header (host/src/dylink-fork-archive.ts ensureHeader: 104 bytes, one
    // mapping kept for the process's life and reused after), and libc's
    // first failure writes its static dlerror buffer. Without this warm-up
    // the first refusal measured below kept that one page.
    printf("sample start\n");
    if (read(0, &byte, 1) != 1) return 5;
    if (argc > 4 && dlopen(argv[4], RTLD_NOW)) return 5;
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

  // dlsym of a thread-local symbol names the calling thread's object.
  void *main_exported = dlsym(handle, "side_tls_exported");
  DlsymThread probe = {api, handle, main_exported};
  pthread_t probe_id;
  pthread_create(&probe_id, nullptr, dlsym_thread, &probe);
  pthread_join(probe_id, nullptr);
  printf("tls-dlsym main=%d thread=%d\n",
         main_exported != nullptr && main_exported == api->exported_tls_address(), probe.named);

  // Thread exit unmaps the thread's block: threads that come and go leave
  // the process's mappings as they were.
  long before_threads = mapped_bytes();
  for (int i = 0; i < 4; i++) {
    ThreadResult result = {api, 50 + i, 0, 0};
    pthread_t thread;
    pthread_create(&thread, nullptr, tls_thread, &result);
    pthread_join(thread, nullptr);
  }
  printf("tls-exit leaked=%ld\n", mapped_bytes() - before_threads);

  // A thread forks after setting its own value; the child sees that value,
  // and this thread's stays its own.
  ForkThread forking = {api, handle};
  pthread_t forker;
  pthread_create(&forker, nullptr, fork_thread, &forking);
  pthread_join(forker, nullptr);
  printf("tls-fork status=%d main=%d\n", forking.status, api->tls_get());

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

  // dlclose, then a fresh load starts from the initial image again. A
  // thread that started before the load uses the module with a block of
  // its own, initialized from the image.
  printf("dlclose %d\n", dlclose(handle));
  LateThread late;
  pthread_t late_id;
  pthread_create(&late_id, nullptr, late_thread, &late);
  api = open_side(argv[1], &handle);
  if (!api) return 4;
  printf("reopen count=%d tls=%d\n", api->count(), api->tls_get());
  api->tls_set(21);
  pthread_mutex_lock(&late.lock);
  late.handle = handle;
  late.main_address = dlsym(handle, "side_tls_exported");
  late.api = api;
  pthread_cond_signal(&late.ready);
  pthread_mutex_unlock(&late.lock);
  pthread_join(late_id, nullptr);
  printf("tls-late main=%d t=%d->%d dlsym=%d\n", api->tls_get(), late.initial, late.after, late.named);

  // dlclose unmaps a block another thread holds: that thread's view
  // drops the module, and its block with it.
  HolderThread holder;
  holder.api = api;
  pthread_t holder_id;
  pthread_create(&holder_id, nullptr, holder_thread, &holder);
  pthread_mutex_lock(&holder.lock);
  while (!holder.ready) pthread_cond_wait(&holder.changed, &holder.lock);
  pthread_mutex_unlock(&holder.lock);
  int before = mapped(holder.block);
  long block_bytes = mapping_size(holder.block);
  int own = holder.block != api->tls_address();
  int closed = dlclose(handle);
  pthread_mutex_lock(&holder.lock);
  holder.closed = true;
  pthread_cond_broadcast(&holder.changed);
  pthread_mutex_unlock(&holder.lock);
  pthread_join(holder_id, nullptr);
  printf("tls-dlclose own=%d dlclose=%d mapped=%d->%d\n", own, closed, before, holder.after);
  // What a thread's own block costs: the mapping that holds it (one Wasm
  // page for this module's few bytes of TLS).
  printf("tls-block bytes=%ld\n", block_bytes);

  if (argc > 2) {
    void *missing = dlopen(argv[2], RTLD_NOW);
    printf("no-variant %s\n", missing ? "loaded" : dlerror());
  }
  printf("grouped-side-module PASS\n");
  return 0;
}
