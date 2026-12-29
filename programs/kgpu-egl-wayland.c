/*
 * kgpu-egl-wayland: EGL on Wayland with kandelo-gl, on a kgpu display
 * machine (Rust GPU slice 5 Task 10), for host/node/test/kgpu-display.test.ts
 * and apps/browser-demos/test/kgpu-egl-wayland.spec.ts.
 *
 * The process forks. The parent is a minimal libwayland-server compositor
 * over a socketpair, with wl_compositor and zwp_linux_dmabuf_v1 (version
 * 3, one plane, create_immed). It masters card0, makes an XRGB8888 GBM
 * window at the connector's smallest mode with a GBM EGL display and an
 * ES2 context, and for each committed buffer: imports it as an EGLImage
 * texture (once per wl_buffer), draws it full-screen into its window
 * (storage row 0, the client's top row, at the top of the screen), swaps,
 * page-flips with an event, then sends the commit's frame callbacks and
 * releases the buffer.
 *
 * The child connects through WAYLAND_SOCKET, makes a 256x256
 * wl_egl_window and an ES2 context on a Wayland EGL display, and draws 30
 * frames of a vertical blue gradient, dark at the top, with swap interval
 * 1 (`client swaps 30 <ms>`). After that swap, before the next frame's
 * first draw, it resizes the window to 128x128 and draws 10 frames of the
 * same gradient in green (`client size 128 128`), then prints `client ok`.
 *
 * After its first swap the client forks once (Task 11 review M3). The
 * child makes one EGL call, which releases what it inherited of the
 * window: the pending frame callback and the driver's frame queue, then
 * the leases. libwayland's queue release logs "destroyed while proxies
 * still attached" for any proxy left on the queue, so the run's empty
 * stderr shows nothing was; the client prints `client fork ok` when the
 * child exits 0.
 *
 * Each compositor frame also checks ruling F19 end to end (Task 9 review
 * M6, Task 10 review I2). Before drawing it waits, through a READ export of
 * the client buffer's implicit fences (DMA_BUF_IOCTL_EXPORT_SYNC_FILE),
 * for the client's render of it, as a compositor that honors implicit sync
 * does. Right after the draw that samples the buffer is flushed, a second
 * READ export must be signaled at once, since the compositor only reads
 * it; a WRITE export, which waits for readers too, is pending while the
 * compositor's draw has not retired, which shows the READ check ran with
 * that draw in flight. It prints `compositor frames <n> <sizes>`,
 * `compositor fences <read-signaled>/<n> <write-pending>` and
 * `compositor ok`.
 *
 * `--hold MS`: the client prints `client hold 256` after its 30th swap and
 * `client hold 128` after its last, and waits MS milliseconds after each,
 * so a page can read what the presenter shows.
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
#include <linux/dma-buf.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#include <wayland-client.h>
#include <wayland-egl.h>
#include <wayland-server.h>
#include <xf86drm.h>
#include <xf86drmMode.h>

#define CLIENT_FRAMES 30
#define RESIZED_FRAMES 10

static const char *who = "kgpu-egl-wayland";

static int fail(const char *what) {
  printf("%s: %s failed (errno %s, EGL 0x%x, GL 0x%x)\n", who, what, strerror(errno), eglGetError(), glGetError());
  return 1;
}

static double now_ms(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static GLuint program(const char *vs, const char *fs) {
  GLuint p = glCreateProgram();
  const char *sources[2] = {vs, fs};
  GLenum types[2] = {GL_VERTEX_SHADER, GL_FRAGMENT_SHADER};
  for (int i = 0; i < 2; i++) {
    GLuint s = glCreateShader(types[i]);
    glShaderSource(s, 1, &sources[i], NULL);
    glCompileShader(s);
    glAttachShader(p, s);
  }
  glBindAttribLocation(p, 0, "p");
  glLinkProgram(p);
  GLint linked = 0;
  glGetProgramiv(p, GL_LINK_STATUS, &linked);
  return linked ? p : 0;
}

static void fullscreen(void) {
  static const float v[12] = {-1, -1, 1, -1, 1, 1, -1, -1, 1, 1, -1, 1};
  glEnableVertexAttribArray(0);
  glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, v);
  glDrawArrays(GL_TRIANGLES, 0, 6);
}

/* ---- the client (the fork child) ---------------------------------------- */

