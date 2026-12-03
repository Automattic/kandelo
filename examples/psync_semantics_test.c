/*
 * psync_semantics_test — POSIX process-shared synchronization, case by case.
 *
 * Each case checks one POSIX requirement for an object placed in shared
 * memory with PTHREAD_PROCESS_SHARED or sem_init(pshared=1), or opened with
 * sem_open(). Every case runs in its own forked child under a deadline, so a
 * lost wakeup or a deadlock is reported, not hung on. Output, one line per
 * case:
 *
 *   case <name>: PASS <detail>
 *   case <name>: DIVERGE <detail>
 *
 * then PSYNC_SEMANTICS_DONE. The program exits 0 when every case reported.
 * Which cases Kandelo is expected to pass today is recorded beside the host
 * tests (host/test/fixtures/psync-semantics.ts).
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <semaphore.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static double now_s(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec + ts.tv_nsec / 1e9;
}

static struct timespec clock_after(clockid_t clock, double secs) {
    struct timespec ts;
    clock_gettime(clock, &ts);
    long long ns = ts.tv_nsec + (long long)(secs * 1e9);
    ts.tv_sec += ns / 1000000000LL;
    ts.tv_nsec = ns % 1000000000LL;
    return ts;
}

static struct timespec realtime_after(double secs) {
    return clock_after(CLOCK_REALTIME, secs);
}

static void *shared_page(void) {
    void *p = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS,
                   -1, 0);
    if (p == MAP_FAILED) {
        printf("setup: mmap failed: %s\n", strerror(errno));
        fflush(stdout);
        _exit(2);
    }
    memset(p, 0, 4096);
    return p;
}

static const char *current_case;

static void report(int pass, const char *fmt, ...) {
    char detail[256];
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(detail, sizeof detail, fmt, ap);
    va_end(ap);
    printf("case %s: %s %s\n", current_case, pass ? "PASS" : "DIVERGE", detail);
    fflush(stdout);
}

static const char *err_name(int e) {
    switch (e) {
    case 0: return "0";
    case EBUSY: return "EBUSY";
    case EPERM: return "EPERM";
    case EINVAL: return "EINVAL";
    case EAGAIN: return "EAGAIN";
    case ETIMEDOUT: return "ETIMEDOUT";
    case EOWNERDEAD: return "EOWNERDEAD";
    case EDEADLK: return "EDEADLK";
    default: return strerror(e);
    }
}

static int reap(pid_t pid) {
    int status = 0;
    while (waitpid(pid, &status, 0) < 0 && errno == EINTR) {}
    return status;
}

static volatile sig_atomic_t handled;
static void on_usr1(int sig) { (void)sig; handled = 1; }

static void init_mutex(pthread_mutex_t *m, int type, int robust) {
    pthread_mutexattr_t a;
    pthread_mutexattr_init(&a);
    pthread_mutexattr_setpshared(&a, PTHREAD_PROCESS_SHARED);
    pthread_mutexattr_settype(&a, type);
    if (robust) pthread_mutexattr_setrobust(&a, PTHREAD_MUTEX_ROBUST);
    pthread_mutex_init(m, &a);
    pthread_mutexattr_destroy(&a);
}

static void init_cond_mutex(pthread_mutex_t *m, int shared) {
    if (shared) {
        init_mutex(m, PTHREAD_MUTEX_ERRORCHECK, 0);
        return;
    }
    pthread_mutexattr_t attr;
    pthread_mutexattr_init(&attr);
    pthread_mutexattr_settype(&attr, PTHREAD_MUTEX_ERRORCHECK);
    pthread_mutex_init(m, &attr);
    pthread_mutexattr_destroy(&attr);
}

static void init_cond(pthread_cond_t *c) {
    pthread_condattr_t a;
    pthread_condattr_init(&a);
    pthread_condattr_setpshared(&a, PTHREAD_PROCESS_SHARED);
    pthread_cond_init(c, &a);
    pthread_condattr_destroy(&a);
}

/* ── Semaphores ─────────────────────────────────────────────────────── */

/* A post in one process wakes a sem_timedwait in another. */
static void sem_pshared_wakeup(void) {
    sem_t *s = shared_page();
    sem_init(s, 1, 0);
    pid_t pid = fork();
    if (pid == 0) {
        usleep(200000);
        sem_post(s);
        _exit(0);
    }
    double t0 = now_s();
    struct timespec at = realtime_after(3.0);
    int r = sem_timedwait(s, &at) ? errno : 0;
    double dt = now_s() - t0;
    reap(pid);
    report(r == 0 && dt < 2.0, "sem_timedwait=%s after %.2f s", err_name(r), dt);
}

static void sem_open_wakeup(void) {
    const char *name = "/psync-semantics-test";
    sem_unlink(name);
    sem_t *s = sem_open(name, O_CREAT | O_EXCL, 0600, 0);
    if (s == SEM_FAILED) {
        report(0, "sem_open failed: %s", strerror(errno));
        return;
    }
    sem_unlink(name);
    pid_t pid = fork();
    if (pid == 0) {
        usleep(200000);
        sem_post(s);
        _exit(0);
    }
    double t0 = now_s();
    struct timespec at = realtime_after(3.0);
    int r = sem_timedwait(s, &at) ? errno : 0;
    double dt = now_s() - t0;
    reap(pid);
    report(r == 0 && dt < 2.0, "sem_timedwait=%s after %.2f s", err_name(r), dt);
}

