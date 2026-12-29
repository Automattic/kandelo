/*
 * kgpu-wayland-client: an xdg-shell Wayland EGL client on kandelo-gl, for
 * host/node/test/kgpu-desktop.test.ts (Rust GPU slice 7 Task 2 review I1/I2).
 *
 * It connects to the compositor named by WAYLAND_DISPLAY (the test
 * starts it from Sway's config, so it inherits Sway's socket), maps one
 * xdg_toplevel, and renders through a wl_egl_window: on every frame it
 * clears to CLIENT_RGB and swaps. Its fronts are XBGR8888 kgpu BOs that
 * libwayland-egl sends over linux-dmabuf, which Sway imports and samples
 * as dma-buf EGLImages. The clear color lets the test find the client's
 * front among the GPU worker's objects, and the draw in Sway that samples
 * it.
 *
 * Swap interval 0 (no frame-callback throttle), with a 4 ms pause between
 * frames: the client keeps rendering while Sway's read of an earlier
 * front is still on the GPU, which is what ruling F19's check needs.
 * Configures resize the window. It prints `client size <w> <h>` on each
 * new size and `client frames <n>` every 64 frames, and runs until the
 * compositor closes the toplevel or the test kills it.
 */
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <wayland-client.h>
#include <wayland-egl.h>
#include "xdg-shell-client-protocol.h"

#define CLIENT_R 0x40
#define CLIENT_G 0x80
#define CLIENT_B 0xc0

static struct wl_compositor *compositor;
static struct xdg_wm_base *wm_base;
static int configured, closed, want_w = 256, want_h = 256;

static int fail(const char *what) {
  printf("client: %s failed (EGL 0x%x, GL 0x%x)\n", what, eglGetError(), glGetError());
  fflush(stdout);
  return 1;
}

static void ping(void *data, struct xdg_wm_base *base, uint32_t serial) { xdg_wm_base_pong(base, serial); }
static const struct xdg_wm_base_listener wm_base_listener = {ping};

static void global(void *data, struct wl_registry *registry, uint32_t name, const char *interface, uint32_t version) {
  if (strcmp(interface, wl_compositor_interface.name) == 0)
    compositor = wl_registry_bind(registry, name, &wl_compositor_interface, 4);
  else if (strcmp(interface, xdg_wm_base_interface.name) == 0) {
    wm_base = wl_registry_bind(registry, name, &xdg_wm_base_interface, 1);
    xdg_wm_base_add_listener(wm_base, &wm_base_listener, NULL);
  }
}
static void global_remove(void *data, struct wl_registry *registry, uint32_t name) {}
static const struct wl_registry_listener registry_listener = {global, global_remove};

static void surface_configure(void *data, struct xdg_surface *surface, uint32_t serial) {
  xdg_surface_ack_configure(surface, serial);
  configured = 1;
}
static const struct xdg_surface_listener surface_listener = {surface_configure};

static void toplevel_configure(void *data, struct xdg_toplevel *toplevel, int32_t w, int32_t h, struct wl_array *states) {
  if (w > 0 && h > 0) { want_w = w; want_h = h; }
}
static void toplevel_close(void *data, struct xdg_toplevel *toplevel) { closed = 1; }
static const struct xdg_toplevel_listener toplevel_listener = {toplevel_configure, toplevel_close};

int main(void) {
  struct wl_display *display = wl_display_connect(NULL);
  if (!display) return fail("wl_display_connect");
  struct wl_registry *registry = wl_display_get_registry(display);
  wl_registry_add_listener(registry, &registry_listener, NULL);
  if (wl_display_roundtrip(display) < 0 || !compositor || !wm_base) return fail("wl_compositor and xdg_wm_base");
  struct wl_surface *surface = wl_compositor_create_surface(compositor);
  struct xdg_surface *xdg = xdg_wm_base_get_xdg_surface(wm_base, surface);
  xdg_surface_add_listener(xdg, &surface_listener, NULL);
  struct xdg_toplevel *toplevel = xdg_surface_get_toplevel(xdg);
  xdg_toplevel_add_listener(toplevel, &toplevel_listener, NULL);
  xdg_toplevel_set_title(toplevel, "kgpu-wayland-client");
  xdg_toplevel_set_app_id(toplevel, "kgpu-wayland-client");
  wl_surface_commit(surface);
  while (!configured) if (wl_display_dispatch(display) < 0) return fail("first configure");

  int width = want_w, height = want_h;
  struct wl_egl_window *window = wl_egl_window_create(surface, width, height);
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
  if (!eglSwapInterval(dpy, 0)) return fail("eglSwapInterval");
  printf("client size %d %d\n", width, height);
  fflush(stdout);

  for (unsigned frame = 1; !closed; frame++) {
    /* Read whatever the compositor sent without waiting for it. */
    while (wl_display_prepare_read(display) != 0)
      if (wl_display_dispatch_pending(display) < 0) return fail("dispatch");
    struct pollfd fd = {wl_display_get_fd(display), POLLIN, 0};
    if (poll(&fd, 1, 0) > 0) {
      if (wl_display_read_events(display) < 0) return fail("read");
    } else {
      wl_display_cancel_read(display);
    }
    if (wl_display_dispatch_pending(display) < 0) return fail("dispatch");
    if (want_w != width || want_h != height) {
      width = want_w;
      height = want_h;
      wl_egl_window_resize(window, width, height, 0, 0);
      printf("client size %d %d\n", width, height);
      fflush(stdout);
    }
    glViewport(0, 0, width, height);
    glClearColor(CLIENT_R / 255.0f, CLIENT_G / 255.0f, CLIENT_B / 255.0f, 1.0f);
    glClear(GL_COLOR_BUFFER_BIT);
    if (!eglSwapBuffers(dpy, egl)) return fail("eglSwapBuffers");
    if (wl_display_flush(display) < 0) return fail("flush");
    if (frame % 64 == 0) {
      printf("client frames %u\n", frame);
      fflush(stdout);
    }
    usleep(4000);
  }
  printf("client closed\n");
  return 0;
}