static struct wl_compositor *client_compositor;

static void global(void *data, struct wl_registry *registry, uint32_t name, const char *interface, uint32_t version) {
  (void)data, (void)version;
  if (!strcmp(interface, "wl_compositor"))
    client_compositor = wl_registry_bind(registry, name, &wl_compositor_interface, 1);
}
static void global_remove(void *data, struct wl_registry *registry, uint32_t name) {
  (void)data, (void)registry, (void)name;
}
static const struct wl_registry_listener registry_listener = {global, global_remove};

static int client(long hold) {
  who = "client";
  struct wl_display *display = wl_display_connect(NULL);
  if (!display) return fail("wl_display_connect");
  struct wl_registry *registry = wl_display_get_registry(display);
  wl_registry_add_listener(registry, &registry_listener, NULL);
  if (wl_display_roundtrip(display) < 0 || !client_compositor) return fail("wl_compositor");
  struct wl_surface *surface = wl_compositor_create_surface(client_compositor);
  struct wl_egl_window *window = wl_egl_window_create(surface, 256, 256);
  if (!window) return fail("wl_egl_window_create");
  EGLDisplay dpy = eglGetPlatformDisplay(EGL_PLATFORM_WAYLAND_KHR, display, NULL);
  if (dpy == EGL_NO_DISPLAY || !eglInitialize(dpy, NULL, NULL)) return fail("Wayland display");
  const EGLint want[] = {EGL_SURFACE_TYPE, EGL_WINDOW_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
                         EGL_ALPHA_SIZE, 0, EGL_NONE};
  EGLConfig configs[8], config = NULL;
  EGLint count = 0, alpha = 0;
  eglChooseConfig(dpy, want, configs, 8, &count);
  for (int i = 0; i < count && !config; i++)
    if (eglGetConfigAttrib(dpy, configs[i], EGL_ALPHA_SIZE, &alpha) && alpha == 0) config = configs[i];
  if (!config) return fail("a config without alpha");
  EGLSurface egl = eglCreateWindowSurface(dpy, config, (EGLNativeWindowType)window, NULL);
  const EGLint context_attribs[] = {EGL_CONTEXT_MAJOR_VERSION, 2, EGL_NONE};
  EGLContext context = eglCreateContext(dpy, config, EGL_NO_CONTEXT, context_attribs);
  if (egl == EGL_NO_SURFACE || context == EGL_NO_CONTEXT || !eglMakeCurrent(dpy, egl, egl, context))
    return fail("window setup");
  /* Blue (then green) from 1 at the bottom row to 0 at the top. */
  GLuint p = program("attribute vec2 p; void main() { gl_Position = vec4(p, 0.0, 1.0); }",
                     "precision highp float; uniform vec2 size; uniform vec4 hue;\n"
                     "void main() { gl_FragColor = vec4(hue.rgb * (1.0 - gl_FragCoord.y / size.y), 1.0); }");
  if (!p) return fail("client link");
  glUseProgram(p);
  GLint size = glGetUniformLocation(p, "size"), hue = glGetUniformLocation(p, "hue");
  double start = now_ms();
  for (int frame = 0; frame < CLIENT_FRAMES + RESIZED_FRAMES; frame++) {
    int resized = frame >= CLIENT_FRAMES;
    if (frame == CLIENT_FRAMES) {
      printf("client swaps %d %.0f\n", CLIENT_FRAMES, now_ms() - start);
      if (hold >= 0) {
        printf("client hold 256\n");
        usleep((useconds_t)hold * 1000);
      }
      /* After a swap, before the next frame's first draw. */
      wl_egl_window_resize(window, 128, 128, 0, 0);
    }
    int side = resized ? 128 : 256;
    glViewport(0, 0, side, side);
    glUniform2f(size, (float)side, (float)side);
    glUniform4f(hue, 0.0f, resized ? 1.0f : 0.0f, resized ? 0.0f : 1.0f, 1.0f);
    fullscreen();
    if (!eglSwapBuffers(dpy, egl)) return fail("eglSwapBuffers");
    if (frame == 0) {
      pid_t forked = fork();
      if (forked < 0) return fail("client fork");
      if (forked == 0) _exit(eglReleaseThread() ? 0 : 1);
      int status = 0;
      if (waitpid(forked, &status, 0) != forked || !WIFEXITED(status) || WEXITSTATUS(status) != 0)
        return fail("client fork child");
      printf("client fork ok\n");
    }
    if (frame == CLIENT_FRAMES) {
      EGLint w = 0, h = 0;
      eglQuerySurface(dpy, egl, EGL_WIDTH, &w);
      eglQuerySurface(dpy, egl, EGL_HEIGHT, &h);
      printf("client size %d %d\n", w, h);
    }
  }
  if (glGetError() != GL_NO_ERROR) return fail("client render");
  if (hold >= 0) {
    printf("client hold 128\n");
    usleep((useconds_t)hold * 1000);
  }
  eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
  eglDestroySurface(dpy, egl);
  eglDestroyContext(dpy, context);
  eglTerminate(dpy);
  wl_egl_window_destroy(window);
  wl_surface_destroy(surface);
  wl_display_disconnect(display);
  printf("client ok\n");
  return 0;
}

