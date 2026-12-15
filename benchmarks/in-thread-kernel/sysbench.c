/* In-thread kernel micro-benchmarks. Usage: sysbench <test> [iterations]
 * Prints "<test> <ns per operation>" per round (5 rounds after warm-up). */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t got_usr1;
static void on_usr1(int sig) { (void)sig; got_usr1 = 1; }

static long long now_ns(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (long long)ts.tv_sec * 1000000000LL + ts.tv_nsec;
}

static int run(const char *test, long n, char **argv)
{
    static char buf[4096];
    if (!strcmp(test, "getpid")) {
        pid_t p = getpid();
        for (long i = 0; i < n; i++) if (getpid() != p) return 1;
    } else if (!strcmp(test, "getppid")) {
        pid_t p = getppid();
        for (long i = 0; i < n; i++) if (getppid() != p) return 1;
    } else if (!strcmp(test, "clock")) {
        struct timespec ts;
        for (long i = 0; i < n; i++) if (clock_gettime(CLOCK_MONOTONIC, &ts)) return 1;
    } else if (!strcmp(test, "stat")) {
        struct stat st;
        for (long i = 0; i < n; i++) {
            int rc = stat("/tmp/sysbench-file", &st);
            if (rc || st.st_size != 100) { fprintf(stderr, "stat rc=%d errno=%d size=%lld mode=%o\n", rc, rc ? errno : 0, (long long)st.st_size, st.st_mode); return 1; }
        }
    } else if (!strcmp(test, "stat-rootfs")) {
        struct stat st;
        for (long i = 0; i < n; i++) if (stat("/etc/passwd", &st) || st.st_size <= 0) { fprintf(stderr, "stat /etc/passwd errno=%d\n", errno); return 1; }
    } else if (!strcmp(test, "read-rootfs")) {
        for (long i = 0; i < n; i++) {
            int fd = open("/etc/passwd", O_RDONLY);
            if (fd < 0 || read(fd, buf, sizeof buf) <= 0 || close(fd)) { fprintf(stderr, "read /etc/passwd errno=%d\n", errno); return 1; }
        }
    } else if (!strcmp(test, "fstat")) {
        struct stat st;
        int fd = open("/tmp/sysbench-file", O_RDONLY);
        for (long i = 0; i < n; i++) if (fstat(fd, &st)) return 1;
        close(fd);
    } else if (!strcmp(test, "open-read-close")) {
        for (long i = 0; i < n; i++) {
            int fd = open("/tmp/sysbench-file", O_RDONLY);
            if (fd < 0 || read(fd, buf, sizeof buf) != 100 || close(fd)) return 1;
        }
    } else if (!strcmp(test, "pipe-pingpong")) {
        int a[2], b[2];
        if (pipe(a) || pipe(b)) return 1;
        pid_t child = fork();
        if (child == 0) {
            char c;
            for (long i = 0; i < n; i++) { if (read(a[0], &c, 1) != 1 || write(b[1], &c, 1) != 1) _exit(1); }
            _exit(0);
        }
        char c = 'x';
        for (long i = 0; i < n; i++) if (write(a[1], &c, 1) != 1 || read(b[0], &c, 1) != 1) return 1;
        int status;
        waitpid(child, &status, 0);
        close(a[0]); close(a[1]); close(b[0]); close(b[1]);
        if (!WIFEXITED(status) || WEXITSTATUS(status)) return 1;
    } else if (!strcmp(test, "fork-exit")) {
        for (long i = 0; i < n; i++) {
            pid_t c = fork();
            if (c == 0) _exit(0);
            int st; if (waitpid(c, &st, 0) != c) return 1;
        }
    } else if (!strcmp(test, "fork-exec")) {
        for (long i = 0; i < n; i++) {
            pid_t c = fork();
            if (c == 0) { char *args[] = { argv[0], "noop", NULL }; execv("/proc/self/exe", args); _exit(127); }
            int st; if (waitpid(c, &st, 0) != c || !WIFEXITED(st) || WEXITSTATUS(st)) return 1;
        }
    } else if (!strcmp(test, "sigpipe")) {
        /* Correctness: a write to a pipe with no reader raises SIGPIPE, whose
         * default action kills the writer during the syscall. */
        for (long i = 0; i < n; i++) {
            int p[2];
            if (pipe(p)) return 1;
            pid_t c = fork();
            if (c == 0) { close(p[0]); char x = 'x'; for (;;) write(p[1], &x, 1); }
            close(p[0]); close(p[1]);
            int st;
            if (waitpid(c, &st, 0) != c || !WIFSIGNALED(st) || WTERMSIG(st) != SIGPIPE) {
                fprintf(stderr, "sigpipe: status %#x\n", st); return 1;
            }
        }
    } else if (!strcmp(test, "sigint-read") || !strcmp(test, "sigrestart-read")) {
        /* Correctness: a signal interrupts a read blocked on an empty pipe.
         * Without SA_RESTART the read fails with EINTR; with it the read
         * restarts and returns the byte written after the signal. */
        int restart = !strcmp(test, "sigrestart-read");
        for (long i = 0; i < n; i++) {
            int p[2], ready[2];
            if (pipe(p) || pipe(ready)) return 1;
            pid_t c = fork();
            if (c == 0) {
                struct sigaction sa; memset(&sa, 0, sizeof sa);
                sa.sa_handler = on_usr1; sa.sa_flags = restart ? SA_RESTART : 0;
                sigaction(SIGUSR1, &sa, 0);
                close(p[1]); close(ready[0]);
                write(ready[1], "r", 1);
                char x; ssize_t r = read(p[0], &x, 1);
                if (restart) _exit(r == 1 && x == 'y' && got_usr1 ? 0 : 10);
                _exit(r == -1 && errno == EINTR && got_usr1 ? 0 : 11);
            }
            close(p[0]); close(ready[1]);
            char x; read(ready[0], &x, 1);
            usleep(20000);           /* let the child block in read */
            kill(c, SIGUSR1);
            usleep(20000);
            if (restart) write(p[1], "y", 1); /* the EINTR child has exited */
            int st;
            if (waitpid(c, &st, 0) != c || !WIFEXITED(st) || WEXITSTATUS(st)) {
                fprintf(stderr, "%s: status %#x\n", test, st); return 1;
            }
            close(p[1]); close(ready[0]);
        }
    } else if (!strcmp(test, "stdin")) {
        /* Correctness: read a host-fed stdin of n bytes to EOF. The host
         * pumps more bytes only when a read drains its pipe, so this fails
         * (hangs) if the direct path loses the pipe-writable record. Runs
         * once regardless of the round loop: stdin is consumed. */
        static long total = -1;
        if (total < 0) {
            total = 0;
            ssize_t r;
            while ((r = read(0, buf, sizeof buf)) > 0) total += r;
            if (r < 0) return 1;
        }
        if (total != n) { fprintf(stderr, "stdin: read %ld of %ld bytes\n", total, n); return 1; }
    } else if (!strcmp(test, "create-files")) {
        char path[64], dir[48];
        snprintf(dir, sizeof dir, "/tmp/sysbench-dir-%d", (int)getpid());
        mkdir(dir, 0755);
        for (long i = 0; i < n; i++) {
            snprintf(path, sizeof path, "%s/f%ld", dir, i);
            int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
            if (fd < 0 || write(fd, buf, 100) != 100 || close(fd)) return 1;
        }
        for (long i = 0; i < n; i++) {
            snprintf(path, sizeof path, "%s/f%ld", dir, i);
            if (unlink(path)) return 1;
        }
        rmdir(dir);
    } else {
        return 2;
    }
    return 0;
}

