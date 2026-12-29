/*
 * kgpu-egl-robust: an EGL 1.5 + GLES 2.0 client of the Rust GL driver
 * that asks to be told about GPU resets (EGL_EXT_create_context_robustness
 * with EGL_LOSE_CONTEXT_ON_RESET_EXT, and GL_EXT_robustness).
 *
 * It prints `extensions <egl> <gl>` (1 where the display and the context
 * name the two extensions) and `strategy 0x<GL_RESET_NOTIFICATION_STRATEGY_EXT>
 * robust <GL_CONTEXT_ROBUST_ACCESS_EXT>`. It then runs up to N frames
 * (argv[1], default 100) of a clear and a glFinish into a 4x4 pbuffer,
 * asking glGetGraphicsResetStatusEXT after each. On a reset it prints
 * `reset 0x<status>` and exits 0. If every frame ran, it reads the pbuffer
 * back and prints `pixel <r> <g> <b> <a>` and `reset none`.
 *
 * WHY it exists: it proves ruling G6 end to end. A GPU worker that dies
 * or a WebGL context that is lost takes the device down; the kernel
 * records why each context was lost, the driver reports it through
 * GL_EXT_robustness, and the kernel restarts the device for the next
 * program. host/node/test/kgpu-host.test.ts kills the GPU worker under it on
 * Node, and apps/browser-demos/test/kgpu-reset.spec.ts loses the WebGL
 * context in each browser engine.
 *
 * Only the Khronos headers are used. Any failing EGL call prints
 * `kgpu-egl-robust: <call> failed: 0x<egl error>` and exits 1.
 */
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <GLES2/gl2ext.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define SIZE 4

static int egl_fail(const char *call) {
  printf("kgpu-egl-robust: %s failed: 0x%x\n", call, (unsigned)eglGetError());
  return 1;
}

/* Whether the space-separated `list` names `name` exactly. */
static int has(const char *list, const char *name) {
  size_t n = strlen(name);
  for (const char *at = list; at && (at = strstr(at, name)) != NULL; at += n) {
    if ((at == list || at[-1] == ' ') && (at[n] == ' ' || at[n] == '\0')) return 1;
  }
  return 0;
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  long frames = argc > 1 ? atol(argv[1]) : 100;

  EGLDisplay dpy = eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, NULL);
  if (dpy == EGL_NO_DISPLAY) return egl_fail("eglGetPlatformDisplay");
  if (!eglInitialize(dpy, NULL, NULL)) return egl_fail("eglInitialize");
  int egl_robust = has(eglQueryString(dpy, EGL_EXTENSIONS), "EGL_EXT_create_context_robustness");

  const EGLint config_attribs[] = {
      EGL_SURFACE_TYPE, EGL_PBUFFER_BIT,
      EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
      EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8,
      EGL_NONE,
  };
  EGLConfig config;
  EGLint configs = 0;
  if (!eglChooseConfig(dpy, config_attribs, &config, 1, &configs) || configs < 1) return egl_fail("eglChooseConfig");
  const EGLint surface_attribs[] = {EGL_WIDTH, SIZE, EGL_HEIGHT, SIZE, EGL_NONE};
  EGLSurface surface = eglCreatePbufferSurface(dpy, config, surface_attribs);
  if (surface == EGL_NO_SURFACE) return egl_fail("eglCreatePbufferSurface");
  if (!eglBindAPI(EGL_OPENGL_ES_API)) return egl_fail("eglBindAPI");
  const EGLint context_attribs[] = {
      EGL_CONTEXT_MAJOR_VERSION, 2,
      EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY_EXT, EGL_LOSE_CONTEXT_ON_RESET_EXT,
      EGL_NONE,
  };
  EGLContext context = eglCreateContext(dpy, config, EGL_NO_CONTEXT, context_attribs);
  if (context == EGL_NO_CONTEXT) return egl_fail("eglCreateContext");
  if (!eglMakeCurrent(dpy, surface, surface, context)) return egl_fail("eglMakeCurrent");

  PFNGLGETGRAPHICSRESETSTATUSEXTPROC reset_status =
      (PFNGLGETGRAPHICSRESETSTATUSEXTPROC)eglGetProcAddress("glGetGraphicsResetStatusEXT");
  if (!reset_status) return egl_fail("eglGetProcAddress");
  int gl_robust = has((const char *)glGetString(GL_EXTENSIONS), "GL_EXT_robustness");
  printf("extensions %d %d\n", egl_robust, gl_robust);
  GLint strategy = 0;
  GLboolean robust = GL_TRUE;
  glGetIntegerv(GL_RESET_NOTIFICATION_STRATEGY_EXT, &strategy);
  glGetBooleanv(GL_CONTEXT_ROBUST_ACCESS_EXT, &robust);
  printf("strategy 0x%x robust %d\n", (unsigned)strategy, robust ? 1 : 0);

  glClearColor(0.2f, 0.4f, 0.6f, 1.0f);
  for (long frame = 0; frame < frames; frame++) {
    glClear(GL_COLOR_BUFFER_BIT);
    /* glFinish waits for the GPU, so a reset that took the context is
     * learned here, at a kgpu call the driver already makes. */
    glFinish();
    GLenum status = reset_status();
    if (status != GL_NO_ERROR) {
      printf("reset 0x%x\n", (unsigned)status);
      /* Reported once: the next answer is GL_NO_ERROR. */
      if (reset_status() != GL_NO_ERROR) printf("reset reported twice\n");
      eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
      eglTerminate(dpy);
      return 0;
    }
  }
  uint8_t pixels[SIZE * SIZE * 4];
  memset(pixels, 0xee, sizeof pixels);
  glReadPixels(0, 0, SIZE, SIZE, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
  printf("pixel %u %u %u %u\n", pixels[0], pixels[1], pixels[2], pixels[3]);
  printf("reset none\n");
  if (!eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT)) return egl_fail("eglMakeCurrent");
  if (!eglTerminate(dpy)) return egl_fail("eglTerminate");
  return 0;
}
