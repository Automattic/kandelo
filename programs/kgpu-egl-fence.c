/*
 * kgpu-egl-fence: an EGL native fence of the Rust GL driver as a POSIX
 * sync_file (Rust GPU slice 5 Task 5, ruling G8).
 *
 * It makes a 16x8 pbuffer current, clears it, and makes an
 * EGL_SYNC_NATIVE_FENCE_ANDROID sync, which flushes the clear and exports
 * the kgpu fence of that submission. It then duplicates the fence's fd
 * (eglDupNativeFenceFDANDROID) and, through plain POSIX calls on that fd:
 *
 * - reads SYNC_IOC_FILE_INFO, printing `driver <name> timeline <name>`;
 * - poll()s it with a 0 timeout, printing `poll0 <ready>`: 0 while the GPU
 *   still has the clear (the Node test's WebGL double holds its fences);
 * - poll()s it with no timeout, printing `poll <ready>`: 1 once the
 *   submission retired.
 *
 * Then eglGetSyncAttribKHR reports `status signaled`, eglClientWaitSyncKHR
 * answers `wait satisfied` and eglWaitSyncKHR succeeds. A plain
 * EGL_SYNC_FENCE on a second clear, waited for with a 1 ms limit, may
 * answer satisfied or expired, and then satisfies a wait without one. The
 * program prints `fence ok` after tearing everything down.
 *
 * WHY it exists: the fence crosses from the GPU's completion through the
 * kernel's fence, sync_file and poll() machinery into an ordinary
 * descriptor, with no kgpu-specific call on the program's side.
 * host/node/test/kgpu-host.test.ts runs it on Node.
 */
#define EGL_EGLEXT_PROTOTYPES 1
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <linux/sync_file.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

static int egl_fail(const char *call) {
  printf("kgpu-egl-fence: %s failed: 0x%x\n", call, (unsigned)eglGetError());
  return 1;
}

static int sys_fail(const char *call) {
  printf("kgpu-egl-fence: %s failed\n", call);
  perror(call);
  return 1;
}

static int ready(int fd, int timeout_ms) {
  struct pollfd pfd = {.fd = fd, .events = POLLIN};
  int r = poll(&pfd, 1, timeout_ms);
  if (r < 0) return -1;
  return r == 1 && (pfd.revents & POLLIN) ? 1 : 0;
}

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);

  EGLDisplay dpy = eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, NULL);
  if (dpy == EGL_NO_DISPLAY) return egl_fail("eglGetPlatformDisplay");
  if (!eglInitialize(dpy, NULL, NULL)) return egl_fail("eglInitialize");
  const char *extensions = eglQueryString(dpy, EGL_EXTENSIONS);
  if (!extensions || !strstr(extensions, "EGL_ANDROID_native_fence_sync") ||
      !strstr(extensions, "EGL_KHR_fence_sync") || !strstr(extensions, "EGL_KHR_wait_sync")) {
    printf("kgpu-egl-fence: sync extensions missing: %s\n", extensions ? extensions : "(null)");
    return 1;
  }

  const EGLint config_attribs[] = {
      EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
      EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8, EGL_NONE,
  };
  EGLConfig config;
  EGLint configs = 0;
  if (!eglChooseConfig(dpy, config_attribs, &config, 1, &configs) || configs < 1) return egl_fail("eglChooseConfig");
  const EGLint surface_attribs[] = {EGL_WIDTH, 16, EGL_HEIGHT, 8, EGL_NONE};
  EGLSurface surface = eglCreatePbufferSurface(dpy, config, surface_attribs);
  if (surface == EGL_NO_SURFACE) return egl_fail("eglCreatePbufferSurface");
  const EGLint context_attribs[] = {EGL_CONTEXT_MAJOR_VERSION, 2, EGL_NONE};
  EGLContext context = eglCreateContext(dpy, config, EGL_NO_CONTEXT, context_attribs);
  if (context == EGL_NO_CONTEXT) return egl_fail("eglCreateContext");
  if (!eglMakeCurrent(dpy, surface, surface, context)) return egl_fail("eglMakeCurrent");

  glClearColor(0.2f, 0.4f, 0.6f, 1.0f);
  glClear(GL_COLOR_BUFFER_BIT);

  const EGLint native_attribs[] = {EGL_SYNC_NATIVE_FENCE_FD_ANDROID, EGL_NO_NATIVE_FENCE_FD_ANDROID, EGL_NONE};
  EGLSyncKHR native = eglCreateSyncKHR(dpy, EGL_SYNC_NATIVE_FENCE_ANDROID, native_attribs);
  if (native == EGL_NO_SYNC_KHR) return egl_fail("eglCreateSyncKHR");
  int fd = eglDupNativeFenceFDANDROID(dpy, native);
  if (fd < 0) return egl_fail("eglDupNativeFenceFDANDROID");

  struct sync_fence_info fence;
  memset(&fence, 0, sizeof fence);
  struct sync_file_info info;
  memset(&info, 0, sizeof info);
  info.num_fences = 1;
  info.sync_fence_info = (uint64_t)(uintptr_t)&fence;
  if (ioctl(fd, SYNC_IOC_FILE_INFO, &info) != 0) return sys_fail("SYNC_IOC_FILE_INFO");
  printf("driver %s timeline %s\n", fence.driver_name, fence.obj_name);

  printf("poll0 %d\n", ready(fd, 0));
  int after = ready(fd, -1);
  if (after < 0) return sys_fail("poll");
  printf("poll %d\n", after);

  EGLint status = 0;
  if (!eglGetSyncAttribKHR(dpy, native, EGL_SYNC_STATUS_KHR, &status)) return egl_fail("eglGetSyncAttribKHR");
  printf("status %s\n", status == EGL_SIGNALED_KHR ? "signaled" : "unsignaled");
  EGLint waited = eglClientWaitSyncKHR(dpy, native, 0, EGL_FOREVER_KHR);
  printf("wait %s\n", waited == EGL_CONDITION_SATISFIED_KHR ? "satisfied" : "other");
  if (eglWaitSyncKHR(dpy, native, 0) != EGL_TRUE) return egl_fail("eglWaitSyncKHR");

  /* A plain fence on new work, waited for with a 1 ms limit: either answer
   * is right, but not an error. */
  glClear(GL_COLOR_BUFFER_BIT);
  EGLSync plain = eglCreateSync(dpy, EGL_SYNC_FENCE, NULL);
  if (plain == EGL_NO_SYNC) return egl_fail("eglCreateSync");
  EGLint brief = eglClientWaitSync(dpy, plain, EGL_SYNC_FLUSH_COMMANDS_BIT, 1000000);
  if (brief != EGL_CONDITION_SATISFIED && brief != EGL_TIMEOUT_EXPIRED) return egl_fail("eglClientWaitSync");
  if (eglClientWaitSync(dpy, plain, 0, EGL_FOREVER) != EGL_CONDITION_SATISFIED) return egl_fail("eglClientWaitSync");

  if (close(fd) != 0) return sys_fail("close");
  if (!eglDestroySync(dpy, plain)) return egl_fail("eglDestroySync");
  if (!eglDestroySyncKHR(dpy, native)) return egl_fail("eglDestroySyncKHR");
  if (!eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT)) return egl_fail("eglMakeCurrent");
  if (!eglDestroyContext(dpy, context)) return egl_fail("eglDestroyContext");
  if (!eglDestroySurface(dpy, surface)) return egl_fail("eglDestroySurface");
  if (!eglTerminate(dpy)) return egl_fail("eglTerminate");
  printf("fence ok\n");
  return 0;
}
