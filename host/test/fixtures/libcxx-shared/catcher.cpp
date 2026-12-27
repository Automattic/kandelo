// Catches an exception of library.cpp, which it finds as a plugin does.
#include <dlfcn.h>
#include <iostream>
#include <stdexcept>

extern "C" int run(void)
{
    void *library = dlopen("/usr/lib/library.so", RTLD_NOW);
    auto throw_error = library ? (void (*)())dlsym(library, "throw_error") : nullptr;
    if (!throw_error) return 1;
    try {
        throw_error();
    } catch (const std::logic_error &error) {
        std::cout << "caught: " << error.what() << std::endl;
        return 42;
    }
    return 2;
}