/* A semaphore with value 1 admits one of two processes. */
static void sem_binary_one_holder(void) {
    sem_t *s = shared_page();
    sem_init(s, 1, 1);
    pid_t pid = fork();
    if (pid == 0) _exit(sem_trywait(s) == 0 ? 0 : errno == EAGAIN ? 1 : 2);
    int parent = sem_trywait(s) == 0 ? 1 : errno == EAGAIN ? 0 : -1;
    int st = reap(pid);
    int child = WIFEXITED(st) && WEXITSTATUS(st) <= 1 ? !WEXITSTATUS(st) : -1;
    report(parent >= 0 && child >= 0 && parent + child == 1,
           "parent=%d child=%d (1=acquired, 0=EAGAIN)", parent, child);
}

/* Three processes increment a counter under a process-shared semaphore. */
struct counter { sem_t s; pthread_mutex_t m; volatile int n; };

static void sem_lock_counter(void) {
    struct counter *c = shared_page();
    sem_init(&c->s, 1, 1);
    int gate[2];
    pipe(gate);
    pid_t kids[3];
    for (int k = 0; k < 3; k++) {
        if ((kids[k] = fork()) == 0) {
            char b;
            close(gate[1]);
            read(gate[0], &b, 1);
            int timeouts = 0;
            for (int i = 0; i < 200; i++) {
                struct timespec at = realtime_after(3.0);
                if (sem_timedwait(&c->s, &at) != 0) {
                    timeouts++;
                    continue;
                }
                int v = c->n;
                sched_yield();
                c->n = v + 1;
                sem_post(&c->s);
                sched_yield();
            }
            _exit(timeouts);
        }
    }
    close(gate[0]);
    write(gate[1], "xxx", 3);
    close(gate[1]);
    int timeouts = 0;
    for (int k = 0; k < 3; k++) {
        int st = reap(kids[k]);
        timeouts += WIFEXITED(st) ? WEXITSTATUS(st) : 200;
    }
    usleep(1000);
    report(c->n == 600 && timeouts == 0, "counter=%d of 600, failed waits=%d",
           c->n, timeouts);
}

static void sem_clocks(void) {
    sem_t *s = shared_page();
    if (sem_init(s, 1, 0) != 0) {
        report(0, "sem_init: %s", strerror(errno));
        return;
    }
    const clockid_t clocks[] = {CLOCK_MONOTONIC, CLOCK_REALTIME};
    for (size_t i = 0; i < sizeof clocks / sizeof clocks[0]; i++) {
        struct timespec at = clock_after(clocks[i], 0.08);
        double start = now_s();
        if (sem_clockwait(s, clocks[i], &at) != -1 || errno != ETIMEDOUT
            || now_s() - start < 0.05) {
            report(0, "clock=%d result=%s after %.2f s",
                   clocks[i], err_name(errno), now_s() - start);
            return;
        }
    }
    struct timespec at = clock_after(CLOCK_MONOTONIC, 0.0);
    int r = sem_clockwait(s, CLOCK_THREAD_CPUTIME_ID, &at);
    int e = errno;
    report(r == -1 && e == EINVAL && sem_destroy(s) == 0,
           "realtime and monotonic expired; invalid clock=%s", err_name(e));
}

static void sem_open_lifetime(void) {
    const char *name = "/psync-open-lifetime";
    sem_t *first = sem_open(name, O_CREAT | O_EXCL, 0600, 0);
    if (first == SEM_FAILED || sem_post(first) != 0 || sem_close(first) != 0) {
        report(0, "create/post/close: %s", strerror(errno));
        return;
    }
    first = sem_open(name, 0);
    if (first == SEM_FAILED || sem_unlink(name) != 0) {
        report(0, "reopen/unlink: %s", strerror(errno));
        return;
    }
    sem_t *second = sem_open(name, O_CREAT | O_EXCL, 0600, 3);
    int old_value = -1, new_value = -1;
    int ok = second != SEM_FAILED && sem_getvalue(first, &old_value) == 0
        && sem_getvalue(second, &new_value) == 0;
    sem_close(first);
    if (second != SEM_FAILED) sem_close(second);
    sem_unlink(name);
    report(ok && old_value == 1 && new_value == 3,
           "old inode=%d, replacement inode=%d", old_value, new_value);
}

