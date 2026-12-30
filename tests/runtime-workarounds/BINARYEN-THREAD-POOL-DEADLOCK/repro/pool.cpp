// Starts the pool of Binaryen's unchanged threads.cpp, as wasm-opt does.
#include "threads.h"
#include <cstdio>
#include <unistd.h>

int main() {
  std::printf("pool of %zu\n", wasm::ThreadPool::get()->size());
  std::fflush(stdout);
  _exit(0);
}
