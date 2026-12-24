/*
 * Run many short programs one after another, so that later ones run in
 * Workers that ran earlier ones, and check that nothing carries over.
 *
 *   probe hold        say "ready", then wait for a byte on stdin
 *   probe             the parent: 60 rounds of fork and exec, below
 *   probe child <n>   one program, which exits with status n % 100
 *
 * Each child checks that its data, its heap and its thread-local storage are
 * fresh, dirties all three and leaves an interval timer running. Some use a
 * thread first. Every tenth is killed while it sleeps, so its Worker cannot
 * be reused, and the programs after it must still run.
 */
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <unistd.h>

static int data = 7;
static char zeroed[4096];
static _Thread_local int local = 9;

static void *thread_main(void *argument) {
  int fresh = local == 9;
  local = 1;
  return fresh ? argument : NULL;
}

static int child(int number) {
  if (data != 7 || local != 9) return 110;
  for (size_t i = 0; i < sizeof zeroed; i++) if (zeroed[i] != 0) return 111;
  unsigned char *heap = calloc(1, 200000);
  if (heap == NULL) return 112;
  for (size_t i = 0; i < 200000; i++) if (heap[i] != 0) return 113;
  if (number % 3 == 0) {
    pthread_t thread;
    void *result = NULL;
    if (pthread_create(&thread, NULL, thread_main, &data) != 0) return 114;
    if (pthread_join(thread, &result) != 0 || result != &data) return 115;
  }
  data = number;
  local = number;
  memset(zeroed, 0xa5, sizeof zeroed);
  memset(heap, 0x5a, 200000);
  signal(SIGALRM, SIG_IGN);
  struct itimerval timer = { { 0, 20000 }, { 0, 20000 } };
  if (setitimer(ITIMER_REAL, &timer, NULL) != 0) return 116;
  if (number % 10 == 9) for (;;) pause();
  return number % 100;
}

int main(int argc, char **argv) {
  if (argc == 2 && strcmp(argv[1], "hold") == 0) {
    char byte;
    if (write(1, "ready\n", 6) != 6) return 1;
    return read(0, &byte, 1) == 1 ? 0 : 1;
  }
  if (argc == 3) return child(atoi(argv[2]));
  for (int number = 0; number < 60; number++) {
    char text[16];
    snprintf(text, sizeof text, "%d", number);
    pid_t pid = fork();
    if (pid < 0) { perror("fork"); return 1; }
    if (pid == 0) {
      execl("/bin/probe", "probe", "child", text, (char *)NULL);
      _exit(120);
    }
    int status = 0;
    if (number % 10 == 9) {
      usleep(30000);
      if (kill(pid, SIGKILL) != 0) { perror("kill"); return 1; }
    }
    if (waitpid(pid, &status, 0) != pid) { perror("waitpid"); return 1; }
    int right = number % 10 == 9 ? WIFSIGNALED(status) && WTERMSIG(status) == SIGKILL
                                 : WIFEXITED(status) && WEXITSTATUS(status) == number % 100;
    if (!right) { printf("program %d ended with status %#x\n", number, status); return 1; }
  }
  puts("60 programs ran");
  return 0;
}