static void sem_file_alias(void) {
    struct shared_file { sem_t permit; unsigned value; };
    int fd = open("/tmp/psync-file-alias", O_CREAT | O_EXCL | O_RDWR, 0600);
    if (fd < 0 || ftruncate(fd, sizeof(struct shared_file)) != 0) {
        report(0, "file setup: %s", strerror(errno));
        return;
    }
    unlink("/tmp/psync-file-alias");
    struct shared_file *view = mmap(NULL, sizeof *view, PROT_READ | PROT_WRITE,
                                    MAP_SHARED, fd, 0);
    int ready[2];
    if (view == MAP_FAILED || sem_init(&view->permit, 1, 0) != 0 || pipe(ready) != 0) {
        report(0, "mapping setup: %s", strerror(errno));
        return;
    }
    pid_t child = fork();
    if (child == 0) {
        close(ready[0]);
        struct shared_file *alias = mmap(NULL, sizeof *alias, PROT_READ | PROT_WRITE,
                                         MAP_SHARED, fd, 0);
        int distinct = alias != MAP_FAILED && alias != view;
        if (write(ready[1], "x", 1) != 1 || !distinct) _exit(1);
        struct timespec at = realtime_after(3.0);
        _exit(sem_timedwait(&alias->permit, &at) != 0 || alias->value != 0x84e712a4u);
    }
    close(ready[1]);
    char byte;
    int started = read(ready[0], &byte, 1) == 1;
    close(ready[0]);
    close(fd);
    view->value = 0x84e712a4u;
    int post = sem_post(&view->permit);
    int status = child > 0 ? reap(child) : -1;
    report(started && !post && !status,
           "release at parent address, acquire at distinct child address, child status=0x%x", status);
}

static void sem_signal_restart(void) {
    sem_t *s = shared_page();
    if (sem_init(s, 1, 0) != 0) {
        report(0, "sem_init: %s", strerror(errno));
        return;
    }
    for (int restart = 0; restart <= 1; restart++) {
        struct sigaction action = { .sa_handler = on_usr1, .sa_flags = restart ? SA_RESTART : 0 };
        sigemptyset(&action.sa_mask);
        sigaction(SIGUSR1, &action, NULL);
        handled = 0;
        pid_t parent = getpid();
        pid_t child = fork();
        if (child == 0) {
            usleep(100000);
            if (kill(parent, SIGUSR1) != 0) _exit(1);
            if (!restart) _exit(0);
            usleep(100000);
            _exit(sem_post(s) != 0);
        }
        struct timespec at = realtime_after(2.0);
        int result = sem_timedwait(s, &at) == 0 ? 0 : errno;
        int status = reap(child);
        if (child < 0 || status || !handled || result != (restart ? 0 : EINTR)) {
            report(0, "SA_RESTART=%d result=%s, handler=%d, child=%d",
                   restart, err_name(result), (int)handled, status);
            return;
        }
    }
    report(1, "signal returns EINTR without SA_RESTART and resumes with it");
}

static void *sem_waiter(void *semaphore) {
    return (void *)(long)sem_wait(semaphore);
}

static void sem_cancel_wait(void) {
    sem_t *s = shared_page();
    pthread_t thread;
    void *result = NULL;
    if (sem_init(s, 1, 0) != 0 || pthread_create(&thread, NULL, sem_waiter, s) != 0) {
        report(0, "could not start waiter");
        return;
    }
    usleep(100000);
    int cancel = pthread_cancel(thread);
    int join = pthread_join(thread, &result);
    int permit = sem_post(s) == 0 && sem_trywait(s) == 0;
    report(cancel == 0 && join == 0 && result == PTHREAD_CANCELED && permit,
           "cancel=%d join=%d cancelled=%d retained permit=%d",
           cancel, join, result == PTHREAD_CANCELED, permit);
}

static void sem_retire_wait(void) {
    sem_t *s = shared_page();
    int ready[2];
    if (sem_init(s, 1, 0) != 0 || pipe(ready) != 0) {
        report(0, "could not set up waiter");
        return;
    }
    pid_t child = fork();
    if (child == 0) {
        close(ready[0]);
        if (write(ready[1], "x", 1) != 1) _exit(1);
        _exit(sem_wait(s) != 0);
    }
    close(ready[1]);
    char byte;
    int started = read(ready[0], &byte, 1) == 1;
    close(ready[0]);
    usleep(100000);
    int killed = started && child > 0 && kill(child, SIGKILL) == 0;
    int status = killed ? reap(child) : 0;
    int permit = sem_post(s) == 0 && sem_trywait(s) == 0;
    report(killed && WIFSIGNALED(status) && WTERMSIG(status) == SIGKILL && permit,
           "child status=0x%x, retained permit=%d", status, permit);
}

static void sem_operation_cost(void) {
    sem_t *s = shared_page();
    const int rounds = 2000;
    if (sem_init(s, 1, 1) != 0) {
        report(0, "sem_init: %s", strerror(errno));
        return;
    }
    double start = now_s();
    for (int i = 0; i < rounds; i++) {
        if (sem_trywait(s) != 0 || sem_post(s) != 0) {
            report(0, "semaphore operation: %s", strerror(errno));
            return;
        }
    }
    report(1, "%.1f us per operation (%d trywait/post pairs)", (now_s() - start) * 5e5 / rounds, rounds);
}

/* ── Mutexes ────────────────────────────────────────────────────────── */

struct thread_try { pthread_mutex_t *m; int result; int op; };

static void *other_thread(void *arg) {
    struct thread_try *t = arg;
    t->result = t->op == 0 ? pthread_mutex_trylock(t->m) : pthread_mutex_unlock(t->m);
    return NULL;
}

