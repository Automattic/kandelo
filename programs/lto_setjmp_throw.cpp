// setjmp/longjmp and C++ exceptions in a program built with link-time
// optimization (host/node/test/sdk-lto.test.ts). scripts/build-programs.sh builds
// this file with -flto=thin, as CMake's -DCMake_BUILD_LTO=ON builds CMake.
// Code is then generated at the link, so the SDK must give wasm-ld the code
// generator options its compiles use: without them setjmp is an undefined
// symbol and a throw ends the program instead of reaching its catch.
//
// Expected output on PASS:
//   PASS lto_setjmp_throw
#include <csetjmp>
#include <cstdio>
#include <stdexcept>
#include <string_view>

static std::jmp_buf env;

__attribute__((noinline)) static void jump(int value) {
    if (value) std::longjmp(env, value + 6);
}

__attribute__((noinline)) static void fail(int value) {
    if (value) throw std::runtime_error("thrown");
}

int main(int argc, char**) {
    int failures = 0;

    int value = setjmp(env);
    if (value == 0) jump(argc);
    if (value != argc + 6) {
        std::printf("FAIL longjmp returned %d\n", value);
        failures++;
    }

    try {
        fail(argc);
        std::printf("FAIL no exception\n");
        failures++;
    } catch (const std::exception& error) {
        if (std::string_view(error.what()) != "thrown") {
            std::printf("FAIL caught %s\n", error.what());
            failures++;
        }
    }

    if (failures) return 1;
    std::printf("PASS lto_setjmp_throw\n");
    return 0;
}
