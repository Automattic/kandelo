/* Say "ready", then wait for a byte on stdin and exit. */
#include <unistd.h>

int main(void) {
  char byte;
  if (write(1, "ready\n", 6) != 6) return 1;
  return read(0, &byte, 1) == 1 ? 0 : 1;
}