int main(int argc, char **argv)
{
    if (argc > 1 && !strcmp(argv[1], "noop")) return 0;
    if (argc < 2) { fprintf(stderr, "usage: sysbench <test> [n] [procs]\n"); return 2; }
    if (!strcmp(argv[1], "hold")) {
        /* Memory measurement: `hold <syscalls> <procs> <seconds>`. Fork procs
         * children that each make <syscalls> getpid/stat/open-read-close
         * calls and then block, print READY once all are blocked, hold for
         * <seconds> while the host samples memory, then release and reap. */
        long calls = argc > 2 ? atol(argv[2]) : 1000;
        int procs = argc > 3 ? atoi(argv[3]) : 1;
        int seconds = argc > 4 ? atoi(argv[4]) : 3;
        int fd0 = open("/tmp/sysbench-file", O_WRONLY | O_CREAT | O_TRUNC, 0644);
        char h[100]; memset(h, 'k', sizeof h);
        if (fd0 < 0 || write(fd0, h, 100) != 100 || close(fd0)) { perror("setup"); return 3; }
        int ready[2], release[2];
        if (pipe(ready) || pipe(release)) return 1;
        for (int p = 0; p < procs; p++) {
            pid_t c = fork();
            if (c < 0) { perror("fork"); return 1; }
            if (c == 0) {
                close(ready[0]); close(release[1]);
                if (run("getpid", calls, argv) || run("stat", calls / 4 + 1, argv)
                    || run("open-read-close", calls / 8 + 1, argv)) _exit(1);
                char x = 'r';
                write(ready[1], &x, 1);
                read(release[0], &x, 1);   /* blocks: no data until release */
                _exit(0);
            }
        }
        close(ready[1]); close(release[0]);
        char x;
        for (int p = 0; p < procs; p++) if (read(ready[0], &x, 1) != 1) return 1;
        printf("READY %d\n", procs);
        fflush(stdout);
        sleep(seconds);
        close(release[1]);               /* EOF releases every child */
        int st, bad = 0;
        while (wait(&st) > 0) if (!WIFEXITED(st) || WEXITSTATUS(st)) bad = 1;
        printf("DONE %d\n", bad);
        return bad;
    }
    const char *test = argv[1];
    long n = argc > 2 ? atol(argv[2]) : 10000;
    int procs = argc > 3 ? atoi(argv[3]) : 1;
    int fd = open("/tmp/sysbench-file", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    char hundred[100]; memset(hundred, 'k', sizeof hundred);
    if (fd < 0 || write(fd, hundred, 100) != 100 || close(fd)) { perror("setup"); return 3; }
    if (procs > 1) {
        /* Parallel: procs children run the test at once; each reports. */
        int ready[2], go[2];
        pipe(ready); pipe(go);
        for (int p = 0; p < procs; p++) {
            if (fork() == 0) {
                char c = 'r';
                run(test, n / 10 > 0 ? n / 10 : 1, argv); /* warm */
                write(ready[1], &c, 1);
                read(go[0], &c, 1);
                long long t0 = now_ns();
                int rc = run(test, n, argv);
                long long t1 = now_ns();
                printf("%s[par%d] %.1f\n", test, procs, rc ? -1.0 : (double)(t1 - t0) / n);
                fflush(stdout);
                _exit(rc);
            }
        }
        char c;
        for (int p = 0; p < procs; p++) read(ready[0], &c, 1);
        for (int p = 0; p < procs; p++) write(go[1], "g", 1);
        int bad = 0, st;
        while (wait(&st) > 0) if (!WIFEXITED(st) || WEXITSTATUS(st)) bad = 1;
        return bad;
    }
    if (!strcmp(test, "stdin")) {
        /* Single shot: stdin can be consumed once. */
        long long t0 = now_ns();
        int rc = run(test, n, argv);
        printf("stdin %.1f\n", rc ? -1.0 : (double)(now_ns() - t0) / (n > 0 ? n : 1));
        return rc;
    }
    if (run(test, n / 10 > 0 ? n / 10 : 1, argv)) { fprintf(stderr, "%s failed\n", test); return 1; }
    for (int r = 0; r < 5; r++) {
        long long t0 = now_ns();
        int rc = run(test, n, argv);
        long long t1 = now_ns();
        if (rc) { fprintf(stderr, "%s failed (round %d)\n", test, r); return 1; }
        printf("%s %.1f\n", test, (double)(t1 - t0) / n);
    }
    return 0;
}
