#ifndef CONTINUATION_LIBRARY_H
#define CONTINUATION_LIBRARY_H

extern "C" {
#include "continuation.h"

typedef int (*step_fn)(int);
typedef int (*each_fn)(step_fn, int);
typedef long long (*wide_fn)(double, long long, float);
typedef void (*suspend_fn)(void);

int program_step(int);

int library_each(step_fn, int);
int library_each_by_name(int);
int library_suspend(suspend_fn, int);
int library_through(each_fn, step_fn, int);
int library_reference(step_fn);
int library_unwind(step_fn, int);
long long library_wide(wide_fn);
}

#endif
