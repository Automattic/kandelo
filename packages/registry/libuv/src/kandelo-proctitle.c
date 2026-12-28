/* SPDX-License-Identifier: MIT
 * Kandelo's half of upstream src/unix/proctitle.c. Upstream keeps the title
 * in the argument storage uv_setup_args copies, and asks each platform to
 * publish it. Kandelo publishes it as the calling thread's name with
 * prctl(PR_SET_NAME), which the kernel shows as /proc/<pid>/comm and which
 * keeps its first 15 bytes, as upstream's linux.c does. /proc/<pid>/cmdline
 * still shows the arguments the process was started with: the kernel keeps
 * them, and does not read the program's argument memory again.
 *
 * WHY C: this is a libuv platform source compiled into upstream libuv.
 */
#include "uv.h"
#include "internal.h"

#include <sys/prctl.h>

void uv__set_process_title(const char* title) {
  prctl(PR_SET_NAME, title);
}
