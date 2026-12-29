/*
 * kgpu-kms-dumb: KMS on dumb buffers on a kgpu display machine (Rust GPU
 * slice 5 Task 8a), for host/node/test/kgpu-display.test.ts.
 *
 * It masters card0, sets the connector's smallest mode on one of two dumb
 * buffers, sets a gamma ramp and a cursor, then does N page flips between
 * the buffers (argv[1], default 30), each with DRM_MODE_PAGE_FLIP_EVENT,
 * and one relative DRM_IOCTL_WAIT_VBLANK. It prints `flip <sequence>
 * <microseconds>` for each flip event, `vblank <sequence> <microseconds>`
 * for the wait, and `kms ok` once every event arrived. On a display
 * machine every one of these effects is a display record in the kgpu ring
 * and every event comes from a kgpu vblank (or, while the GPU device is
 * down, from the kernel worker's timer), so a missing vblank shows as a
 * flip that never completes.
 *
 * Task 8b, for apps/browser-demos/test/kgpu-kms.spec.ts:
 *   `--hold MS` (after the flip count): once `kms ok` is printed, print
 *   `kms hold` and keep the last frame on screen for MS milliseconds, so
 *   a page can read what the GPU worker's presenter shows.
 *   `--formats` (instead of a flip count): no gamma and no cursor; for
 *   each primary-plane ADDFB2 format, show a buffer of that format filled
 *   with `pattern_byte` (SETCRTC: a page flip cannot change the format,
 *   as on Linux), wait two vblanks, print `format 0x<fourcc>` and hold it
 *   for 500 ms, then `formats ok`.
 *
 * Raw ioctls with the Linux uAPI structs (wasm32 layouts), as
 * kms-pageflip-smoke.c, so the program links nothing beyond libc.
 */
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#define DRM_IOCTL_SET_MASTER        0x0000641eu
#define DRM_IOCTL_WAIT_VBLANK       0xc010643au
#define DRM_IOCTL_MODE_SETCRTC      0xc06864a2u
#define DRM_IOCTL_MODE_CURSOR       0xc01c64a3u
#define DRM_IOCTL_MODE_SETGAMMA     0xc02064a5u
#define DRM_IOCTL_MODE_GETCONNECTOR 0xc05064a7u
#define DRM_IOCTL_MODE_PAGE_FLIP    0xc01864b0u
#define DRM_IOCTL_MODE_CREATE_DUMB  0xc02064b2u
#define DRM_IOCTL_MODE_MAP_DUMB     0xc01064b3u
#define DRM_IOCTL_MODE_ADDFB2       0xc06864b8u

#define DRM_FORMAT_XRGB8888 0x34325258u
#define DRM_MODE_PAGE_FLIP_EVENT 0x01u
#define DRM_EVENT_FLIP_COMPLETE 0x02u
#define DRM_VBLANK_RELATIVE 0x1u
#define DRM_MODE_CURSOR_BO 0x01u
#define DRM_MODE_CURSOR_MOVE 0x02u
#define CRTC_ID 1u
#define CONNECTOR_ID 3u
#define MAX_MODES 64
#define CURSOR_SIZE 64

struct drm_mode_modeinfo {
  uint32_t clock;
  uint16_t hdisplay, hsync_start, hsync_end, htotal, hskew;
  uint16_t vdisplay, vsync_start, vsync_end, vtotal, vscan;
  uint32_t vrefresh, flags, type;
  char name[32];
};

struct drm_mode_get_connector {
  uint64_t encoders_ptr, modes_ptr, props_ptr, prop_values_ptr;
  uint32_t count_modes, count_props, count_encoders, encoder_id;
  uint32_t connector_id, connector_type, connector_type_id, connection;
  uint32_t mm_width, mm_height, subpixel, pad;
};

struct drm_mode_crtc {
  uint64_t set_connectors_ptr;
  uint32_t count_connectors, crtc_id, fb_id, x, y, gamma_size, mode_valid;
  struct drm_mode_modeinfo mode;
};

struct drm_mode_create_dumb {
  uint32_t height, width, bpp, flags;
  uint32_t handle, pitch;
  uint64_t size;
};

struct drm_mode_map_dumb {
  uint32_t handle, pad;
  uint64_t offset;
};

struct drm_mode_fb_cmd2 {
  uint32_t fb_id, width, height, pixel_format, flags;
  uint32_t handles[4], pitches[4], offsets[4];
  uint64_t modifier[4];
};

