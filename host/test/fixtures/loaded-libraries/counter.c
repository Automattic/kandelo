/* libcounter.so: the library another library depends on. */
int counter = 5;
_Thread_local int calls;

int counter_next(void)
{
    ++calls;
    return ++counter;
}

int counter_calls(void) { return calls; }