/* ---- the compositor (the parent) ----------------------------------------- */

/* linux-dmabuf-v1 (stable), written from its XML: the requests of
 * zwp_linux_dmabuf_v1 and zwp_linux_buffer_params_v1 in protocol order, and
 * the event opcodes. The interfaces themselves come from libwayland-egl's
 * protocol object, which this program links. */
extern const struct wl_interface zwp_linux_dmabuf_v1_interface, zwp_linux_buffer_params_v1_interface;
#define DMABUF_FORMAT 0
#define DMABUF_MODIFIER 1
#define FOURCC(a, b, c, d) ((uint32_t)(a) | ((uint32_t)(b) << 8) | ((uint32_t)(c) << 16) | ((uint32_t)(d) << 24))
#define XBGR8888 FOURCC('X', 'B', '2', '4')

struct buffer {
  struct wl_resource *resource;
  int fd, width, height, stride;
  uint32_t format;
  EGLImageKHR image;
  GLuint texture;
};

struct params {
  int fd, stride, offset;
};

static struct {
  EGLDisplay dpy;
  struct wl_resource *pending, *committed; /* buffers */
  struct wl_resource *frames[16], *ready[16];
  int nframes, nready, commits, connected;
} comp;

static void resource_destroy(struct wl_client *c, struct wl_resource *r) {
  (void)c;
  wl_resource_destroy(r);
}

static void buffer_gone(struct wl_resource *r) {
  struct buffer *b = wl_resource_get_user_data(r);
  if (comp.pending == r) comp.pending = NULL;
  if (comp.committed == r) comp.committed = NULL;
  if (b->texture) glDeleteTextures(1, &b->texture);
  if (b->image != EGL_NO_IMAGE_KHR) eglDestroyImageKHR(comp.dpy, b->image);
  close(b->fd);
  free(b);
}
static const struct wl_buffer_interface buffer_impl = {resource_destroy};

static void params_add(struct wl_client *c, struct wl_resource *r, int32_t fd, uint32_t plane, uint32_t offset,
                       uint32_t stride, uint32_t hi, uint32_t lo) {
  (void)c, (void)hi, (void)lo;
  struct params *p = wl_resource_get_user_data(r);
  /* zwp_linux_buffer_params_v1 errors: plane_idx (1) for a plane this
   * single-plane format does not have, plane_set (2) for a plane added
   * twice. */
  if (plane != 0 || p->fd >= 0) {
    close(fd);
    wl_resource_post_error(r, plane != 0 ? 1 : 2, plane != 0 ? "one plane only" : "plane 0 already set");
    return;
  }
  p->fd = fd;
  p->stride = (int)stride;
  p->offset = (int)offset;
}
static void params_create(struct wl_client *c, struct wl_resource *r, int32_t w, int32_t h, uint32_t f, uint32_t fl) {
  (void)c, (void)w, (void)h, (void)f, (void)fl;
  wl_resource_post_event(r, 1 /* failed */);
}
static void params_create_immed(struct wl_client *c, struct wl_resource *r, uint32_t id, int32_t width, int32_t height,
                                uint32_t format, uint32_t flags) {
  (void)flags;
  struct params *p = wl_resource_get_user_data(r);
  struct buffer *b = calloc(1, sizeof *b);
  struct wl_resource *br = b ? wl_resource_create(c, &wl_buffer_interface, 1, id) : NULL;
  if (!br || p->fd < 0 || p->offset != 0) {
    free(b);
    wl_resource_post_error(r, 7 /* invalid_wl_buffer */, "unusable params");
    return;
  }
  *b = (struct buffer){br, p->fd, width, height, p->stride, format, EGL_NO_IMAGE_KHR, 0};
  p->fd = -1;
  wl_resource_set_implementation(br, &buffer_impl, b, buffer_gone);
}
static const void *params_impl[] = {(void *)resource_destroy, (void *)params_add, (void *)params_create,
                                     (void *)params_create_immed};
