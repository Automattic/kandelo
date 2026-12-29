/* A program compiled without -fPIC, as most are, that uses a library's
 * variables and the addresses of its functions. It must print the same as when
 * the library is linked statically. */
#include <pthread.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>
#include "plain.h"

int plain_user(void);

/* Addresses in initialized data. */
static int *counter = &plain_counter;
static const char **second = &plain_names[1];
static int (*volatile twice)(int) = plain_double;

static void *in_thread(void *argument)
{
    (void)argument;
    plain_counter += 100;
    return (void *)(long)twice(plain_bump());
}

int main(void)
{
    int (*volatile address)(int) = plain_double;
    printf("initial: %d %d %s\n", plain_events, plain_counter, *second);
    printf("a library's constructor: %d\n", plain_early);
    printf("a relative pointer: %d\n", plain_near());
    plain_bump();
    plain_counter += 8;
    printf("shared: %d %d %d %d\n", plain_counter, *plain_where, plain_counter_alias, plain_bump());
    printf("one variable: %d %d %d %d\n", plain_where == counter, plain_where == plain_address(),
           plain_where == &plain_counter, plain_where == &plain_counter_alias);
    printf("one function: %d %d, %d %d\n", address == twice, address == plain_double_address(),
           address(4), plain_double(5));
    printf("another library: %d\n", plain_user());
    printf("jump: %d\n", plain_jump(9));

    pthread_t thread;
    void *result;
    pthread_create(&thread, 0, in_thread, 0);
    pthread_join(thread, &result);
    printf("thread: %ld %d\n", (long)result, *plain_address());
    fflush(stdout);

    pid_t child = fork();
    if (!child) _exit(plain_bump() == 153 && plain_counter == 153 && address(8) == 16 ? 7 : 1);
    int status;
    waitpid(child, &status, 0);
    printf("fork: %d %d\n", WEXITSTATUS(status), plain_counter);
    return 0;
}