/* A process-shared mutex still excludes the threads of one process. */
static void mutex_thread_exclusion(void) {
    pthread_mutex_t *m = shared_page();
    init_mutex(m, PTHREAD_MUTEX_RECURSIVE, 0);
    pthread_mutex_lock(m);
    struct thread_try t = { m, -1, 0 };
    pthread_t th;
    pthread_create(&th, NULL, other_thread, &t);
    pthread_join(th, NULL);
    report(t.result == EBUSY, "second thread trylock=%s", err_name(t.result));
}

/* An error-checking mutex refuses an unlock by a thread that does not own it. */
static void mutex_errorcheck_foreign_unlock(void) {
    pthread_mutex_t *m = shared_page();
    init_mutex(m, PTHREAD_MUTEX_ERRORCHECK, 0);
    pthread_mutex_lock(m);
    struct thread_try t = { m, -1, 1 };
    pthread_t th;
    pthread_create(&th, NULL, other_thread, &t);
    pthread_join(th, NULL);
    report(t.result == EPERM, "unlock by second thread=%s", err_name(t.result));
}

/* PTHREAD_MUTEX_STALLED: a mutex whose owner process exits stays locked. */
static void mutex_owner_exit_stalled(void) {
    pthread_mutex_t *m = shared_page();
    init_mutex(m, PTHREAD_MUTEX_NORMAL, 0);
    pid_t pid = fork();
    if (pid == 0) {
        pthread_mutex_lock(m);
        _exit(0);
    }
    reap(pid);
    int r = pthread_mutex_trylock(m);
    report(r == EBUSY, "trylock after the owner exited=%s", err_name(r));
}

/* A robust mutex whose owner process exits reports EOWNERDEAD. */
static void robust_owner_exit(void) {
    pthread_mutex_t *m = shared_page();
    init_mutex(m, PTHREAD_MUTEX_NORMAL, 1);
    pid_t pid = fork();
    if (pid == 0) {
        pthread_mutex_lock(m);
        _exit(0);
    }
    reap(pid);
    int r = pthread_mutex_trylock(m);
    report(r == EOWNERDEAD, "trylock after the owner exited=%s", err_name(r));
}

static void *abandon_mutex(void *arg) {
    return (void *)(long)pthread_mutex_lock(arg);
}

static void robust_thread_exit(void) {
    pthread_mutex_t *m = shared_page();
    init_mutex(m, PTHREAD_MUTEX_NORMAL, 1);
    pthread_t owner;
    void *result = NULL;
    int created = pthread_create(&owner, NULL, abandon_mutex, m);
    int joined = created ? created : pthread_join(owner, &result);
    int dead = joined ? joined : pthread_mutex_trylock(m);
    int consistent = dead == EOWNERDEAD ? pthread_mutex_consistent(m) : dead;
    int unlocked = consistent ? consistent : pthread_mutex_unlock(m);
    int acquired = unlocked ? unlocked : pthread_mutex_trylock(m);
    if (!acquired) pthread_mutex_unlock(m);
    report(!joined && !result && dead == EOWNERDEAD && !consistent && !unlocked && !acquired,
           "owner death=%s, consistent=%s, reacquire=%s",
           err_name(dead), err_name(consistent), err_name(acquired));
}

static void robust_exec(void) {
    pthread_mutex_t *m = shared_page();
    init_mutex(m, PTHREAD_MUTEX_NORMAL, 1);
    int ready[2], release[2];
    if (pipe(ready) != 0 || pipe(release) != 0) {
        report(0, "pipe: %s", strerror(errno));
        return;
    }
    pid_t pid = fork();
    if (pid == 0) {
        close(ready[0]);
        close(release[1]);
        char out[16], in[16];
        snprintf(out, sizeof out, "%d", ready[1]);
        snprintf(in, sizeof in, "%d", release[0]);
        if (pthread_mutex_lock(m) != 0) _exit(3);
        execl("/bin/psync-semantics", "psync-semantics", "exec-target", out, in, (char *)0);
        _exit(4);
    }
    close(ready[1]);
    close(release[0]);
    char byte;
    int ready_after_exec = pid > 0 && read(ready[0], &byte, 1) == 1;
    int dead = ready_after_exec ? pthread_mutex_trylock(m) : EINVAL;
    int unlocked = dead == EOWNERDEAD ? pthread_mutex_unlock(m) : dead;
    int retry = unlocked ? unlocked : pthread_mutex_trylock(m);
    if (ready_after_exec) write(release[1], "x", 1);
    close(ready[0]);
    close(release[1]);
    int status = pid > 0 ? reap(pid) : -1;
    report(ready_after_exec && dead == EOWNERDEAD && !unlocked && retry == ENOTRECOVERABLE && status == 0,
           "new image ready=%d, owner death=%s, retry=%s, child status=0x%x",
           ready_after_exec, err_name(dead), err_name(retry), status);
}

