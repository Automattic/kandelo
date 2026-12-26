#ifndef KANDELO_DESKTOP_RUNTIME_PATH_H
#define KANDELO_DESKTOP_RUNTIME_PATH_H

#include <errno.h>
#include <stdio.h>
#include <stdlib.h>

/* Packaged sessions set XDG_RUNTIME_DIR. Standalone clients and compositor
 * fixtures started without a session share the legacy scratch location. */
#define KANDELO_DESKTOP_RUNTIME_FALLBACK "/tmp"

static inline int desktop_runtime_path(char *path, size_t size, const char *name)
{
    const char *runtime = getenv("XDG_RUNTIME_DIR");
    if (!runtime || !*runtime) runtime = KANDELO_DESKTOP_RUNTIME_FALLBACK;
    int length = snprintf(path, size, "%s/%s", runtime, name);
    if (length < 0 || (size_t)length >= size) {
        errno = ENAMETOOLONG;
        return -1;
    }
    return 0;
}

static inline int kwlctl_socket_path(char *path, size_t size)
{
    const char *override_path = getenv("KWLCTL_SOCKET");
    if (!override_path || !*override_path)
        return desktop_runtime_path(path, size, "kwlctl-0");
    int length = snprintf(path, size, "%s", override_path);
    if (length < 0 || (size_t)length >= size) {
        errno = ENAMETOOLONG;
        return -1;
    }
    return 0;
}

#endif
