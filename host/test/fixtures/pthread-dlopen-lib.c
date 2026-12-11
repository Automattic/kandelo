static int calls = 40;

int next_call(void) {
    return ++calls;
}

static _Thread_local volatile int initial = 7;

int read_tls(void) {
    return initial;
}