static void params_gone(struct wl_resource *r) {
  struct params *p = wl_resource_get_user_data(r);
  if (p->fd >= 0) close(p->fd);
  free(p);
}

static void dmabuf_create_params(struct wl_client *c, struct wl_resource *r, uint32_t id) {
  struct params *p = calloc(1, sizeof *p);
  struct wl_resource *pr =
      p ? wl_resource_create(c, &zwp_linux_buffer_params_v1_interface, wl_resource_get_version(r), id) : NULL;
  if (!pr) {
    free(p);
    wl_client_post_no_memory(c);
    return;
  }
  p->fd = -1;
  wl_resource_set_implementation(pr, params_impl, p, params_gone);
}
static const void *dmabuf_impl[] = {(void *)resource_destroy, (void *)dmabuf_create_params, NULL, NULL};
static void dmabuf_bind(struct wl_client *c, void *data, uint32_t version, uint32_t id) {
  (void)data;
  struct wl_resource *r = wl_resource_create(c, &zwp_linux_dmabuf_v1_interface, version, id);
  if (!r) return;
  wl_resource_set_implementation(r, dmabuf_impl, NULL, NULL);
  wl_resource_post_event(r, DMABUF_FORMAT, XBGR8888);
  wl_resource_post_event(r, DMABUF_MODIFIER, XBGR8888, 0u, 0u);
}

static void callback_gone(struct wl_resource *r) {
  for (int i = 0; i < comp.nframes; i++)
    if (comp.frames[i] == r) comp.frames[i] = comp.frames[--comp.nframes];
  for (int i = 0; i < comp.nready; i++)
    if (comp.ready[i] == r) comp.ready[i] = comp.ready[--comp.nready];
}
static void surface_attach(struct wl_client *c, struct wl_resource *r, struct wl_resource *buffer, int32_t x, int32_t y) {
  (void)c, (void)r, (void)x, (void)y;
  comp.pending = buffer;
}
static void surface_damage(struct wl_client *c, struct wl_resource *r, int32_t x, int32_t y, int32_t w, int32_t h) {
  (void)c, (void)r, (void)x, (void)y, (void)w, (void)h;
}
static void surface_frame(struct wl_client *c, struct wl_resource *r, uint32_t id) {
  (void)r;
  struct wl_resource *cb = wl_resource_create(c, &wl_callback_interface, 1, id);
  if (!cb || comp.nframes == 16) return;
  wl_resource_set_implementation(cb, NULL, NULL, callback_gone);
  comp.frames[comp.nframes++] = cb;
}
static void surface_region(struct wl_client *c, struct wl_resource *r, struct wl_resource *region) {
  (void)c, (void)r, (void)region;
}
static void surface_commit(struct wl_client *c, struct wl_resource *r) {
  (void)c, (void)r;
  if (comp.pending) {
    comp.committed = comp.pending;
    comp.pending = NULL;
    comp.commits++;
  }
  for (int i = 0; i < comp.nframes && comp.nready < 16; i++) comp.ready[comp.nready++] = comp.frames[i];
  comp.nframes = 0;
}
static void surface_int(struct wl_client *c, struct wl_resource *r, int32_t v) {
  (void)c, (void)r, (void)v;
}
static const struct wl_surface_interface surface_impl = {
    .destroy = resource_destroy, .attach = surface_attach, .damage = surface_damage, .frame = surface_frame,
    .set_opaque_region = surface_region, .set_input_region = surface_region, .commit = surface_commit,
    .set_buffer_transform = surface_int, .set_buffer_scale = surface_int, .damage_buffer = surface_damage,
};
static void create_surface(struct wl_client *c, struct wl_resource *r, uint32_t id) {
  struct wl_resource *s = wl_resource_create(c, &wl_surface_interface, wl_resource_get_version(r), id);
  if (s) wl_resource_set_implementation(s, &surface_impl, NULL, NULL);
}
static void create_region(struct wl_client *c, struct wl_resource *r, uint32_t id) {
  (void)r;
  wl_client_post_no_memory(c);
  (void)id;
}
static const struct wl_compositor_interface compositor_impl = {create_surface, create_region};
static void compositor_bind(struct wl_client *c, void *data, uint32_t version, uint32_t id) {
  (void)data;
  struct wl_resource *r = wl_resource_create(c, &wl_compositor_interface, version, id);
  if (r) wl_resource_set_implementation(r, &compositor_impl, NULL, NULL);
}
static void client_gone(struct wl_listener *l, void *data) {
  (void)l, (void)data;
  comp.connected = 0;
}
static struct wl_listener client_listener = {.notify = client_gone};

