#ifndef KANDELO_WAYLAND_NATIVE_ALLOCATION_DOUBLE_H
#define KANDELO_WAYLAND_NATIVE_ALLOCATION_DOUBLE_H
#include <stdlib.h>
void *kandelo_native_calloc(size_t,size_t);
#define calloc kandelo_native_calloc
#endif
