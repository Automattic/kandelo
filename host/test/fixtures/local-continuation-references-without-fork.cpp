// local-continuation-references.cpp for a program that cannot fork: only its
// continuations make it need wasm-fork-instrument. The main thread and then a
// pthread, whose instance has its own reference tables and resume table, each
// suspend holding the references.
#define WITHOUT_FORK
#include "local-continuation-references.cpp"