/* pthread_mutex_timedlock gives up at its deadline. */
static void mutex_timedlock_deadline(void) {
    pthread_mutex_t *m = shared_page();
    init_mutex(m, PTHREAD_MUTEX_NORMAL, 0);
    int gate[2];
    pipe(gate);
    pid_t pid = fork();
    if (pid == 0) {
        pthread_mutex_lock(m);
        write(gate[1], "x", 1);
        usleep(1500000);
        pthread_mutex_unlock(m);
        _exit(0);
    }
    char b;
    read(gate[0], &b, 1);
    double t0 = now_s();
    struct timespec at = realtime_after(0.3);
    int r = pthread_mutex_timedlock(m, &at);
    double dt = now_s() - t0;
    if (r == 0) pthread_mutex_unlock(m);
    reap(pid);
    report(r == ETIMEDOUT && dt < 1.0, "timedlock=%s after %.2f s (deadline 0.30 s)",
           err_name(r), dt);
}

/* A process blocked on a held mutex acquires it once the holder unlocks. */
struct handoff { pthread_mutex_t m; volatile double acquired; };

static void mutex_handoff(void) {
    struct handoff *h = shared_page();
    init_mutex(&h->m, PTHREAD_MUTEX_NORMAL, 0);
    pthread_mutex_lock(&h->m);
    pid_t pid = fork();
    if (pid == 0) {
        pthread_mutex_lock(&h->m);
        h->acquired = now_s();
        pthread_mutex_unlock(&h->m);
        _exit(0);
    }
    usleep(200000);
    double released = now_s();
    pthread_mutex_unlock(&h->m);
    reap(pid);
    usleep(1000);
    double latency = h->acquired - released;
    report(latency >= 0 && latency < 1.0, "acquired %.2f ms after unlock", latency * 1e3);
}


static void install_usr1_without_restart(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_usr1;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGUSR1, &sa, NULL);
}

/*
 * A caught signal does not make pthread_mutex_lock fail: POSIX forbids
 * EINTR, and the thread resumes waiting after the handler.
 */
static void mutex_lock_signal_no_eintr(void) {
    pthread_mutex_t *m = shared_page();
    init_mutex(m, PTHREAD_MUTEX_NORMAL, 0);
    install_usr1_without_restart();
    handled = 0;
    int gate[2];
    pipe(gate);
    pid_t parent = getpid();
    pid_t pid = fork();
    if (pid == 0) {
        pthread_mutex_lock(m);
        write(gate[1], "x", 1);
        usleep(200000);
        kill(parent, SIGUSR1);
        usleep(300000);
        pthread_mutex_unlock(m);
        _exit(0);
    }
    char b;
    read(gate[0], &b, 1);
    int r = pthread_mutex_lock(m);
    if (r == 0) pthread_mutex_unlock(m);
    reap(pid);
    report(r == 0 && handled, "lock=%s, handler ran=%d", err_name(r), (int)handled);
}

/* Three processes increment a counter under a process-shared mutex. */
static void mutex_lock_counter(void) {
    struct counter *c = shared_page();
    init_mutex(&c->m, PTHREAD_MUTEX_NORMAL, 0);
    int gate[2];
    pipe(gate);
    pid_t kids[3];
    for (int k = 0; k < 3; k++) {
        if ((kids[k] = fork()) == 0) {
            char b;
            close(gate[1]);
            read(gate[0], &b, 1);
            for (int i = 0; i < 100; i++) {
                pthread_mutex_lock(&c->m);
                int v = c->n;
                sched_yield();
                c->n = v + 1;
                pthread_mutex_unlock(&c->m);
                sched_yield();
            }
            _exit(0);
        }
    }
    close(gate[0]);
    write(gate[1], "xxx", 3);
    close(gate[1]);
    for (int k = 0; k < 3; k++) reap(kids[k]);
    usleep(1000);
    report(c->n == 300, "counter=%d of 300", c->n);
}

/* ── Condition variables, read-write locks, barriers ───────────────── */

struct condpair { pthread_mutex_t m; pthread_cond_t c; volatile int flag; volatile int inside; volatile int overlap; };

/* pthread_cond_timedwait on a process-shared condition, signalled by another process. */
static void cond_timedwait_wakeup(void) {
    struct condpair *g = shared_page();
    init_mutex(&g->m, PTHREAD_MUTEX_NORMAL, 0);
    init_cond(&g->c);
    pid_t pid = fork();
    if (pid == 0) {
        usleep(200000);
        pthread_mutex_lock(&g->m);
        g->flag = 1;
        pthread_cond_signal(&g->c);
        pthread_mutex_unlock(&g->m);
        _exit(0);
    }
    double t0 = now_s();
    pthread_mutex_lock(&g->m);
    int r = 0;
    while (!g->flag && r == 0) {
        struct timespec at = realtime_after(3.0);
        r = pthread_cond_timedwait(&g->c, &g->m, &at);
    }
    pthread_mutex_unlock(&g->m);
    double dt = now_s() - t0;
    reap(pid);
    report(r == 0 && dt < 2.0, "timedwait=%s after %.2f s", err_name(r), dt);
}

static void *cond_waiter(void *arg) {
    struct condpair *g = arg;
    long r = 0;
    pthread_mutex_lock(&g->m);
    while (!g->flag && r == 0) r = pthread_cond_wait(&g->c, &g->m);
    if (r == 0) {
        if (++g->inside != 1) g->overlap = 1;
        usleep(50000);
        g->inside--;
        pthread_mutex_unlock(&g->m);
    }
    return (void *)r;
}

