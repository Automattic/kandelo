/*
 * Becomes the DRM master of /dev/dri/card0 by opening it first, drops
 * master with DRM_IOCTL_DROP_MASTER, and keeps running for a while with
 * no flip pending (Rust GPU slice 6 Task 8 review minor 3): the pane's
 * master slot must clear at the drop, not at exit.
 */
#include <fcntl.h>
#include <stdio.h>
#include <sys/ioctl.h>
#include <time.h>
#include <unistd.h>

#define DRM_IOCTL_DROP_MASTER 0x0000641fu

static void pause_ms(long ms) {
  struct timespec t = { ms / 1000, (ms % 1000) * 1000000L };
  nanosleep(&t, NULL);
}

int main(void) {
  int fd = open("/dev/dri/card0", O_RDWR | O_CLOEXEC);
  if (fd < 0) { perror("open card0"); return 1; }
  printf("master\n");
  fflush(stdout);
  pause_ms(400);
  if (ioctl(fd, DRM_IOCTL_DROP_MASTER, 0) != 0) { perror("DROP_MASTER"); return 1; }
  printf("dropped\n");
  fflush(stdout);
  pause_ms(1000);
  close(fd);
  return 0;
}
