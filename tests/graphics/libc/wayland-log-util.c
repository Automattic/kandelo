/* Same unmodified upstream utility TU + appended platform adapter as recipe. */
#define wl_log _kandelo_upstream_wl_log
#include KANDELO_WAYLAND_UTIL_SOURCE
#undef wl_log
#include <assert.h>
unsigned kandelo_log_allocations,kandelo_log_deny;
static void *kandelo_log_calloc(size_t n,size_t bytes){
    if(kandelo_log_deny){errno=ENOMEM;return NULL;}
    void *p=calloc(n,bytes);if(p)kandelo_log_allocations++;return p;
}
static void *kandelo_log_malloc(size_t bytes){
    if(kandelo_log_deny){errno=ENOMEM;return NULL;}
    void *p=malloc(bytes);if(p)kandelo_log_allocations++;return p;
}
static void kandelo_log_free(void *p){if(p){assert(kandelo_log_allocations);kandelo_log_allocations--;}free(p);}
#undef calloc
#define calloc kandelo_log_calloc
#define malloc kandelo_log_malloc
#define free kandelo_log_free
#include "wayland-owned-log.inc"