/* Two threads of one process wait on one process-shared condition; a broadcast wakes both. */
static void cond_broadcast_with_mutex(int shared) {
    struct condpair *g = shared_page();
    init_cond_mutex(&g->m, shared);
    init_cond(&g->c);
    pthread_t a, b;
    pthread_create(&a, NULL, cond_waiter, g);
    pthread_create(&b, NULL, cond_waiter, g);
    usleep(300000);
    pthread_mutex_lock(&g->m);
    g->flag = 1;
    pthread_cond_broadcast(&g->c);
    pthread_mutex_unlock(&g->m);
    void *ra, *rb;
    pthread_join(a, &ra);
    pthread_join(b, &rb);
    report(ra == 0 && rb == 0 && !g->overlap, "waits returned %s and %s; overlap=%d",
           err_name((int)(long)ra), err_name((int)(long)rb), g->overlap);
}

static void cond_two_thread_broadcast(void) {
    cond_broadcast_with_mutex(1);
}

static void cond_private_mutex_broadcast(void) {
    cond_broadcast_with_mutex(0);
}

/* pthread_cond_wait on a process-shared condition, signalled by another process. */
static void cond_wait_wakeup(void) {
    struct condpair *g = shared_page();
    init_mutex(&g->m, PTHREAD_MUTEX_NORMAL, 0);
    init_cond(&g->c);
    pid_t pid = fork();
    if (pid == 0) {
        usleep(200000);
        pthread_mutex_lock(&g->m);
        g->flag = 1;
        pthread_cond_signal(&g->c);
        pthread_mutex_unlock(&g->m);
        _exit(0);
    }
    double t0 = now_s();
    pthread_mutex_lock(&g->m);
    int r = 0;
    while (!g->flag && r == 0) r = pthread_cond_wait(&g->c, &g->m);
    pthread_mutex_unlock(&g->m);
    double dt = now_s() - t0;
    reap(pid);
    report(r == 0 && dt < 2.0, "wait=%s after %.2f s", err_name(r), dt);
}

/* A handler runs during pthread_cond_wait, and the wait resumes afterwards. */
static void cond_wait_signal_resumes(void) {
    struct condpair *g = shared_page();
    init_mutex(&g->m, PTHREAD_MUTEX_NORMAL, 0);
    init_cond(&g->c);
    install_usr1_without_restart();
    handled = 0;
    pid_t parent = getpid();
    pid_t pid = fork();
    if (pid == 0) {
        usleep(200000);
        kill(parent, SIGUSR1);
        usleep(300000);
        pthread_mutex_lock(&g->m);
        g->flag = 1;
        pthread_cond_signal(&g->c);
        pthread_mutex_unlock(&g->m);
        _exit(0);
    }
    pthread_mutex_lock(&g->m);
    int r = 0;
    while (!g->flag && r == 0) r = pthread_cond_wait(&g->c, &g->m);
    int flag = g->flag;
    pthread_mutex_unlock(&g->m);
    reap(pid);
    report(r == 0 && flag && handled, "wait=%s, flag=%d, handler ran=%d", err_name(r),
           flag, (int)handled);
}

static void cond_clocks_with_mutex(int shared) {
    struct condpair *g = shared_page();
    pthread_condattr_t attr;
    init_cond_mutex(&g->m, shared);
    pthread_condattr_init(&attr);
    pthread_condattr_setpshared(&attr, PTHREAD_PROCESS_SHARED);
    pthread_condattr_setclock(&attr, CLOCK_MONOTONIC);
    pthread_cond_init(&g->c, &attr);
    pthread_condattr_destroy(&attr);
    pthread_mutex_lock(&g->m);
    double start = now_s();
    struct timespec until = clock_after(CLOCK_MONOTONIC, 0.15);
    int monotonic = pthread_cond_timedwait(&g->c, &g->m, &until);
    double first = now_s() - start;
    start = now_s();
    until = realtime_after(0.15);
    int realtime = pthread_cond_clockwait(&g->c, &g->m, CLOCK_REALTIME, &until);
    double second = now_s() - start;
    int held = pthread_mutex_unlock(&g->m);
    report(monotonic == ETIMEDOUT && realtime == ETIMEDOUT &&
           first >= 0.1 && first < 2 && second >= 0.1 && second < 2 && held == 0,
           "monotonic=%s after %.2f s, realtime=%s after %.2f s, unlock=%s",
           err_name(monotonic), first, err_name(realtime), second, err_name(held));
}

static void cond_clocks(void) {
    cond_clocks_with_mutex(1);
}

static void cond_private_mutex_clocks(void) {
    cond_clocks_with_mutex(0);
}

struct cancel_cond {
    pthread_mutex_t mutex;
    pthread_cond_t condition;
    sem_t ready;
    int cleanup_unlock;
};

static void cond_cancel_cleanup(void *arg) {
    struct cancel_cond *c = arg;
    c->cleanup_unlock = pthread_mutex_unlock(&c->mutex);
}

