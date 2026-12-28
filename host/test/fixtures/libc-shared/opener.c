/* Opens libraries for the program that is linked against it. */
#include <dlfcn.h>

void *open_library(const char *path) { return dlopen(path, RTLD_NOW); }
