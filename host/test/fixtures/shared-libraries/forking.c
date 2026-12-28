/* Registers handlers with pthread_atfork() when it is loaded. */
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

static void say(const char *text)
{
    if (getenv("FORKING_QUIET")) return;
    puts(text);
    fflush(stdout);
}
static void prepare(void) { say("library: before fork"); }
static void parent(void) { say("library: in the parent"); }
static void child(void) { say("library: in the child"); }
__attribute__((constructor)) static void enter(void) { pthread_atfork(prepare, parent, child); }
