/* A procedural macro library as rustc loads it: a list of functions with the
 * interface of proc_macro::bridge. It uses only libc functions that the
 * wrapper has, so that the test needs no libc.so. */
#include <stdbool.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

struct buffer {
    char *data;
    size_t len, capacity;
    struct buffer (*reserve)(struct buffer, size_t);
    void (*drop)(struct buffer);
};
struct config {
    struct buffer input;
    struct { struct buffer (*call)(void *, struct buffer); void *env; } dispatch;
    bool force_show_panics;
};

static struct buffer reserve(struct buffer b, size_t more)
{
    b.data = realloc(b.data, b.capacity = b.len + more);
    return b;
}
static void drop(struct buffer b) { free(b.data); }

/* How many macros run in this thread: a library keeps such state. */
static _Thread_local int running;

/* Ask the compiler about the input, and return its answer between brackets. */
static struct buffer ask(struct config c)
{
    if (running++) abort();
    write(STDOUT_FILENO, "macro: ", 7);
    write(STDOUT_FILENO, c.input.data, c.input.len);
    write(STDOUT_FILENO, "\n", 1);
    struct buffer reply = c.dispatch.call(c.dispatch.env, c.input);
    struct buffer out = { malloc(reply.len + 2), reply.len + 2, reply.len + 2, reserve, drop };
    out.data[0] = '[';
    memcpy(out.data + 1, reply.data, reply.len);
    out.data[reply.len + 1] = ']';
    reply.drop(reply);
    running--;
    return out;
}

/* Return the input. */
static struct buffer same(struct config c) { return c.input; }

typedef struct buffer macro(struct config);
static macro *const list[] = { ask, same };
const struct { macro *const *first; size_t count; } test_macros = { list, 2 };
