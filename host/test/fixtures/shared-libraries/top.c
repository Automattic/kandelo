#include "top.h"
#include <stdio.h>

int top_calls;
static base_op const adder = base_add;
static int *const counter = &base_counter;
static _Thread_local int thread_value = 100;

__attribute__((constructor)) static void top_construct(void) { base_log("top"); }
__attribute__((destructor)) static void top_destroy(void) { puts("destroy top"); fflush(stdout); }

int top_compute(int value)
{
    ++top_calls;
    return base_ops[1](adder(value, 1), 10);
}
base_op top_base_add(void) { return adder; }
int top_bump_base(void) { return ++*counter; }
int top_thread_sum(void) { return ++thread_value + *base_thread_value(); }