static void *cond_cancel_waiter(void *arg) {
    struct cancel_cond *c = arg;
    pthread_mutex_lock(&c->mutex);
    pthread_cleanup_push(cond_cancel_cleanup, c);
    sem_post(&c->ready);
    for (;;) pthread_cond_wait(&c->condition, &c->mutex);
    pthread_cleanup_pop(1);
    return NULL;
}

static void cond_cancel_with_mutex(int shared) {
    struct cancel_cond *c = shared_page();
    init_cond_mutex(&c->mutex, shared);
    init_cond(&c->condition);
    sem_init(&c->ready, 1, 0);
    c->cleanup_unlock = -1;
    pthread_t waiter;
    int created = pthread_create(&waiter, NULL, cond_cancel_waiter, c);
    if (created) {
        report(0, "pthread_create: %s", err_name(created));
        return;
    }
    sem_wait(&c->ready);
    pthread_mutex_lock(&c->mutex);
    int cancelled = pthread_cancel(waiter);
    usleep(50000);
    int before_unlock = c->cleanup_unlock;
    pthread_mutex_unlock(&c->mutex);
    void *result = NULL;
    int joined = pthread_join(waiter, &result);
    report(!cancelled && !joined && result == PTHREAD_CANCELED &&
           before_unlock == -1 && c->cleanup_unlock == 0,
           "cancel=%s, cleanup before release=%d, cleanup unlock=%s",
           err_name(cancelled), before_unlock, err_name(c->cleanup_unlock));
}

static void cond_cancel(void) {
    cond_cancel_with_mutex(1);
}

static void cond_private_mutex_cancel(void) {
    cond_cancel_with_mutex(0);
}

static void spin_exclusion(void) {
    pthread_spinlock_t *lock = shared_page();
    int status = pthread_spin_init(lock, PTHREAD_PROCESS_SHARED);
    if (status != 0) {
        report(0, "spin init: %s", err_name(status));
        return;
    }
    pthread_spin_lock(lock);
    int busy[2];
    pipe(busy);
    pid_t pid = fork();
    if (pid == 0) {
        close(busy[0]);
        if (pthread_spin_trylock(lock) != EBUSY || write(busy[1], "x", 1) != 1) _exit(2);
        if (pthread_spin_lock(lock) != 0) _exit(3);
        _exit(pthread_spin_unlock(lock) != 0);
    }
    close(busy[1]);
    char byte;
    int excluded = read(busy[0], &byte, 1) == 1;
    close(busy[0]);
    int released = pthread_spin_unlock(lock);
    int child = pid > 0 ? reap(pid) : -1;
    int destroyed = pthread_spin_destroy(lock);
    report(excluded && !released && child == 0 && !destroyed,
           "excluded=%d, release=%s, child status=0x%x, destroy=%s",
           excluded, err_name(released), child, err_name(destroyed));
}

/* pthread_rwlock_timedrdlock wakes when a writer in another process unlocks. */
static void rwlock_wakeup(void) {
    pthread_rwlock_t *rw = shared_page();
    pthread_rwlockattr_t a;
    pthread_rwlockattr_init(&a);
    pthread_rwlockattr_setpshared(&a, PTHREAD_PROCESS_SHARED);
    pthread_rwlock_init(rw, &a);
    pthread_rwlock_wrlock(rw);
    pid_t pid = fork();
    if (pid == 0) {
        double t0 = now_s();
        struct timespec at = realtime_after(3.0);
        int r = pthread_rwlock_timedrdlock(rw, &at);
        double dt = now_s() - t0;
        report(r == 0 && dt < 2.0, "timedrdlock=%s after %.2f s", err_name(r), dt);
        _exit(0);
    }
    usleep(200000);
    pthread_rwlock_unlock(rw);
    reap(pid);
}

static void *barrier_thread(void *arg) {
    return (void *)(long)pthread_barrier_wait(arg);
}

/* Two processes meet at a process-shared barrier; one is the serial waiter. */
static void barrier_two_processes(void) {
    pthread_barrier_t *b = shared_page();
    pthread_barrierattr_t a;
    pthread_barrierattr_init(&a);
    pthread_barrierattr_setpshared(&a, PTHREAD_PROCESS_SHARED);
    pthread_barrier_init(b, &a, 2);
    pid_t pid = fork();
    if (pid == 0) {
        usleep(200000);
        int r = pthread_barrier_wait(b);
        _exit(r == PTHREAD_BARRIER_SERIAL_THREAD ? 1 : r == 0 ? 0 : 2);
    }
    int mine = pthread_barrier_wait(b);
    int st = reap(pid);
    int theirs = WIFEXITED(st) ? WEXITSTATUS(st) : 3;
    int serial = (mine == PTHREAD_BARRIER_SERIAL_THREAD) + (theirs == 1);
    report(serial == 1 && theirs < 2 && (mine == 0 || mine == PTHREAD_BARRIER_SERIAL_THREAD),
           "parent result %d, child status %d", mine, theirs);
}

