/* Opens libtop.so at run time. It is not linked against either library. */
#include <dlfcn.h>
#include <fcntl.h>
#include <pthread.h>
#include <semaphore.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

int program_value = 3;
int program_hook(int value) { return value; }
int program_early(void) { return 0; }

int main(void)
{
    void *handle = dlopen("libtop.so.1", RTLD_NOW);
    if (!handle) {
        printf("dlopen: %s\n", dlerror());
        return 1;
    }
    int (*compute)(int) = (int (*)(int))dlsym(handle, "top_compute");
    printf("program-c compute=%d\n", compute ? compute(3) : -1);
    /* Keep the C library functions the libraries need in this program. */
    pthread_t thread;
    sem_t semaphore;
    return compute ? 0 : fork() + open("/", O_RDONLY) + (int)strlen(strcat((char[8]){0}, "x")) +
        wait(0) + (int)waitpid(-1, 0, 0) + pthread_create(&thread, 0, 0, 0) + pthread_detach(thread) +
        sem_init(&semaphore, 0, 0) + sem_post(&semaphore) + sem_wait(&semaphore);
}