struct drm_mode_crtc_page_flip {
  uint32_t crtc_id, fb_id, flags, reserved;
  uint64_t user_data;
};

struct drm_mode_cursor {
  uint32_t flags, crtc_id;
  int32_t x, y;
  uint32_t width, height, handle;
};

struct drm_mode_crtc_lut {
  uint32_t crtc_id, gamma_size;
  uint64_t red, green, blue;
};

/* union drm_wait_vblank on wasm32 (long is 4 bytes). */
union drm_wait_vblank {
  struct { uint32_t type, sequence; uint32_t signal; } request;
  struct { uint32_t type, sequence; int32_t tval_sec, tval_usec; } reply;
};

struct drm_event_vblank {
  uint32_t ev_type, length;
  uint64_t user_data;
  uint32_t tv_sec, tv_usec, sequence, crtc_id;
};

static int fail(const char *what) {
  printf("kgpu-kms-dumb: %s failed: %s\n", what, strerror(errno));
  return 1;
}

/* A dumb buffer of `width` x `height` filled with `pixel`: its handle,
 * pitch and (for a scanout) framebuffer. */
static int dumb(int fd, uint32_t width, uint32_t height, uint32_t pixel, uint32_t *handle, uint32_t *pitch) {
  struct drm_mode_create_dumb cd = { .width = width, .height = height, .bpp = 32 };
  if (ioctl(fd, DRM_IOCTL_MODE_CREATE_DUMB, &cd) < 0) return fail("CREATE_DUMB");
  struct drm_mode_map_dumb map = { .handle = cd.handle };
  if (ioctl(fd, DRM_IOCTL_MODE_MAP_DUMB, &map) < 0) return fail("MAP_DUMB");
  uint32_t *pixels = mmap(NULL, cd.size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, (off_t)map.offset);
  if (pixels == MAP_FAILED) return fail("mmap");
  for (uint64_t i = 0; i < cd.size / 4; i++) pixels[i] = pixel;
  *handle = cd.handle;
  *pitch = cd.pitch;
  return 0;
}

static int framebuffer_of(int fd, uint32_t width, uint32_t height, uint32_t format, uint32_t handle, uint32_t pitch,
                          uint32_t *fb_id) {
  struct drm_mode_fb_cmd2 fb = { .width = width, .height = height, .pixel_format = format };
  fb.handles[0] = handle;
  fb.pitches[0] = pitch;
  if (ioctl(fd, DRM_IOCTL_MODE_ADDFB2, &fb) < 0) return fail("ADDFB2");
  *fb_id = fb.fb_id;
  return 0;
}

static int framebuffer(int fd, uint32_t width, uint32_t height, uint32_t handle, uint32_t pitch, uint32_t *fb_id) {
  return framebuffer_of(fd, width, height, DRM_FORMAT_XRGB8888, handle, pitch, fb_id);
}

/* Half floats a scanout must reduce exactly (Task 8b review M5): NaNs,
 * infinities, both zeros, negatives, subnormals, values past 1 and 1. */
static const uint16_t special_halfs[8][3] = {
  { 0x7e00, 0x7c00, 0xfc00 }, { 0x8000, 0xbc00, 0x0001 }, { 0x7bff, 0x3c00, 0x3800 },
  { 0xfe00, 0x7fff, 0x03ff }, { 0x3bff, 0x0400, 0x7c01 }, { 0x0000, 0xffff, 0x3c01 },
  { 0x1800, 0x2c00, 0x3400 }, { 0x3a00, 0x3b00, 0x3bfe },
};

/* Byte `k` of pixel (`x`, `y`) of a format matrix buffer; the spec computes
 * the same bytes and converts them with its scanoutReference. The 8x8
 * patch at (16, 0) holds `special_halfs`, one triple per column, in every
 * format (for the half formats, channels R, G, B and alpha as R). */
static uint8_t pattern_byte(uint32_t x, uint32_t y, uint32_t k) {
  if (x >= 16 && x < 24 && y < 8) return (uint8_t)(special_halfs[x - 16][(k / 2) % 3] >> (8 * (k & 1)));
  return (uint8_t)(x * 7u + y * 13u + k * 29u + (x >> 3) * (y >> 3));
}

static void sleep_ms(int ms) {
  struct timespec t = { ms / 1000, (long)(ms % 1000) * 1000000L };
  nanosleep(&t, NULL);
}