/* Two threads of one process meet at a process-shared barrier. */
static void barrier_two_threads(void) {
    pthread_barrier_t *b = shared_page();
    pthread_barrierattr_t a;
    pthread_barrierattr_init(&a);
    pthread_barrierattr_setpshared(&a, PTHREAD_PROCESS_SHARED);
    pthread_barrier_init(b, &a, 2);
    pthread_t t;
    pthread_create(&t, NULL, barrier_thread, b);
    int mine = pthread_barrier_wait(b);
    void *theirs;
    pthread_join(t, &theirs);
    int serial = (mine == PTHREAD_BARRIER_SERIAL_THREAD)
        + ((long)theirs == PTHREAD_BARRIER_SERIAL_THREAD);
    int ok = (mine == 0 || mine == PTHREAD_BARRIER_SERIAL_THREAD)
        && ((long)theirs == 0 || (long)theirs == PTHREAD_BARRIER_SERIAL_THREAD)
        && serial == 1;
    report(ok, "results %d and %ld", mine, (long)theirs);
}

/* ── Driver ─────────────────────────────────────────────────────────── */

struct test_case { const char *name; void (*run)(void); int deadline_s; };

static const struct test_case cases[] = {
    { "sem-pshared-wakeup", sem_pshared_wakeup, 10 },
    { "sem-open-wakeup", sem_open_wakeup, 10 },
    { "sem-binary-one-holder", sem_binary_one_holder, 20 },
    { "sem-lock-counter", sem_lock_counter, 60 },
    { "sem-clocks", sem_clocks, 10 },
    { "sem-open-lifetime", sem_open_lifetime, 10 },
    { "sem-file-alias", sem_file_alias, 10 },
    { "sem-signal-restart", sem_signal_restart, 10 },
    { "sem-cancel-wait", sem_cancel_wait, 10 },
    { "sem-retire-wait", sem_retire_wait, 10 },
    { "sem-operation-cost", sem_operation_cost, 30 },
    { "mutex-thread-exclusion", mutex_thread_exclusion, 10 },
    { "mutex-errorcheck-foreign-unlock", mutex_errorcheck_foreign_unlock, 10 },
    { "mutex-owner-exit-stalled", mutex_owner_exit_stalled, 10 },
    { "robust-mutex-owner-exit", robust_owner_exit, 10 },
    { "robust-mutex-thread-exit", robust_thread_exit, 10 },
    { "robust-mutex-exec", robust_exec, 15 },
    { "mutex-timedlock-deadline", mutex_timedlock_deadline, 10 },
    { "mutex-handoff", mutex_handoff, 10 },
    { "mutex-lock-signal-no-eintr", mutex_lock_signal_no_eintr, 10 },
    { "mutex-lock-counter", mutex_lock_counter, 60 },
    { "cond-wait-wakeup", cond_wait_wakeup, 10 },
    { "cond-wait-signal-resumes", cond_wait_signal_resumes, 10 },
    { "cond-timedwait-wakeup", cond_timedwait_wakeup, 10 },
    { "cond-two-thread-broadcast", cond_two_thread_broadcast, 10 },
    { "cond-clocks", cond_clocks, 10 },
    { "cond-cancel-reacquires", cond_cancel, 10 },
    { "cond-private-mutex-broadcast", cond_private_mutex_broadcast, 10 },
    { "cond-private-mutex-clocks", cond_private_mutex_clocks, 10 },
    { "cond-private-mutex-cancel", cond_private_mutex_cancel, 10 },
    { "spin-exclusion", spin_exclusion, 10 },
    { "rwlock-wakeup", rwlock_wakeup, 10 },
    { "barrier-two-processes", barrier_two_processes, 10 },
    { "barrier-two-threads", barrier_two_threads, 10 },
};

/* Run one case in a child; report a hang or a crash as a divergence. */
static void run_case(const struct test_case *c) {
    current_case = c->name;
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        c->run();
        fflush(stdout);
        _exit(0);
    }
    double deadline = now_s() + c->deadline_s;
    int status = 0;
    for (;;) {
        pid_t r = waitpid(pid, &status, WNOHANG);
        if (r == pid) break;
        if (r < 0 && errno != EINTR) {
            report(0, "waitpid failed: %s", strerror(errno));
            return;
        }
        if (now_s() > deadline) {
            kill(pid, SIGKILL);
            reap(pid);
            report(0, "did not finish within %d s", c->deadline_s);
            return;
        }
        usleep(20000);
    }
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        report(0, "case process ended abnormally (status 0x%x)", status);
    }
}

int main(int argc, char **argv) {
    if (argc == 4 && strcmp(argv[1], "exec-target") == 0) {
        sem_t sem;
        if (sem_init(&sem, 1, 1) != 0 || sem_trywait(&sem) != 0 || sem_destroy(&sem) != 0)
            return 1;
        char byte;
        return write(atoi(argv[2]), "x", 1) != 1 || read(atoi(argv[3]), &byte, 1) != 1;
    }
    for (size_t i = 0; i < sizeof cases / sizeof cases[0]; i++) {
        if (argc > 1 && strcmp(argv[1], cases[i].name) != 0 &&
            !(strcmp(argv[1], "semaphores") == 0 && strncmp(cases[i].name, "sem-", 4) == 0))
            continue;
        run_case(&cases[i]);
    }
    printf("PSYNC_SEMANTICS_DONE\n");
    return 0;
}
