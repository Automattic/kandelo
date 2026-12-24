/* A terminal emulator types by writing to the pseudo-terminal's master. A
 * control character written there must signal the terminal's foreground
 * process group and end the wait it is in. */
#include <errno.h>
#include <pty.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <termios.h>
#include <unistd.h>

static volatile sig_atomic_t caught;
static void on_signal(int signum) { caught = signum; }

static void fail(const char *what)
{
    printf("FAIL %s: %s\n", what, strerror(errno));
    exit(1);
}

/* Read the child's output until `text` has arrived. */
static void expect(int master, const char *text)
{
    char seen[512];
    size_t used = 0;
    while (used < sizeof seen - 1) {
        ssize_t n = read(master, seen + used, sizeof seen - 1 - used);
        if (n <= 0) fail(text);
        used += (size_t)n;
        seen[used] = 0;
        if (strstr(seen, text)) return;
    }
    fail(text);
}

static pid_t start(int *master, int handler, int reads)
{
    pid_t pid = forkpty(master, NULL, NULL, NULL);
    if (pid < 0) fail("forkpty");
    if (pid == 0) {
        struct sigaction action = {0};
        action.sa_handler = handler ? on_signal : SIG_DFL;
        sigaction(SIGINT, &action, NULL);
        dprintf(1, "ready\n");
        char byte;
        ssize_t result = reads ? read(0, &byte, 1) : sleep(30) ? -1 : 0;
        dprintf(1, "caught %d interrupted %d\n", (int)caught, result < 0);
        _exit(caught == SIGINT && result < 0 ? 7 : 8);
    }
    expect(*master, "ready");
    /* Let the child reach its wait. */
    usleep(100000);
    return pid;
}

static void type(int master, char byte)
{
    if (write(master, &byte, 1) != 1) fail("write to the master");
}

int main(void)
{
    alarm(20);
    int master, status;
    for (int reads = 0; reads < 2; reads++) {
        pid_t pid = start(&master, 0, reads);
        type(master, 3);
        if (waitpid(pid, &status, 0) != pid) fail("waitpid");
        if (!WIFSIGNALED(status) || WTERMSIG(status) != SIGINT) fail("Ctrl+C did not end the child");
        close(master);

        pid = start(&master, 1, reads);
        type(master, 3);
        expect(master, "interrupted 1");
        if (waitpid(pid, &status, 0) != pid) fail("waitpid");
        if (!WIFEXITED(status) || WEXITSTATUS(status) != 7) fail("the child's handler did not run");
        close(master);

        pid = start(&master, 0, reads);
        type(master, 26);
        if (waitpid(pid, &status, WUNTRACED) != pid) fail("waitpid");
        if (!WIFSTOPPED(status) || WSTOPSIG(status) != SIGTSTP) fail("Ctrl+Z did not stop the child");
        kill(pid, SIGCONT);
        type(master, 28);
        if (waitpid(pid, &status, 0) != pid) fail("waitpid");
        if (!WIFSIGNALED(status) || WTERMSIG(status) != SIGQUIT) fail("Ctrl+\\ did not end the child");
        close(master);
    }
    puts("PTY_MASTER_SIGNALS_PASS");
    return 0;
}