/* Wait for the flip-complete event of flip `i`. */
static int await_flip(int fd, uint64_t i, struct drm_event_vblank *ev) {
  struct pollfd pfd = { .fd = fd, .events = POLLIN };
  int ready = poll(&pfd, 1, 5000);
  if (ready <= 0) return fail(ready == 0 ? "flip event (timed out)" : "poll");
  if (read(fd, ev, sizeof *ev) != (ssize_t)sizeof *ev) return fail("read event");
  if (ev->ev_type != DRM_EVENT_FLIP_COMPLETE || ev->user_data != i) return fail("flip event");
  return 0;
}

/* The format matrix (`--formats`). */
static int formats(int fd, uint32_t w, uint32_t h, struct drm_mode_modeinfo *mode) {
  static const struct { uint32_t fourcc, cpp; } table[] = {
    { 0x34325258u, 4 }, { 0x34325241u, 4 }, { 0x34324258u, 4 }, { 0x34324241u, 4 }, { 0x36314752u, 2 },
    { 0x20203852u, 1 }, { 0x38385247u, 2 }, { 0x30335258u, 4 }, { 0x30335241u, 4 }, { 0x30334258u, 4 },
    { 0x30334241u, 4 }, { 0x48344258u, 8 }, { 0x48344241u, 8 },
  };
  for (uint32_t f = 0; f < sizeof table / sizeof table[0]; f++) {
    /* A 32-bpp dumb buffer wide enough for the format's rows. */
    struct drm_mode_create_dumb cd = { .width = (w * table[f].cpp + 3) / 4, .height = h, .bpp = 32 };
    if (ioctl(fd, DRM_IOCTL_MODE_CREATE_DUMB, &cd) < 0) return fail("CREATE_DUMB (format)");
    struct drm_mode_map_dumb map = { .handle = cd.handle };
    if (ioctl(fd, DRM_IOCTL_MODE_MAP_DUMB, &map) < 0) return fail("MAP_DUMB (format)");
    uint8_t *bytes = mmap(NULL, cd.size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, (off_t)map.offset);
    if (bytes == MAP_FAILED) return fail("mmap (format)");
    for (uint32_t y = 0; y < h; y++) {
      for (uint32_t x = 0; x < w; x++) {
        for (uint32_t k = 0; k < table[f].cpp; k++) bytes[y * cd.pitch + x * table[f].cpp + k] = pattern_byte(x, y, k);
      }
    }
    uint32_t fb_id;
    if (framebuffer_of(fd, w, h, table[f].fourcc, cd.handle, cd.pitch, &fb_id)) return 1;
    uint32_t connector_id = CONNECTOR_ID;
    struct drm_mode_crtc crtc = {
      .set_connectors_ptr = (uint64_t)(uintptr_t)&connector_id, .count_connectors = 1,
      .crtc_id = CRTC_ID, .fb_id = fb_id, .mode_valid = 1, .mode = *mode,
    };
    if (ioctl(fd, DRM_IOCTL_MODE_SETCRTC, &crtc) < 0) return fail("SETCRTC (format)");
    union drm_wait_vblank wait = { .request = { .type = DRM_VBLANK_RELATIVE, .sequence = 2 } };
    if (ioctl(fd, DRM_IOCTL_WAIT_VBLANK, &wait) < 0) return fail("WAIT_VBLANK (format)");
    printf("format 0x%08x\n", table[f].fourcc);
    fflush(stdout);
    sleep_ms(500);
  }
  printf("formats ok\n");
  return 0;
}

