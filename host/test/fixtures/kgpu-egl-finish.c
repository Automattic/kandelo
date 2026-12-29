/* host/node/test/kgpu-host.test.ts `glfinish_waits_for_gpu_completion`: times
 * glFinish after a clear, and glReadPixels after another, on a pbuffer.
 *
 * GLES 2.0.25 §5.1: glFinish returns only once every earlier command has
 * completed. The test's WebGL 2 double holds each fence 200 ms, so a
 * glFinish that waits for completion takes at least that long, while a
 * readback retires as soon as the synchronous read returns (no fence).
 * Prints "finish <ms>", "readback <ms>" and "finish ok". */
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <stdint.h>
#include <stdio.h>
#include <time.h>

static double now_ms(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static int egl_fail(const char *call) {
  printf("kgpu-egl-finish: %s failed: 0x%x\n", call, (unsigned)eglGetError());
  return 1;
}

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);
  EGLDisplay dpy = eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, NULL);
  if (dpy == EGL_NO_DISPLAY) return egl_fail("eglGetPlatformDisplay");
  if (!eglInitialize(dpy, NULL, NULL)) return egl_fail("eglInitialize");
  const EGLint config_attribs[] = {
      EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
      EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8, EGL_NONE,
  };
  EGLConfig config;
  EGLint configs = 0;
  if (!eglChooseConfig(dpy, config_attribs, &config, 1, &configs) || configs < 1) return egl_fail("eglChooseConfig");
  const EGLint surface_attribs[] = {EGL_WIDTH, 4, EGL_HEIGHT, 4, EGL_NONE};
  EGLSurface surface = eglCreatePbufferSurface(dpy, config, surface_attribs);
  if (surface == EGL_NO_SURFACE) return egl_fail("eglCreatePbufferSurface");
  const EGLint context_attribs[] = {EGL_CONTEXT_MAJOR_VERSION, 2, EGL_NONE};
  EGLContext context = eglCreateContext(dpy, config, EGL_NO_CONTEXT, context_attribs);
  if (context == EGL_NO_CONTEXT) return egl_fail("eglCreateContext");
  if (!eglMakeCurrent(dpy, surface, surface, context)) return egl_fail("eglMakeCurrent");

  glClearColor(0.2f, 0.4f, 0.6f, 1.0f);
  glClear(GL_COLOR_BUFFER_BIT);
  double start = now_ms();
  glFinish();
  printf("finish %d\n", (int)(now_ms() - start));

  uint8_t pixel[4] = {0};
  glClear(GL_COLOR_BUFFER_BIT);
  start = now_ms();
  glReadPixels(0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, pixel);
  printf("readback %d\n", (int)(now_ms() - start));
  if (glGetError() != GL_NO_ERROR || pixel[0] != 51 || pixel[2] != 153) {
    printf("kgpu-egl-finish: readback %u %u %u %u\n", pixel[0], pixel[1], pixel[2], pixel[3]);
    return 1;
  }
  eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
  eglDestroyContext(dpy, context);
  eglDestroySurface(dpy, surface);
  eglTerminate(dpy);
  printf("finish ok\n");
  return 0;
}
