/*
 * display-end-under-load: programs that show a picture are ended from outside
 * the computer, one after the other, while others make system calls in their
 * own Workers all the time (host/test/display-end-under-load.test.ts).
 *
 * The picture ends in a step of the kernel Worker that belongs to no call.
 * Whoever makes the next call must not take the word about it away: only the
 * kernel Worker can tell the GPU worker. All programs belong to one memory
 * group, which stays, and with it the GPU worker. If the word is lost, the next
 * program waits for its first flip in vain.
 */
#define main kms_dumb
#include "../../../programs/kgpu-kms-dumb.c"
#undef main
#include <signal.h>
#include <spawn.h>
#include <sys/wait.h>

extern char **environ;

/* Show a picture, say so, and wait for the end. */
static int show(void) {
  char *args[] = { "kms-dumb", "1", NULL };
  if (kms_dumb(2, args) != 0) return 1;
  printf("ready %d\n", (int)getpid());
  fflush(stdout);
  for (;;) poll(NULL, 0, -1);
}

int main(int argc, char **argv) {
  if (argc == 2 && strcmp(argv[1], "show") == 0) return show();
  int rounds = argc == 3 ? atoi(argv[2]) : 20, shown = 0, status = SIGTERM;
  pid_t busy[3];
  for (int i = 0; i < 3; i++) {
    if ((busy[i] = fork()) < 0) return fail("fork");
    if (busy[i] == 0) for (;;) getppid();
  }
  while (shown < rounds && WIFSIGNALED(status) && WTERMSIG(status) == SIGTERM) {
    pid_t pid;
    char *args[] = { argv[1], "show", NULL };
    errno = posix_spawn(&pid, argv[1], NULL, NULL, args, environ);
    if (errno != 0) return fail("posix_spawn");
    if (waitpid(pid, &status, 0) != pid) return fail("waitpid");
    shown += WIFSIGNALED(status);
  }
  for (int i = 0; i < 3; i++) kill(busy[i], SIGKILL);
  while (wait(NULL) > 0) {}
  printf("ended %d of %d\n", shown, rounds);
  return shown != rounds;
}
