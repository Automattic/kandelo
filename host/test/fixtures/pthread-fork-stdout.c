#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(test) do { if (!(test)) { \
    static const char message[] = "FAIL: " #test "\n"; \
    write(STDERR_FILENO, message, sizeof(message) - 1); \
    _exit(1); \
} } while (0)

static _Thread_local volatile int thread_value;

static void *run(void *unused) {
    thread_value = 500;
    pid_t child = fork();
    CHECK(child >= 0);
    if (!child) {
        CHECK(thread_value == 500);
        CHECK(printf("pthread fork child=%d\n", thread_value) > 0);
        CHECK(fflush(stdout) == 0);
        _exit(0);
    }
    int status;
    CHECK(waitpid(child, &status, 0) == child);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    return NULL;
}

int main(int argc, char **argv) {
    CHECK(argc == 2);
    CHECK(!!isatty(STDOUT_FILENO) == (strcmp(argv[1], "pty") == 0));
    CHECK(setvbuf(stdout, NULL, _IONBF, 0) == 0);
    pthread_t thread;
    CHECK(pthread_create(&thread, NULL, run, NULL) == 0);
    CHECK(pthread_join(thread, NULL) == 0);
    puts("pthread fork PASS");
    return 0;
}
