// A C++ program with its own part of the C++ runtime, which it doesn't offer
// (it isn't linked with -rdynamic).
#include <cstdio>
#include <stdexcept>
#include <string>

extern "C" {
#define main load
#include "host.c"
#undef main
}

int main(int argc, char **argv)
{
    int result = load(argc, argv);
    try {
        throw std::runtime_error(std::string("thrown by the program"));
    } catch (const std::exception &error) {
        std::puts(error.what());
    }
    return result;
}