int main(int argc, char **argv) {
  int matrix = argc > 1 && strcmp(argv[1], "--formats") == 0;
  int flips = argc > 1 && !matrix ? atoi(argv[1]) : 30;
  int hold = argc > 3 && strcmp(argv[2], "--hold") == 0 ? atoi(argv[3]) : 0;
  int fd = open("/dev/dri/card0", O_RDWR);
  if (fd < 0) return fail("open card0");
  if (ioctl(fd, DRM_IOCTL_SET_MASTER, 0) < 0) return fail("SET_MASTER");

  /* The smallest advertised mode keeps the dumb buffers small. */
  static struct drm_mode_modeinfo modes[MAX_MODES];
  struct drm_mode_get_connector conn = {
    .connector_id = CONNECTOR_ID, .count_modes = MAX_MODES, .modes_ptr = (uint64_t)(uintptr_t)modes,
  };
  if (ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR, &conn) < 0) return fail("GETCONNECTOR");
  if (conn.count_modes == 0 || conn.count_modes > MAX_MODES) return fail("mode count");
  struct drm_mode_modeinfo mode = modes[0];
  for (uint32_t i = 1; i < conn.count_modes; i++) {
    if ((uint64_t)modes[i].hdisplay * modes[i].vdisplay < (uint64_t)mode.hdisplay * mode.vdisplay) mode = modes[i];
  }
  uint32_t w = mode.hdisplay, h = mode.vdisplay;

  uint32_t handles[2], pitches[2], fbs[2];
  static const uint32_t colors[2] = { 0x00ff0000u, 0x000000ffu };
  for (int i = 0; i < 2; i++) {
    if (dumb(fd, w, h, colors[i], &handles[i], &pitches[i])) return 1;
    if (framebuffer(fd, w, h, handles[i], pitches[i], &fbs[i])) return 1;
  }

  uint32_t connector_id = CONNECTOR_ID;
  struct drm_mode_crtc crtc = {
    .set_connectors_ptr = (uint64_t)(uintptr_t)&connector_id, .count_connectors = 1,
    .crtc_id = CRTC_ID, .fb_id = fbs[0], .mode_valid = 1, .mode = mode,
  };
  if (ioctl(fd, DRM_IOCTL_MODE_SETCRTC, &crtc) < 0) return fail("SETCRTC");
  if (matrix) return formats(fd, w, h, &mode);

  /* A gamma ramp that halves every channel. */
  static uint16_t lut[3][256];
  for (int c = 0; c < 3; c++) {
    for (int i = 0; i < 256; i++) lut[c][i] = (uint16_t)(i * 0x101 / 2);
  }
  struct drm_mode_crtc_lut gamma = {
    .crtc_id = CRTC_ID, .gamma_size = 256, .red = (uint64_t)(uintptr_t)lut[0],
    .green = (uint64_t)(uintptr_t)lut[1], .blue = (uint64_t)(uintptr_t)lut[2],
  };
  if (ioctl(fd, DRM_IOCTL_MODE_SETGAMMA, &gamma) < 0) return fail("SETGAMMA");

  /* A white 64x64 cursor at (10, 20). */
  uint32_t cursor_handle, cursor_pitch;
  if (dumb(fd, CURSOR_SIZE, CURSOR_SIZE, 0xffffffffu, &cursor_handle, &cursor_pitch)) return 1;
  struct drm_mode_cursor cursor = {
    .flags = DRM_MODE_CURSOR_BO, .crtc_id = CRTC_ID, .width = CURSOR_SIZE, .height = CURSOR_SIZE, .handle = cursor_handle,
  };
  if (ioctl(fd, DRM_IOCTL_MODE_CURSOR, &cursor) < 0) return fail("CURSOR set");
  cursor = (struct drm_mode_cursor){ .flags = DRM_MODE_CURSOR_MOVE, .crtc_id = CRTC_ID, .x = 10, .y = 20 };
  if (ioctl(fd, DRM_IOCTL_MODE_CURSOR, &cursor) < 0) return fail("CURSOR move");

  for (int i = 0; i < flips; i++) {
    struct drm_mode_crtc_page_flip pf = {
      .crtc_id = CRTC_ID, .fb_id = fbs[(i + 1) % 2], .flags = DRM_MODE_PAGE_FLIP_EVENT, .user_data = (uint64_t)i,
    };
    if (ioctl(fd, DRM_IOCTL_MODE_PAGE_FLIP, &pf) < 0) return fail("PAGE_FLIP");
    struct drm_event_vblank ev;
    if (await_flip(fd, (uint64_t)i, &ev)) return 1;
    printf("flip %u %llu\n", ev.sequence, (unsigned long long)ev.tv_sec * 1000000ull + ev.tv_usec);
    fflush(stdout);
  }

  union drm_wait_vblank wait = { .request = { .type = DRM_VBLANK_RELATIVE, .sequence = 1 } };
  if (ioctl(fd, DRM_IOCTL_WAIT_VBLANK, &wait) < 0) return fail("WAIT_VBLANK");
  printf("vblank %u %llu\n", wait.reply.sequence,
      (unsigned long long)(uint32_t)wait.reply.tval_sec * 1000000ull + (uint32_t)wait.reply.tval_usec);
  printf("kms ok\n");
  if (hold > 0) {
    printf("kms hold\n");
    fflush(stdout);
    sleep_ms(hold);
  }
  return 0;
}
