/*
 * old-stack-gl-context: create an OpenGL ES 2 context through the SDK
 * sysroot's EGL and GLESv2 (the old GL stack) on a GBM display, for
 * host/test/dri-kms-gl-attach-ordering.test.ts. On a kgpu display machine
 * the kernel refuses old-stack GL contexts with ENODEV (Rust GPU slice 5
 * ruling G1), so eglCreateContext fails there. Prints `display ok`, then
 * `context ok` or `context refused 0x<eglGetError> errno <errno>`, then
 * the `/dev/kmsg` records that name the refusal.
 */
#include <EGL/egl.h>
#include <errno.h>
#include <fcntl.h>
#include <gbm.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { fprintf(stderr, "failed: %s\n", #x); return 1; } } while (0)

int main(void) {
    int fd = open("/dev/dri/card0", O_RDWR);
    CHECK(fd >= 0);
    struct gbm_device *device = gbm_create_device(fd);
    CHECK(device);
    EGLDisplay display = eglGetDisplay((EGLNativeDisplayType)device);
    CHECK(display != EGL_NO_DISPLAY);
    CHECK(eglInitialize(display, NULL, NULL));
    EGLConfig config;
    EGLint count;
    const EGLint attributes[] = { EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_NONE };
    CHECK(eglChooseConfig(display, attributes, &config, 1, &count) && count == 1);
    printf("display ok\n");
    const EGLint context_attributes[] = { EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE };
    errno = 0;
    EGLContext context = eglCreateContext(display, config, EGL_NO_CONTEXT, context_attributes);
    int error = errno;
    if (context != EGL_NO_CONTEXT) {
        printf("context ok\n");
        eglDestroyContext(display, context);
    } else {
        printf("context refused 0x%x errno %d\n", eglGetError(), error);
    }
    fflush(stdout);
    int log = open("/dev/kmsg", O_RDONLY | O_NONBLOCK);
    if (log >= 0) {
        char record[1024];
        ssize_t n;
        while ((n = read(log, record, sizeof record - 1)) > 0) {
            record[n] = 0;
            if (strstr(record, "old-stack GL")) printf("kmsg %s", record);
        }
        close(log);
    } else {
        printf("kmsg unavailable %d\n", errno);
    }
    eglTerminate(display);
    gbm_device_destroy(device);
    close(fd);
    return 0;
}
