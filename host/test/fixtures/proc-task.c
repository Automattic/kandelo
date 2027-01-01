/* The threads of a process in /proc/<pid>/task, and naming another thread. */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <pthread.h>
#include <semaphore.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static sem_t ready, leave;
static pid_t worker_tid;

static void *worker(void *unused) {
    char link[64] = "", expected[64];
    sigset_t blocked;
    (void)unused;
    sigemptyset(&blocked);
    sigaddset(&blocked, SIGUSR1);
    pthread_sigmask(SIG_BLOCK, &blocked, 0);
    worker_tid = gettid();
    readlink("/proc/thread-self", link, sizeof link - 1);
    snprintf(expected, sizeof expected, "%d/task/%d", getpid(), worker_tid);
    printf("thread-self %s\n", strcmp(link, expected) ? link : "is the thread");
    sem_post(&ready);
    sem_wait(&leave);
    return 0;
}

static void tasks(const char *when) {
    int count = 0, known = 0;
    DIR *directory = opendir("/proc/self/task");
    if (!directory) { perror("/proc/self/task"); exit(1); }
    for (struct dirent *entry; (entry = readdir(directory));) {
        if (entry->d_name[0] == '.') continue;
        count++;
        known += atoi(entry->d_name) == getpid() || atoi(entry->d_name) == worker_tid;
    }
    closedir(directory);
    printf("%s: %d threads, %d known\n", when, count, known);
}

static void status_of(pid_t tid) {
    char path[64], line[128];
    snprintf(path, sizeof path, "/proc/self/task/%d/status", tid);
    FILE *status = fopen(path, "r");
    if (!status) { perror(path); exit(1); }
    while (fgets(line, sizeof line, status))
        if (!strncmp(line, "Name", 4) || !strncmp(line, "State", 5) || !strncmp(line, "SigBlk", 6) || !strncmp(line, "Threads", 7))
            fputs(line, stdout);
    fclose(status);
}

int main(void) {
    pthread_t thread;
    char name[16];
    sem_init(&ready, 0, 0);
    sem_init(&leave, 0, 0);
    pthread_create(&thread, 0, worker, 0);
    sem_wait(&ready);
    tasks("running");

    printf("set %d\n", pthread_setname_np(thread, "a worker"));
    printf("get %d", pthread_getname_np(thread, name, sizeof name));
    printf(" '%s'\n", name);
    pthread_getname_np(pthread_self(), name, sizeof name);
    printf("leader '%s'\n", name);
    usleep(50000);  /* it waits by then */
    status_of(worker_tid);
    fflush(stdout);

    sem_post(&leave);
    pthread_join(thread, 0);
    tasks("joined");
    return 0;
}
