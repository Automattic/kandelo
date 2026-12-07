/*
 * Guest side of kgpu-host.test.ts's egl_scissored_masked_clear_reads_back:
 * the clear-time state (scissor, color mask) and a depth/stencil config,
 * through kandelo-gl, the kernel and the GPU worker to a WebGL 2 backend.
 * Uses only the Khronos EGL 1.5 and GLES 2.0 headers.
 *
 * A 4x4 pbuffer of the 24/8 config is cleared red; then, with the scissor
 * box (1,1,2,2) and only green and alpha writable, cleared to (0,1,1,1)
 * with its depth and stencil buffers. Prints the depth and stencil bits
 * and the 16 pixels.
 */
#include <EGL/egl.h>
#include <GLES2/gl2.h>
#include <stdio.h>

static int fail(const char *what) {
  printf("kgpu-egl-state: %s failed: 0x%x 0x%x\n", what, (unsigned)eglGetError(), (unsigned)glGetError());
  return 1;
}

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);
  EGLDisplay dpy = eglGetDisplay(EGL_DEFAULT_DISPLAY);
  if (!eglInitialize(dpy, NULL, NULL)) return fail("eglInitialize");
  const EGLint want[] = {EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
                         EGL_DEPTH_SIZE, 24, EGL_STENCIL_SIZE, 8, EGL_NONE};
  EGLConfig config;
  EGLint n = 0;
  if (!eglChooseConfig(dpy, want, &config, 1, &n) || n != 1) return fail("eglChooseConfig");
  const EGLint size[] = {EGL_WIDTH, 4, EGL_HEIGHT, 4, EGL_NONE};
  EGLSurface surface = eglCreatePbufferSurface(dpy, config, size);
  const EGLint es2[] = {EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE};
  EGLContext context = eglCreateContext(dpy, config, EGL_NO_CONTEXT, es2);
  if (surface == EGL_NO_SURFACE || context == EGL_NO_CONTEXT) return fail("create");
  if (!eglMakeCurrent(dpy, surface, surface, context)) return fail("eglMakeCurrent");

  GLint depth = -1, stencil = -1;
  glGetIntegerv(GL_DEPTH_BITS, &depth);
  glGetIntegerv(GL_STENCIL_BITS, &stencil);
  printf("bits %d %d\n", depth, stencil);

  glClearColor(1.0f, 0.0f, 0.0f, 1.0f);
  glClear(GL_COLOR_BUFFER_BIT);
  glEnable(GL_SCISSOR_TEST);
  glScissor(1, 1, 2, 2);
  glColorMask(GL_FALSE, GL_TRUE, GL_FALSE, GL_TRUE);
  glClearColor(0.0f, 1.0f, 1.0f, 1.0f);
  glClearDepthf(0.5f);
  glClearStencil(3);
  glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT);
  if (glGetError() != GL_NO_ERROR) return fail("glClear");

  unsigned char pixels[4 * 4 * 4];
  glReadPixels(0, 0, 4, 4, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
  if (glGetError() != GL_NO_ERROR) return fail("glReadPixels");
  for (int i = 0; i < 16; i++)
    printf("pixel %d %u %u %u %u\n", i, pixels[4 * i], pixels[4 * i + 1], pixels[4 * i + 2], pixels[4 * i + 3]);

  eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
  eglDestroyContext(dpy, context);
  eglDestroySurface(dpy, surface);
  eglTerminate(dpy);
  printf("egl ok\n");
  return 0;
}
