/* A shared library that the program use-counter is linked against. */
int counter_next(void) {
    static int n;
    return ++n;
}
