/* Registers a handler with atexit() when it is loaded. */
#include <stdio.h>
#include <stdlib.h>

static const char *when = "handler ran at exit";
static void leave(void) { puts(when); }
void leaving_when(const char *text) { when = text; }
__attribute__((constructor)) static void enter(void) { atexit(leave); }
