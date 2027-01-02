/* Focused real guest libuv controls; no Node bootstrap or complete API claim. */
#include <uv.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <errno.h>
#include <fcntl.h>
#include <dirent.h>
#include <sys/stat.h>
#include <spawn.h>
#include <sys/wait.h>
#include <sys/resource.h>
#include <sys/sysinfo.h>

#define CHECK(condition) do { if (!(condition)) { \
  fprintf(stderr, "FAIL line=%d condition=%s\n", __LINE__, #condition); \
  exit(1); } } while (0)
static unsigned cases;
static void passed(const char* name) {
  printf("{\"case\":\"%s\",\"status\":\"pass\"}\n", name);
  cases++;
}
static uv_loop_t loop;
static uv_timer_t timer;
static unsigned fired, closed;
static uint64_t started;
static void close_cb(uv_handle_t* handle) {
  CHECK(uv_is_closing(handle));
  closed++;
}
static void timer_cb(uv_timer_t* handle) {
  CHECK(handle == &timer);
  CHECK(uv_hrtime() - started >= 20000000);
  fired++;
  uv_close((uv_handle_t*)handle, close_cb);
}
static void unexpected_timer(uv_timer_t* handle) {
  CHECK(!"unreferenced timer fired");
}
static void repeat_cb(uv_timer_t* handle) {
  CHECK(uv_timer_get_repeat(handle) == 2);
  fired++;
  if (fired == 3) {
    CHECK(uv_timer_stop(handle) == 0);
    CHECK(!uv_is_active((uv_handle_t*)handle));
    uv_close((uv_handle_t*)handle, close_cb);
  }
}
static void watchdog_cb(uv_timer_t* handle) {
  CHECK(!"async/threadpool watchdog expired");
}
static void start_watchdog(void) {
  CHECK(uv_timer_init(&loop, &timer) == 0);
  CHECK(uv_timer_start(&timer, watchdog_cb, 5000, 0) == 0);
}
static void finish_watchdog(void) {
  CHECK(uv_timer_stop(&timer) == 0);
  uv_close((uv_handle_t*)&timer, NULL);
}
static unsigned watch_events;
static void file_event_cb(uv_fs_event_t* handle, const char* filename,
                          int events, int status) {
  CHECK(status == 0 && filename != NULL && strcmp(filename, "entry") == 0);
  watch_events |= (unsigned)events;
  if ((watch_events & (UV_RENAME | UV_CHANGE)) == (UV_RENAME | UV_CHANGE)) {
    CHECK(uv_fs_event_stop(handle) == 0);
    CHECK(!uv_is_active((uv_handle_t*)handle));
    uv_close((uv_handle_t*)handle, close_cb);
    finish_watchdog();
  }
}

static unsigned open_descriptor_count(void) {
  DIR* dir = opendir("/proc/self/fd");
  struct dirent* entry;
  unsigned count = 0;
  CHECK(dir != NULL);
  while ((entry = readdir(dir)) != NULL) {
    if (strcmp(entry->d_name, ".") && strcmp(entry->d_name, "..")) count++;
  }
  CHECK(closedir(dir) == 0);
  return count;
}

