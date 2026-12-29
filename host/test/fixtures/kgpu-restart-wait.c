/*
 * kgpu-restart-wait: a kandelo.kgpu.v2 context create made while the
 * kernel restarts the device waits for the restart, and that wait is
 * bounded and interruptible (Rust GPU slice 7 Task 3, ruling T1), for
 * host/node/test/kgpu-host.test.ts. The test launches it after killing the GPU
 * worker, while the restarted worker's init is held.
 *
 *   argv[1] "create": one raw create; prints `create <answer>` (0 once the
 *                     restart serves, -ENODEV once the kernel declares a
 *                     restart that did not serve in time down).
 *   argv[1] "signal": a forked child sends SIGUSR1 (no SA_RESTART) 300 ms
 *                     into the wait. The raw create answers -EINTR after
 *                     the handler ran (`handler`, then `create -4`); the
 *                     program re-issues it as the driver does, and prints
 *                     `create-again <answer>` once it stops answering
 *                     -EINTR, or `spin` for an -EINTR with no handler run.
 *
 * The raw import, so kandelo-gl's own EINTR retry is not in the way; the
 * kernel leaves an interrupting signal pending (defect D1), so the program
 * delivers it with libc's checkpoint. kandelo-gl's `kgpu::raw` makes a
 * system call instead, which delivers it too (crates/kandelo-gl/src/kgpu.rs).
 */
#include <errno.h>
#include <kandelo/kgpu_v2.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

/* libc's signal checkpoint (libc/glue/channel_syscall.c). */
void __wasm_posix_signal_checkpoint(void);

static volatile sig_atomic_t handled;

static void handler(int signal) {
  (void)signal;
  static const char line[] = "handler\n";
  write(1, line, sizeof line - 1);
  handled++;
}

static int create(void) {
  struct kgpu2_context_create create = {0};
  int r = __kandelo_kgpu_v2(&create, sizeof create, KGPU2_OP_CONTEXT_CREATE);
  if (r == -EINTR) __wasm_posix_signal_checkpoint();
  return r;
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  if (argc < 2) return 2;
  if (strcmp(argv[1], "create") == 0) {
    int r = create();
    printf("create %d\n", r);
    return r == 0 ? 0 : 1;
  }
  if (strcmp(argv[1], "signal") != 0) return 2;
  struct sigaction action;
  memset(&action, 0, sizeof action);
  action.sa_handler = handler;
  sigemptyset(&action.sa_mask);
  if (sigaction(SIGUSR1, &action, NULL) < 0) return 3;
  pid_t parent = getpid();
  pid_t child = fork();
  if (child < 0) return 4;
  if (child == 0) {
    struct timespec pause = { 0, 300 * 1000 * 1000 };
    nanosleep(&pause, NULL);
    kill(parent, SIGUSR1);
    _exit(0);
  }
  printf("parking\n");
  int r = create();
  printf("create %d\n", r);
  while (r == -EINTR) {
    sig_atomic_t before = handled;
    r = create();
    if (r == -EINTR && handled == before) { printf("spin\n"); return 1; }
  }
  printf("create-again %d\n", r);
  return r == 0 ? 0 : 1;
}
