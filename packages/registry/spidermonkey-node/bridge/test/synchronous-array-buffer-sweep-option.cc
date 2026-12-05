#include "engine-process.h"

#include <cstdio>

// The unchanged Node original passes --no-concurrent-array-buffer-sweeping so
// collected backing stores are freed before memoryUsage() returns. This engine
// has no concurrent sweeper. The negative flag must be recognized. The
// positive flag must stay unrecognized, because accepting it would claim a
// sweeper that does not exist.

int main() {
  using v8::bridge::IsDisabledConcurrentArrayBufferSweeping;
  if (!IsDisabledConcurrentArrayBufferSweeping("--no-concurrent-array-buffer-sweeping")) {
    std::fputs("negative flag was not recognized\n", stderr);
    return 1;
  }
  if (!IsDisabledConcurrentArrayBufferSweeping("--no-concurrent_array_buffer_sweeping")) {
    std::fputs("underscore form was not recognized\n", stderr);
    return 1;
  }
  if (IsDisabledConcurrentArrayBufferSweeping("--concurrent-array-buffer-sweeping")) {
    std::fputs("positive flag was accepted\n", stderr);
    return 1;
  }
  if (IsDisabledConcurrentArrayBufferSweeping("--no-concurrent-array-buffer-sweeping=true")) {
    std::fputs("valued form was accepted\n", stderr);
    return 1;
  }
  if (IsDisabledConcurrentArrayBufferSweeping("--expose-gc")) {
    std::fputs("unrelated flag was accepted\n", stderr);
    return 1;
  }
  std::puts("pass");
  return 0;
}