static void check_filesystem_watch(void) {
  struct stat st;
  uv_fs_event_t watcher;
  char directory[] = "/tmp/libuv-watch-XXXXXX";
  char path[sizeof(directory) + sizeof("/entry")];
  const int present = stat("/dev/kandelo/fs-events", &st) == 0;
  const int probe_errno = errno;
  CHECK(uv_loop_init(&loop) == 0);
  if (present) {
    CHECK(S_ISCHR(st.st_mode));
    CHECK(mkdtemp(directory) != NULL);
    CHECK(snprintf(path, sizeof(path), "%s/entry", directory) < (int)sizeof(path));
    const unsigned before = open_descriptor_count();
    CHECK(uv_fs_event_init(&loop, &watcher) == 0);
    CHECK(uv_fs_event_start(&watcher, file_event_cb, directory, 0) == 0);
    CHECK(open_descriptor_count() == before + 1);
    start_watchdog();
    const int fd = open(path, O_CREAT | O_EXCL | O_WRONLY, 0600);
    CHECK(fd >= 0 && write(fd, "event", 5) == 5 && close(fd) == 0);
    closed = watch_events = 0;
    CHECK(uv_run(&loop, UV_RUN_DEFAULT) == 0 && closed == 1);
    CHECK(unlink(path) == 0 && rmdir(directory) == 0);
    CHECK(uv_run(&loop, UV_RUN_NOWAIT) == 0 && closed == 1);
    CHECK(open_descriptor_count() == before);
  } else {
    CHECK(probe_errno == ENOENT);
    CHECK(uv_fs_event_init(&loop, &watcher) == UV_ENOSYS);
  }
  CHECK(!uv_loop_alive(&loop) && uv_loop_close(&loop) == 0);
  printf("{\"case\":\"filesystem-watch-provider-contract\",\"status\":\"pass\","
         "\"provider\":\"%s\"}\n", present ? "present" : "absent");
  cases++;
}
static uv_prepare_t prepare;
static uv_check_t check_handle;
static uv_idle_t idle;
static unsigned prepared, checked;
static void prepare_cb(uv_prepare_t* handle) { prepared++; }
static void idle_cb(uv_idle_t* handle) { CHECK(handle == &idle); }
static void check_cb(uv_check_t* handle) {
  CHECK(prepared == 1);
  checked++;
  uv_close((uv_handle_t*)&prepare, NULL);
  uv_close((uv_handle_t*)&check_handle, NULL);
  uv_close((uv_handle_t*)&idle, NULL);
}
static uv_async_t async_handle;
static uv_thread_t main_thread, sender_thread;
static atomic_int ready, payload;
static void async_prepare_cb(uv_prepare_t* handle) {
  atomic_store_explicit(&ready, 1, memory_order_release);
  uv_close((uv_handle_t*)handle, NULL);
}
static void sender(void* ignored) {
  uv_thread_t self = uv_thread_self();
  CHECK(!uv_thread_equal(&self, &main_thread));
  while (!atomic_load_explicit(&ready, memory_order_acquire)) uv_sleep(1);
  uv_sleep(20);
  atomic_store_explicit(&payload, 42, memory_order_release);
  CHECK(uv_async_send(&async_handle) == 0);
}
static void async_cb(uv_async_t* handle) {
  uv_thread_t self = uv_thread_self();
  CHECK(uv_thread_equal(&self, &main_thread));
  CHECK(atomic_load_explicit(&payload, memory_order_acquire) == 42);
  fired++;
  uv_close((uv_handle_t*)handle, close_cb);
  finish_watchdog();
}
static uv_work_t work;
static void work_cb(uv_work_t* request) {
  uv_thread_t self = uv_thread_self();
  CHECK(request == &work);
  CHECK(!uv_thread_equal(&self, &main_thread));
  atomic_store_explicit(&payload, 91, memory_order_release);
}
static void after_work_cb(uv_work_t* request, int status) {
  uv_thread_t self = uv_thread_self();
  CHECK(request == &work && status == 0);
  CHECK(uv_thread_equal(&self, &main_thread));
  CHECK(atomic_load_explicit(&payload, memory_order_acquire) == 91);
  fired++;
  finish_watchdog();
}
static int pipe_fds[2];
static uv_poll_t poll_handle;
static void poll_close_cb(uv_handle_t* handle) {
  CHECK(close(pipe_fds[0]) == 0);
  CHECK(close(pipe_fds[1]) == 0);
  closed++;
}
static void poll_cb(uv_poll_t* handle, int status, int events) {
  char byte;
  CHECK(status == 0 && (events & UV_READABLE));
  CHECK(read(pipe_fds[0], &byte, 1) == 1 && byte == 'K');
  CHECK(uv_poll_stop(handle) == 0);
  fired++;
  uv_close((uv_handle_t*)handle, poll_close_cb);
}
static uv_fs_t fs_request;
static uv_file file;
static char fs_data[] = "real libuv guest filesystem";
static char fs_readback[sizeof(fs_data)];
static uv_buf_t fs_buffer;
static void fs_read_cb(uv_fs_t* request) {
  uv_thread_t self = uv_thread_self();
  CHECK(uv_thread_equal(&self, &main_thread));
  CHECK(request->result == sizeof(fs_data));
  CHECK(memcmp(fs_data, fs_readback, sizeof(fs_data)) == 0);
  uv_fs_req_cleanup(request);
  fired++;
  finish_watchdog();
}
static void fs_write_cb(uv_fs_t* request) {
  CHECK(request->result == sizeof(fs_data));
  uv_fs_req_cleanup(request);
  fs_buffer = uv_buf_init(fs_readback, sizeof(fs_readback));
  CHECK(uv_fs_read(&loop, &fs_request, file, &fs_buffer, 1, 0, fs_read_cb) == 0);
}
extern char** environ;
static const char executable_copy[] = "/tmp/libuv-exepath-image";
static void check_executable_path(void) {
  char expected[8192], actual[8192];
  ssize_t length = readlink("/proc/self/exe", expected, sizeof(expected));
  CHECK(length > 0 && (size_t)length < sizeof(expected));
  size_t size = sizeof(actual);
  CHECK(uv_exepath(actual, &size) == 0);
  CHECK(size == (size_t)length && actual[size] == '\0');
  CHECK(memcmp(actual, expected, size) == 0);
  passed("executable-path-canonical-procfs");

  size = sizeof(actual);
  actual[0] = '!';
  CHECK(uv_exepath(NULL, &size) == UV_EINVAL && size == sizeof(actual));
  CHECK(uv_exepath(actual, NULL) == UV_EINVAL && actual[0] == '!');
  size = 0;
  CHECK(uv_exepath(actual, &size) == UV_EINVAL && size == 0 && actual[0] == '!');
  passed("executable-path-invalid-buffers");

  memset(actual, '!', sizeof(actual));
  size = 1;
  CHECK(uv_exepath(actual, &size) == 0 && size == 0);
  CHECK(actual[0] == '\0' && actual[1] == '!');
  size = 8;
  CHECK(uv_exepath(actual, &size) == 0);
  CHECK(size == ((size_t)length < 7 ? (size_t)length : 7));
  CHECK(memcmp(actual, expected, size) == 0 && actual[size] == '\0');
  CHECK(actual[8] == '!');
  size = (size_t)length + 1;
  CHECK(uv_exepath(actual, &size) == 0 && size == (size_t)length);
  CHECK(memcmp(actual, expected, size) == 0 && actual[size] == '\0');
  passed("executable-path-bounds");

  // Execute the actual retained image through a real new VFS name, with an
  // unrelated argv[0]. The child must report the executable, not that argument.
  CHECK(mkdir("/tmp", 0777) == 0 || errno == EEXIST);
  int input = open("/proc/self/exe", O_RDONLY);
  CHECK(input >= 0);
  int output = open(executable_copy, O_CREAT|O_EXCL|O_WRONLY, 0700);
  CHECK(output >= 0);
  char bytes[4096];
  for (;;) {
    ssize_t count = read(input, bytes, sizeof(bytes));
    if (count < 0 && errno == EINTR) continue;
    CHECK(count >= 0);
    if (count == 0) break;
    for (ssize_t written = 0; written < count;) {
      ssize_t step = write(output, bytes + written, (size_t)(count - written));
      if (step < 0 && errno == EINTR) continue;
      CHECK(step > 0);written += step;
    }
  }
  CHECK(close(input) == 0 && close(output) == 0);
  char* child_argv[] = {"misleading-node-name", "--exepath-child", NULL};
  pid_t child;
  CHECK(posix_spawn(&child, executable_copy, NULL, NULL, child_argv, environ) == 0);
  int status;
  CHECK(waitpid(child, &status, 0) == child);
  CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
  CHECK(unlink(executable_copy) == 0);
  passed("executable-path-exec-identity");
}
int main(int argc, char** argv) {
  if (argc == 2 && strcmp(argv[1], "--exepath-child") == 0) {
    char path[8192];size_t size = sizeof(path);
    CHECK(strcmp(argv[0], "misleading-node-name") == 0);
    CHECK(uv_exepath(path, &size) == 0);
    CHECK(size == strlen(executable_copy) && strcmp(path, executable_copy) == 0);
    return 0;
  }
  CHECK(setvbuf(stdout, NULL, _IONBF, 0) == 0);
  // As Node does, give libuv the arguments before anything else uses them.
  argv = uv_setup_args(argc, argv);
  CHECK(UV_VERSION_MAJOR == 1 && UV_VERSION_MINOR == 52 && UV_VERSION_PATCH == 1);
  CHECK(uv_loop_size() == sizeof(uv_loop_t));
  CHECK(uv_handle_size(UV_TIMER) == sizeof(uv_timer_t));
  CHECK(uv_handle_size(UV_ASYNC) == sizeof(uv_async_t));
  CHECK(uv_req_size(UV_FS) == sizeof(uv_fs_t));
  main_thread = uv_thread_self();
  passed("public-layout");
  check_executable_path();

  CHECK(uv_loop_init(&loop) == 0);
  CHECK(uv_backend_fd(&loop) == -1); /* portable poll has no poller descriptor */
  CHECK(!uv_loop_alive(&loop));
  CHECK(uv_run(&loop, UV_RUN_DEFAULT) == 0);
  CHECK(uv_loop_close(&loop) == 0);
  passed("empty-loop");

  CHECK(uv_loop_init(&loop) == 0);
  fired = closed = 0;
  CHECK(uv_timer_init(&loop, &timer) == 0);
  CHECK(uv_has_ref((uv_handle_t*)&timer));
  started = uv_hrtime();
  CHECK(uv_timer_start(&timer, timer_cb, 25, 0) == 0);
  CHECK(uv_loop_alive(&loop));
  CHECK(uv_run(&loop, UV_RUN_DEFAULT) == 0);
  CHECK(fired == 1 && closed == 1);
  CHECK(uv_loop_close(&loop) == 0);
  passed("timer-deadline-and-close");

  CHECK(uv_loop_init(&loop) == 0);
  fired = closed = 0;
  CHECK(uv_timer_init(&loop, &timer) == 0);
  CHECK(uv_timer_start(&timer, repeat_cb, 0, 2) == 0);
  CHECK(uv_run(&loop, UV_RUN_DEFAULT) == 0);
  CHECK(fired == 3 && closed == 1);
  CHECK(uv_loop_close(&loop) == 0);
  passed("repeating-timer-stop");

  CHECK(uv_loop_init(&loop) == 0);
  CHECK(uv_timer_init(&loop, &timer) == 0);
  CHECK(uv_timer_start(&timer, unexpected_timer, 0, 0) == 0);
  uv_unref((uv_handle_t*)&timer);
  CHECK(!uv_has_ref((uv_handle_t*)&timer));
  CHECK(!uv_loop_alive(&loop));
  CHECK(uv_run(&loop, UV_RUN_DEFAULT) == 0);
  uv_ref((uv_handle_t*)&timer);
  CHECK(uv_has_ref((uv_handle_t*)&timer) && uv_loop_alive(&loop));
  uv_close((uv_handle_t*)&timer, NULL);
  CHECK(uv_loop_alive(&loop));
  CHECK(uv_run(&loop, UV_RUN_DEFAULT) == 0);
  CHECK(uv_loop_close(&loop) == 0);
  passed("unreferenced-timer-liveness");

  CHECK(uv_loop_init(&loop) == 0);
  CHECK(uv_timer_init(&loop, &timer) == 0);
  CHECK(uv_timer_start(&timer, unexpected_timer, 60000, 0) == 0);
  CHECK(uv_run(&loop, UV_RUN_NOWAIT) != 0);
  CHECK(uv_loop_close(&loop) == UV_EBUSY);
  uv_close((uv_handle_t*)&timer, NULL);
  CHECK(uv_loop_close(&loop) == UV_EBUSY);
  CHECK(uv_run(&loop, UV_RUN_DEFAULT) == 0);
  CHECK(uv_loop_close(&loop) == 0);
  passed("busy-close-and-nowait");

  CHECK(uv_loop_init(&loop) == 0);
  prepared = checked = 0;
  CHECK(uv_prepare_init(&loop, &prepare) == 0);
  CHECK(uv_check_init(&loop, &check_handle) == 0);
  CHECK(uv_idle_init(&loop, &idle) == 0);
  CHECK(uv_prepare_start(&prepare, prepare_cb) == 0);
  CHECK(uv_check_start(&check_handle, check_cb) == 0);
  CHECK(uv_idle_start(&idle, idle_cb) == 0);
  CHECK(uv_run(&loop, UV_RUN_DEFAULT) == 0);
  CHECK(prepared == 1 && checked == 1);
  CHECK(uv_loop_close(&loop) == 0);
  passed("prepare-check-phases");

  CHECK(uv_loop_init(&loop) == 0);
  fired = closed = 0;
  atomic_store(&ready, 0); atomic_store(&payload, 0);
  start_watchdog();
  CHECK(uv_async_init(&loop, &async_handle, async_cb) == 0);
  CHECK(uv_prepare_init(&loop, &prepare) == 0);
  CHECK(uv_prepare_start(&prepare, async_prepare_cb) == 0);
  CHECK(uv_thread_create(&sender_thread, sender, NULL) == 0);
  CHECK(uv_run(&loop, UV_RUN_DEFAULT) == 0);
  CHECK(uv_thread_join(&sender_thread) == 0);
  CHECK(fired == 1 && closed == 1);
  CHECK(uv_loop_close(&loop) == 0);
  passed("thread-to-loop-async-wakeup");

  CHECK(uv_loop_init(&loop) == 0);
  fired = 0; atomic_store(&payload, 0);
  start_watchdog();
  CHECK(uv_queue_work(&loop, &work, work_cb, after_work_cb) == 0);
  CHECK(uv_run(&loop, UV_RUN_DEFAULT) == 0);
  CHECK(fired == 1);
  CHECK(uv_loop_close(&loop) == 0);
  passed("threadpool-work-and-main-callback");

  CHECK(uv_loop_init(&loop) == 0);
  fired = closed = 0;
  CHECK(pipe(pipe_fds) == 0);
  CHECK(uv_poll_init(&loop, &poll_handle, pipe_fds[0]) == 0);
  CHECK(uv_poll_start(&poll_handle, UV_READABLE, poll_cb) == 0);
  CHECK(write(pipe_fds[1], "K", 1) == 1);
  CHECK(uv_run(&loop, UV_RUN_DEFAULT) == 0);
  CHECK(fired == 1 && closed == 1);
  CHECK(uv_loop_close(&loop) == 0);
  passed("pipe-readiness-and-poll-close");

  CHECK(mkdir("/tmp", 0777) == 0 || errno == EEXIST);
  CHECK(uv_loop_init(&loop) == 0);
  file = uv_fs_open(&loop, &fs_request, "/tmp/libuv-backend-controls", O_CREAT|O_TRUNC|O_RDWR, 0600, NULL);
  CHECK(file >= 0);
  uv_fs_req_cleanup(&fs_request);
  fired = 0; memset(fs_readback, 0, sizeof(fs_readback));
  start_watchdog();
  fs_buffer = uv_buf_init(fs_data, sizeof(fs_data));
  CHECK(uv_fs_write(&loop, &fs_request, file, &fs_buffer, 1, 0, fs_write_cb) == 0);
  CHECK(uv_run(&loop, UV_RUN_DEFAULT) == 0 && fired == 1);
  CHECK(uv_fs_close(&loop, &fs_request, file, NULL) == 0);
  uv_fs_req_cleanup(&fs_request);
  CHECK(uv_fs_unlink(&loop, &fs_request, "/tmp/libuv-backend-controls", NULL) == 0);
  uv_fs_req_cleanup(&fs_request);
  CHECK(uv_fs_open(&loop, &fs_request, "/tmp/libuv-backend-controls", O_RDONLY, 0, NULL) == UV_ENOENT);
  uv_fs_req_cleanup(&fs_request);
  CHECK(uv_loop_close(&loop) == 0);
  passed("real-file-async-write-read-and-errors");

  char title[64];
  char comm[32] = {0};
  FILE* comm_file;
  char program[64];
  size_t storage = 0;
  CHECK(strlen(argv[0]) < sizeof(program));
  strcpy(program, argv[0]);
  for (int index = 0; index < argc; index++)
    storage += strlen(argv[index]) + 1;
  // The title starts as argv[0], as on every upstream proctitle.c platform.
  CHECK(uv_get_process_title(title, sizeof(title)) == 0);
  CHECK(strcmp(title, argv[0]) == 0);
  CHECK(uv_set_process_title("probe") == 0);
  CHECK(uv_get_process_title(title, sizeof(title)) == 0);
  CHECK(strcmp(title, "probe") == 0);
  // The title is written over the original argument memory; the copy
  // uv_setup_args returned keeps the program's arguments.
  CHECK(strcmp(argv[0], program) == 0);
  CHECK(uv_get_process_title(title, 5) == UV_ENOBUFS);
  CHECK(uv_get_process_title(NULL, sizeof(title)) == UV_EINVAL);
  // The kernel publishes it as the process name.
  comm_file = fopen("/proc/self/comm", "r");
  CHECK(comm_file != NULL);
  CHECK(fgets(comm, sizeof(comm), comm_file) != NULL);
  CHECK(fclose(comm_file) == 0);
  CHECK(strcmp(comm, "probe\n") == 0);
  // The title cannot outgrow the argument storage uv_setup_args copied:
  // a longer one keeps as many bytes as the arguments and their NULs held.
  static const char long_title[] =
      "a-title-longer-than-every-argument-this-program-was-given";
  CHECK(storage - 1 < sizeof(long_title) - 1);
  CHECK(uv_set_process_title(long_title) == 0);
  CHECK(uv_get_process_title(title, sizeof(title)) == 0);
  CHECK(strlen(title) == storage - 1);
  CHECK(strncmp(title, long_title, storage - 1) == 0);
  passed("process-title-storage-and-process-name");

  size_t resident = 193;
  char status_line[128];
  FILE* status = fopen("/proc/self/status", "r");
  char* vm_rss = NULL;
  CHECK(status != NULL);
  while (fgets(status_line, sizeof(status_line), status) != NULL) {
    if (strncmp(status_line, "VmRSS:", 6) == 0) {
      vm_rss = status_line + 6;
      break;
    }
  }
  fclose(status);
  CHECK(vm_rss != NULL && strchr(vm_rss, '\n') != NULL);
  while (*vm_rss == ' ' || *vm_rss == '\t') vm_rss++;
  CHECK(uv_resident_set_memory(NULL) == UV_EINVAL);
  if (strncmp(vm_rss, "unavailable", 11) == 0) {
    /* Ordinary linear memory has no guest-frame page table. Do not replace
     * that word with the Wasm reservation. */
    CHECK(uv_resident_set_memory(&resident) == UV_ENOSYS && resident == 193);
  } else {
    char* end = NULL;
    unsigned long kib = strtoul(vm_rss, &end, 10);
    CHECK(end != vm_rss && end != NULL && (*end == ' ' || *end == '\t'));
    CHECK(uv_resident_set_memory(&resident) == 0);
    CHECK(resident == (size_t) kib * 1024);
  }
  struct sysinfo computer;
  CHECK(sysinfo(&computer) == 0 && computer.totalram > 0);
  CHECK(uv_get_total_memory() == (uint64_t) computer.totalram * computer.mem_unit);
  CHECK(uv_get_free_memory() > 0 && uv_get_free_memory() <= uv_get_total_memory());
  CHECK(uv_get_available_memory() > 0 && uv_get_available_memory() <= uv_get_total_memory());
  uv_rusage_t usage;
  CHECK(uv_getrusage(NULL) == UV_EINVAL);
  CHECK(uv_getrusage_thread(NULL) == UV_EINVAL);
  /* The kernel keeps CPU time only, and reports the rest as zero. This
   * program has run long enough to have used some. */
  memset(&usage, 0xa5, sizeof(usage));
  CHECK(uv_getrusage(&usage) == 0 && usage.ru_maxrss == 0 && usage.ru_nivcsw == 0);
  CHECK(usage.ru_utime.tv_sec > 0 || usage.ru_utime.tv_usec > 0);
  CHECK(usage.ru_utime.tv_usec >= 0 && usage.ru_utime.tv_usec < 1000000);
  memset(&usage, 0xa5, sizeof(usage));
  CHECK(uv_getrusage_thread(&usage) == 0 && usage.ru_maxrss == 0 && usage.ru_nivcsw == 0);
  CHECK(usage.ru_utime.tv_sec > 0 || usage.ru_utime.tv_usec > 0);
  passed("memory-follows-sysinfo-and-rss-follows-proc-status");

  struct rlimit address_limit, data_limit, reduced_data_limit;
  CHECK(getrlimit(RLIMIT_AS, &address_limit) == 0);
  CHECK(getrlimit(RLIMIT_DATA, &data_limit) == 0);
  /* The normal fixture starts with the real profile's finite AS ceiling and
   * no DATA limit. A changed guest limit must be observed without caching. */
  CHECK(address_limit.rlim_cur != RLIM_INFINITY && address_limit.rlim_cur > 1);
  CHECK(data_limit.rlim_cur == RLIM_INFINITY);
  CHECK(uv_get_constrained_memory() == (uint64_t) address_limit.rlim_cur);
  reduced_data_limit = data_limit;
  reduced_data_limit.rlim_cur = address_limit.rlim_cur / 2;
  CHECK(setrlimit(RLIMIT_DATA, &reduced_data_limit) == 0);
  CHECK(uv_get_constrained_memory() == (uint64_t) reduced_data_limit.rlim_cur);
  CHECK(setrlimit(RLIMIT_DATA, &data_limit) == 0);
  CHECK(uv_get_constrained_memory() == (uint64_t) address_limit.rlim_cur);
  passed("memory-constraints-follow-real-guest-resource-limits");

  /* uv_random() must not need a descriptor: Node seeds every isolate through
   * it, including workers started after a process reaches RLIMIT_NOFILE. */
  struct rlimit file_limit, reduced_file_limit;
  int spare[64], spare_count = 0;
  unsigned char entropy[300] = {0}, zero[sizeof(entropy)] = {0};
  CHECK(getrlimit(RLIMIT_NOFILE, &file_limit) == 0);
  reduced_file_limit = file_limit;
  reduced_file_limit.rlim_cur = 32;
  CHECK(setrlimit(RLIMIT_NOFILE, &reduced_file_limit) == 0);
  for (;;) {
    int fd = dup(STDOUT_FILENO);
    if (fd < 0) {
      CHECK(errno == EMFILE);
      break;
    }
    CHECK(spare_count < (int) (sizeof(spare) / sizeof(spare[0])));
    spare[spare_count++] = fd;
  }
  CHECK(open("/dev/urandom", O_RDONLY) == -1 && errno == EMFILE);
  CHECK(uv_random(NULL, NULL, entropy, sizeof(entropy), 0, NULL) == 0);
  CHECK(memcmp(entropy, zero, sizeof(entropy)) != 0);
  while (spare_count > 0) CHECK(close(spare[--spare_count]) == 0);
  CHECK(setrlimit(RLIMIT_NOFILE, &file_limit) == 0);
  passed("random-needs-no-descriptor");

  check_filesystem_watch();
  uv_library_shutdown();
  printf("{\"kind\":\"libuv-backend-controls\",\"cases\":%u,\"failures\":0}\n", cases);
  return 0;
}