static void flipped(int fd, unsigned sequence, unsigned sec, unsigned usec, void *data) {
  (void)fd, (void)sequence, (void)sec, (void)usec;
  *(int *)data = 1;
}

static int wait_flip(int fd, int *done) {
  drmEventContext events = {.version = 2, .page_flip_handler = flipped};
  while (!*done) {
    struct pollfd p = {.fd = fd, .events = POLLIN};
    if (poll(&p, 1, 5000) <= 0) return fail("flip event");
    if (drmHandleEvent(fd, &events) != 0) return fail("drmHandleEvent");
  }
  return 0;
}

/* Whether the export of `buffer`'s implicit fences for `flags` is
 * signaled within `timeout_ms` (0: now); -1 if the export fails. */
static int export_signaled(int buffer, uint32_t flags, int timeout_ms) {
  struct dma_buf_export_sync_file e = {.flags = flags, .fd = -1};
  if (ioctl(buffer, DMA_BUF_IOCTL_EXPORT_SYNC_FILE, &e) != 0) return -1;
  struct pollfd p = {.fd = e.fd, .events = POLLIN};
  int ready = poll(&p, 1, timeout_ms) == 1;
  close(e.fd);
  return ready;
}

static int compositor(int server_fd, pid_t child) {
  who = "compositor";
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
  EGLDisplay dpy = comp.dpy = eglGetPlatformDisplay(EGL_PLATFORM_GBM_KHR, gbm, NULL);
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
  /* Storage row 0 (t = 0) is the client's top row: the screen's top. */
  GLuint p = program("attribute vec2 p; varying vec2 t;\n"
                     "void main() { t = vec2(p.x + 1.0, 1.0 - p.y) * 0.5; gl_Position = vec4(p, 0.0, 1.0); }",
                     "precision mediump float; varying vec2 t; uniform sampler2D image;\n"
                     "void main() { gl_FragColor = texture2D(image, t); }");
  if (!p) return fail("compositor link");
  glUseProgram(p);
  glViewport(0, 0, (GLsizei)width, (GLsizei)height);

  struct wl_display *display = wl_display_create();
  struct wl_client *wl_client = display ? wl_client_create(display, server_fd) : NULL;
  if (!wl_client || !wl_global_create(display, &wl_compositor_interface, 4, NULL, compositor_bind) ||
      !wl_global_create(display, &zwp_linux_dmabuf_v1_interface, 3, NULL, dmabuf_bind))
    return fail("wl_display_create");
  comp.connected = 1;
  wl_client_add_destroy_listener(wl_client, &client_listener);
  struct wl_event_loop *loop = wl_display_get_event_loop(display);

  struct gbm_bo *previous = NULL;
  uint32_t previous_fb = 0;
  int frames = 0, big = 0, small = 0, reads_signaled = 0, writes_pending = 0, drawn = 0;
  while (comp.connected) {
    wl_display_flush_clients(display);
    if (wl_event_loop_dispatch(loop, 100) < 0 && errno != EINTR) return fail("wl_event_loop_dispatch");
    if (!comp.connected || drawn == comp.commits || !comp.committed) continue;
    drawn = comp.commits;
    struct buffer *b = wl_resource_get_user_data(comp.committed);
    if (b->image == EGL_NO_IMAGE_KHR) {
      const EGLint attribs[] = {
          EGL_WIDTH, b->width, EGL_HEIGHT, b->height, EGL_LINUX_DRM_FOURCC_EXT, (EGLint)b->format,
          EGL_DMA_BUF_PLANE0_FD_EXT, b->fd, EGL_DMA_BUF_PLANE0_OFFSET_EXT, 0,
          EGL_DMA_BUF_PLANE0_PITCH_EXT, b->stride, EGL_NONE,
      };
      b->image = eglCreateImageKHR(dpy, EGL_NO_CONTEXT, EGL_LINUX_DMA_BUF_EXT, NULL, attribs);
      if (b->image == EGL_NO_IMAGE_KHR) return fail("eglCreateImageKHR");
      glGenTextures(1, &b->texture);
      glBindTexture(GL_TEXTURE_2D, b->texture);
      glEGLImageTargetTexture2DOES(GL_TEXTURE_2D, (GLeglImageOES)b->image);
      glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
      glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
      glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
      glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
    }
    /* The client's render of this buffer may not have retired yet: its
     * swap does not wait for it. Wait for it, so the check below sees only
     * what the compositor itself queued. */
    if (export_signaled(b->fd, DMA_BUF_SYNC_READ, 5000) != 1) return fail("the client's render fence");
    glBindTexture(GL_TEXTURE_2D, b->texture);
    fullscreen();
    glFlush();
    /* F19 end to end: the compositor's submission reads the client's
     * buffer, so a read of it waits for nothing the compositor queued. */
    reads_signaled += export_signaled(b->fd, DMA_BUF_SYNC_READ, 0) == 1;
    writes_pending += export_signaled(b->fd, DMA_BUF_SYNC_WRITE, 0) == 0;
    if (b->width == 256) big++;
    if (b->width == 128) small++;
    if (!eglSwapBuffers(dpy, surface)) return fail("eglSwapBuffers");
    struct gbm_bo *bo = gbm_surface_lock_front_buffer(window);
    if (!bo) return fail("gbm_surface_lock_front_buffer");
    uint32_t handles[4] = {gbm_bo_get_handle(bo).u32}, pitches[4] = {gbm_bo_get_stride(bo)}, offsets[4] = {0}, fb;
    if (drmModeAddFB2(fd, width, height, GBM_FORMAT_XRGB8888, handles, pitches, offsets, &fb, 0) != 0)
      return fail("drmModeAddFB2");
    if (frames == 0) {
      if (drmModeSetCrtc(fd, crtc, fb, 0, 0, &connector, 1, &mode) != 0) return fail("drmModeSetCrtc");
    } else {
      int done = 0;
      if (drmModePageFlip(fd, crtc, fb, DRM_MODE_PAGE_FLIP_EVENT, &done) != 0) return fail("drmModePageFlip");
      if (wait_flip(fd, &done)) return 1;
    }
    frames++;
    if (previous) {
      drmModeRmFB(fd, previous_fb);
      gbm_surface_release_buffer(window, previous);
    }
    previous = bo;
    previous_fb = fb;
    /* The frame is on screen: its callbacks are done, and the client's
     * buffer, already sampled, goes back. */
    uint32_t ms = (uint32_t)now_ms();
    while (comp.nready > 0) {
      struct wl_resource *cb = comp.ready[--comp.nready];
      wl_callback_send_done(cb, ms);
      wl_resource_destroy(cb);
    }
    if (comp.committed) wl_buffer_send_release(comp.committed);
  }
  printf("compositor frames %d %dx256 %dx128\n", frames, big, small);
  printf("compositor fences %d/%d %d\n", reads_signaled, frames, writes_pending);
  int status = 0;
  if (waitpid(child, &status, 0) != child) return fail("waitpid");
  if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) {
    printf("compositor: client status %d\n", status);
    return 1;
  }
  wl_display_destroy(display);
  printf("compositor ok\n");
  return 0;
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  long hold = argc == 3 && !strcmp(argv[1], "--hold") ? atol(argv[2]) : -1;
  int sv[2];
  if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sv) != 0) return fail("socketpair");
  pid_t child = fork();
  if (child < 0) return fail("fork");
  if (child == 0) {
    close(sv[0]);
    int client_fd = dup(sv[1]); /* without close-on-exec, as WAYLAND_SOCKET wants */
    char name[16];
    snprintf(name, sizeof name, "%d", client_fd);
    setenv("WAYLAND_SOCKET", name, 1);
    close(sv[1]);
    _exit(client(hold));
  }
  close(sv[1]);
  return compositor(sv[0], child);
}
