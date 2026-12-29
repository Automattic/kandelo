/*
 * kgpu-egl-gbm: EGL on GBM with kandelo-gl, on a kgpu display machine
 * (Rust GPU slice 5 Task 9), for host/node/test/kgpu-display.test.ts and
 * apps/browser-demos/test/kgpu-egl-gbm.spec.ts.
 *
 * It masters card0, makes a GBM device and an XRGB8888 GBM surface at the
 * connector's smallest mode, then a GBM EGL display, a window surface and
 * an ES2 context. It renders FRAMES frames whose clear color encodes the
 * frame number (grey n/255), and for each: eglSwapBuffers,
 * gbm_surface_lock_front_buffer, drmModeAddFB2, then SETCRTC for the first
 * frame and a PAGE_FLIP with an event after, waits for the event, and
 * releases the previous front. It prints `flips <count> <ms>`, the time
 * from the first flip event to the last (60 flips, 59 vblanks apart).
 *
 * Frame FRAMES + 1 checks the y-flip lowering through KMS: on grey 60, a red
 * quad in GL's lower-left quadrant; in the upper half four green
 * triangles, CCW and CW with GL_BACK culled, then CCW and CW with
 * GL_FRONT culled (columns 1 and 4 drawn, 2 and 3 culled); and in the
 * lower-right quadrant a gl_FragCoord.y gradient (blue = y / height, dark
 * at the bottom). It reads 1x1 at GL (0, 0) and prints `pixel r g b a`
 * (red), swaps, flips it, and prints `gbm ok`.
 *
 * Then (Task 8b review M6) a kgpu cursor: a 64x64 ARGB8888 GPU BO from
 * gbm_bo_create, imported as an EGLImage renderbuffer, cleared opaque
 * yellow by GL, set as the cursor at (8, 8): `cursor ok`.
 *
 * `--hold MS`: then print `gbm hold` and keep the frame and cursor on
 * screen for MS milliseconds, so a page can read what the presenter shows.
 */
#define EGL_EGLEXT_PROTOTYPES
#define GL_GLEXT_PROTOTYPES
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <GLES2/gl2ext.h>
#include <errno.h>
#include <fcntl.h>
#include <gbm.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <xf86drm.h>
#include <xf86drmMode.h>

#define FRAMES 60
#define CURSOR 64

static int fail(const char *what) {
  printf("kgpu-egl-gbm: %s failed (errno %s, EGL 0x%x, GL 0x%x)\n", what, strerror(errno), eglGetError(), glGetError());
  return 1;
}

