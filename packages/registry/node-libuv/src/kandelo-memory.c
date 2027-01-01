/* SPDX-License-Identifier: MIT
 * Current RSS is the caller's /proc/self/status VmRSS line, in bytes.
 * A live ordinary guest has no page table, so the kernel writes "0 kB"
 * and this function returns success 0. The literal "unavailable" still
 * returns UV_ENOSYS without writing. The linear reservation is not
 * residency. Grouped memory reports N kB. Peak RSS stays on uv_getrusage
 * and is not read here. Total and free memory are sysinfo's: the
 * computer's where the host knows it, and otherwise the memory that the
 * computer's programs may have together.
 */
#include "uv.h"
#include "internal.h"

#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/sysinfo.h>

static int parse_vm_rss(const char* value, size_t* rss) {
  unsigned long long kib = 0;

  while (*value == ' ' || *value == '\t')
    value++;
  if (strncmp(value, "unavailable", 11) == 0) {
    value += 11;
    while (*value == ' ' || *value == '\t')
      value++;
    if (*value != '\n' && *value != '\0')
      return UV_EIO;
    return UV_ENOSYS;
  }
  if (*value < '0' || *value > '9')
    return UV_EIO;
  while (*value >= '0' && *value <= '9') {
    kib = kib * 10ull + (unsigned long long) (*value - '0');
    if (kib > (unsigned long long) (SIZE_MAX / 1024))
      return UV_EIO;
    value++;
  }
  if (*value != ' ' && *value != '\t')
    return UV_EIO;
  while (*value == ' ' || *value == '\t')
    value++;
  if (strncmp(value, "kB", 2) != 0)
    return UV_EIO;
  value += 2;
  while (*value == ' ' || *value == '\t')
    value++;
  if (*value != '\n' && *value != '\0')
    return UV_EIO;
  *rss = (size_t) kib * 1024;
  return 0;
}

int uv_resident_set_memory(size_t* rss) {
  int attempt;

  if (rss == NULL)
    return UV_EINVAL;
  for (attempt = 0; attempt < 128; attempt++) {
    FILE* status;
    char line[128];
    int saw_rss = 0;
    int interrupted = 0;

    errno = 0;
    status = fopen("/proc/self/status", "r");
    if (status == NULL) {
      if (errno == EINTR)
        continue;
      if (errno == EAGAIN)
        return UV_EAGAIN;
      return UV_EIO;
    }
    while (errno = 0, fgets(line, sizeof(line), status) != NULL) {
      char* newline;
      size_t measured = 0;
      int parsed;

      if (strncmp(line, "VmRSS:", 6) != 0)
        continue;
      saw_rss = 1;
      newline = strchr(line, '\n');
      if (newline == NULL) {
        fclose(status);
        return UV_EIO;
      }
      parsed = parse_vm_rss(line + 6, &measured);
      fclose(status);
      if (parsed == 0)
        *rss = measured;
      return parsed;
    }
    if (errno == EINTR)
      interrupted = 1;
    else if (ferror(status)) {
      int error = errno;
      fclose(status);
      if (error == EINTR)
        continue;
      if (error == EAGAIN)
        return UV_EAGAIN;
      return UV_EIO;
    }
    fclose(status);
    if (interrupted)
      continue;
    if (!saw_rss)
      return UV_EIO;
  }
  return UV_EINTR;
}

uint64_t uv_get_free_memory(void) {
  struct sysinfo info;

  /* libuv defines zero as unknown. */
  if (sysinfo(&info) != 0)
    return 0;
  return (uint64_t) info.freeram * info.mem_unit;
}

uint64_t uv_get_total_memory(void) {
  struct sysinfo info;

  if (sysinfo(&info) != 0)
    return 0;
  return (uint64_t) info.totalram * info.mem_unit;
}

uint64_t uv_get_constrained_memory(void) {
  /* The complete upstream helper queries the guest's actual OS limits. */
  return uv__get_rlimit_max_memory();
}

uint64_t uv_get_available_memory(void) {
  return uv_get_free_memory();
}
