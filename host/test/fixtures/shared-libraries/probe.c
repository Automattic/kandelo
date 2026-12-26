/* A configure check: Autoconf and CMake ask whether a library has a function
 * by declaring it so, whatever its type. */
char one_value_plus();
int probe(void) { return one_value_plus(); }