static double now_ms(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static void flipped(int fd, unsigned sequence, unsigned sec, unsigned usec, void *data) {
  (void)fd, (void)sequence, (void)sec, (void)usec;
  *(int *)data = 1;
}

/* Waits for the flip event `drmModePageFlip` asked for. */
static int wait_flip(int fd, int *done) {
  drmEventContext events = {.version = 2, .page_flip_handler = flipped};
  while (!*done) {
    struct pollfd p = {.fd = fd, .events = POLLIN};
    if (poll(&p, 1, 5000) <= 0) return fail("flip event");
    if (drmHandleEvent(fd, &events) != 0) return fail("drmHandleEvent");
  }
  return 0;
}

static GLuint shader(GLenum type, const char *source) {
  GLuint s = glCreateShader(type);
  glShaderSource(s, 1, &source, NULL);
  glCompileShader(s);
  return s;
}

/* Two triangles per quad, CCW, in NDC. */
static void quad(GLint at, float x0, float y0, float x1, float y1) {
  const float v[12] = {x0, y0, x1, y0, x1, y1, x0, y0, x1, y1, x0, y1};
  glVertexAttribPointer(at, 2, GL_FLOAT, GL_FALSE, 0, v);
  glDrawArrays(GL_TRIANGLES, 0, 6);
}

/* A triangle in column `column` (0..3) of the upper half, counterclockwise
 * or clockwise in GL's window coordinates. */
static void triangle(GLint at, int column, int ccw) {
  float left = -1.0f + column * 0.5f + 0.05f, right = left + 0.4f, mid = (left + right) / 2;
  const float a[6] = {left, 0.1f, right, 0.1f, mid, 0.9f};
  const float b[6] = {left, 0.1f, mid, 0.9f, right, 0.1f};
  glVertexAttribPointer(at, 2, GL_FLOAT, GL_FALSE, 0, ccw ? a : b);
  glDrawArrays(GL_TRIANGLES, 0, 3);
}

/* The last frame (module comment). */
static int scene(int height) {
  static const char *vs = "attribute vec2 p; void main() { gl_Position = vec4(p, 0.0, 1.0); }";
  static const char *fs =
      "precision highp float; uniform vec4 color; uniform float height; uniform float gradient;\n"
      "void main() { gl_FragColor = gradient > 0.5 ? vec4(0.0, 0.0, gl_FragCoord.y / height, 1.0) : color; }";
  GLuint program = glCreateProgram();
  glAttachShader(program, shader(GL_VERTEX_SHADER, vs));
  glAttachShader(program, shader(GL_FRAGMENT_SHADER, fs));
  glBindAttribLocation(program, 0, "p");
  glLinkProgram(program);
  GLint linked = 0;
  glGetProgramiv(program, GL_LINK_STATUS, &linked);
  if (!linked) return fail("link");
  glUseProgram(program);
  glEnableVertexAttribArray(0);
  GLint color = glGetUniformLocation(program, "color"), gradient = glGetUniformLocation(program, "gradient");
  glUniform1f(glGetUniformLocation(program, "height"), (float)height);
  glClearColor(FRAMES / 255.0f, FRAMES / 255.0f, FRAMES / 255.0f, 1.0f);
  glClear(GL_COLOR_BUFFER_BIT);
  glUniform1f(gradient, 0.0f);
  glUniform4f(color, 1.0f, 0.0f, 0.0f, 1.0f);
  quad(0, -1.0f, -1.0f, 0.0f, 0.0f);
  glUniform4f(color, 0.0f, 1.0f, 0.0f, 1.0f);
  glEnable(GL_CULL_FACE);
  glCullFace(GL_BACK);
  triangle(0, 0, 1);
  triangle(0, 1, 0);
  glCullFace(GL_FRONT);
  triangle(0, 2, 1);
  triangle(0, 3, 0);
  glDisable(GL_CULL_FACE);
  glUniform1f(gradient, 1.0f);
  quad(0, 0.0f, -1.0f, 1.0f, 0.0f);
  unsigned char pixel[4] = {0};
  glReadPixels(0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, pixel);
  if (glGetError() != GL_NO_ERROR) return fail("scene");
  printf("pixel %u %u %u %u\n", pixel[0], pixel[1], pixel[2], pixel[3]);
  return 0;
}

/* Task 8b review M6: a GPU-rendered kgpu BO as the cursor. Rendering
 * only: libgbm's gbm_bo_create keeps SCANOUT (and CURSOR) CPU-facing,
 * which gives a dumb buffer, and a CPU buffer cannot be a kgpu EGLImage
 * (ruling G10). KMS takes any BO of the device as the cursor. */
static int cursor(int fd, struct gbm_device *gbm, EGLDisplay dpy, uint32_t crtc) {
  struct gbm_bo *bo = gbm_bo_create(gbm, CURSOR, CURSOR, GBM_FORMAT_ARGB8888, GBM_BO_USE_RENDERING);
  if (!bo) return fail("gbm_bo_create");
  int prime = gbm_bo_get_fd(bo);
  if (prime < 0) return fail("gbm_bo_get_fd");
  const EGLint attribs[] = {
      EGL_WIDTH, CURSOR, EGL_HEIGHT, CURSOR, EGL_LINUX_DRM_FOURCC_EXT, GBM_FORMAT_ARGB8888,
      EGL_DMA_BUF_PLANE0_FD_EXT, prime, EGL_DMA_BUF_PLANE0_OFFSET_EXT, 0,
      EGL_DMA_BUF_PLANE0_PITCH_EXT, CURSOR * 4, EGL_NONE,
  };
  EGLImageKHR image = eglCreateImageKHR(dpy, EGL_NO_CONTEXT, EGL_LINUX_DMA_BUF_EXT, NULL, attribs);
  close(prime);
  if (image == EGL_NO_IMAGE_KHR) return fail("eglCreateImageKHR");
  GLuint rb, fb;
  glGenRenderbuffers(1, &rb);
  glBindRenderbuffer(GL_RENDERBUFFER, rb);
  glEGLImageTargetRenderbufferStorageOES(GL_RENDERBUFFER, (GLeglImageOES)image);
  glGenFramebuffers(1, &fb);
  glBindFramebuffer(GL_FRAMEBUFFER, fb);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
  if (glCheckFramebufferStatus(GL_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE) return fail("cursor framebuffer");
  glClearColor(1.0f, 1.0f, 0.0f, 1.0f);
  glClear(GL_COLOR_BUFFER_BIT);
  glFinish();
  glBindFramebuffer(GL_FRAMEBUFFER, 0);
  if (glGetError() != GL_NO_ERROR) return fail("cursor render");
  if (drmModeSetCursor(fd, crtc, gbm_bo_get_handle(bo).u32, CURSOR, CURSOR) != 0) return fail("drmModeSetCursor");
  if (drmModeMoveCursor(fd, crtc, 8, 8) != 0) return fail("drmModeMoveCursor");
  printf("cursor ok\n");
  return 0;
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  long hold = argc == 3 && !strcmp(argv[1], "--hold") ? atol(argv[2]) : -1;
  int fd = open("/dev/dri/card0", O_RDWR | O_CLOEXEC);
  if (fd < 0 || drmSetMaster(fd) != 0) return fail("open card0");
  drmModeResPtr res = drmModeGetResources(fd);
  if (!res || res->count_crtcs < 1 || res->count_connectors < 1) return fail("drmModeGetResources");
  drmModeConnectorPtr conn = drmModeGetConnector(fd, res->connectors[0]);
  if (!conn || conn->count_modes < 1) return fail("drmModeGetConnector");
  drmModeModeInfo mode = conn->modes[0];
  for (int i = 1; i < conn->count_modes; i++)
    if (conn->modes[i].hdisplay * conn->modes[i].vdisplay < mode.hdisplay * mode.vdisplay) mode = conn->modes[i];
  uint32_t crtc = res->crtcs[0], connector = conn->connector_id, width = mode.hdisplay, height = mode.vdisplay;

  struct gbm_device *gbm = gbm_create_device(fd);
  struct gbm_surface *window =
      gbm ? gbm_surface_create(gbm, width, height, GBM_FORMAT_XRGB8888, GBM_BO_USE_SCANOUT | GBM_BO_USE_RENDERING) : NULL;
  if (!window) return fail("gbm_surface_create");
  EGLDisplay dpy = eglGetPlatformDisplay(EGL_PLATFORM_GBM_KHR, gbm, NULL);
  if (dpy == EGL_NO_DISPLAY || !eglInitialize(dpy, NULL, NULL)) return fail("GBM display");
  const EGLint want[] = {EGL_SURFACE_TYPE, EGL_WINDOW_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_NONE};
  EGLConfig configs[8], config = NULL;
  EGLint count = 0, visual;
  eglChooseConfig(dpy, want, configs, 8, &count);
  for (int i = 0; i < count && !config; i++)
    if (eglGetConfigAttrib(dpy, configs[i], EGL_NATIVE_VISUAL_ID, &visual) && visual == GBM_FORMAT_XRGB8888)
      config = configs[i];
  if (!config) return fail("an XRGB8888 config");
  EGLSurface surface = eglCreatePlatformWindowSurface(dpy, config, window, NULL);
  const EGLint context_attribs[] = {EGL_CONTEXT_MAJOR_VERSION, 2, EGL_NONE};
  EGLContext context = eglCreateContext(dpy, config, EGL_NO_CONTEXT, context_attribs);
  if (surface == EGL_NO_SURFACE || context == EGL_NO_CONTEXT || !eglMakeCurrent(dpy, surface, surface, context))
    return fail("window setup");

  struct gbm_bo *previous = NULL;
  uint32_t previous_fb = 0;
  double first = 0, last = 0;
  int flips = 0;
  for (int frame = 0; frame <= FRAMES; frame++) {
    if (frame < FRAMES) {
      glClearColor(frame / 255.0f, frame / 255.0f, frame / 255.0f, 1.0f);
      glClear(GL_COLOR_BUFFER_BIT);
    } else if (scene((int)height)) {
      return 1;
    }
    if (!eglSwapBuffers(dpy, surface)) return fail("eglSwapBuffers");
    struct gbm_bo *bo = gbm_surface_lock_front_buffer(window);
    if (!bo) return fail("gbm_surface_lock_front_buffer");
    uint32_t handles[4] = {gbm_bo_get_handle(bo).u32}, pitches[4] = {gbm_bo_get_stride(bo)}, offsets[4] = {0}, fb;
    if (drmModeAddFB2(fd, width, height, GBM_FORMAT_XRGB8888, handles, pitches, offsets, &fb, 0) != 0)
      return fail("drmModeAddFB2");
    if (frame == 0) {
      if (drmModeSetCrtc(fd, crtc, fb, 0, 0, &connector, 1, &mode) != 0) return fail("drmModeSetCrtc");
    } else {
      int done = 0;
      if (drmModePageFlip(fd, crtc, fb, DRM_MODE_PAGE_FLIP_EVENT, &done) != 0) return fail("drmModePageFlip");
      if (wait_flip(fd, &done)) return 1;
      last = now_ms();
      if (flips++ == 0) first = last;
    }
    if (previous) {
      drmModeRmFB(fd, previous_fb);
      gbm_surface_release_buffer(window, previous);
    }
    previous = bo;
    previous_fb = fb;
  }
  printf("flips %d %.0f\n", flips, last - first);
  printf("gbm ok\n");
  if (cursor(fd, gbm, dpy, crtc)) return 1;
  if (hold >= 0) {
    printf("gbm hold\n");
    usleep((useconds_t)hold * 1000);
  }
  return 0;
}
