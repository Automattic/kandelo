/*
 * kgpu-atomic-dumb: blocking atomic KMS commits of dumb buffers on a kgpu
 * display machine, as wlroots' pixman renderer makes them (Rust GPU
 * slice 7 Task 2, blocker B1), for host/node/test/kgpu-display.test.ts.
 *
 * It masters card0, takes the atomic client cap, and lights the CRTC with
 * one blocking commit (ALLOW_MODESET, no NONBLOCK, no event) that sets the
 * mode, routes the connector and shows a dumb buffer on the primary plane.
 * Then it makes `argv[1]` (default 10) blocking page flips between two
 * dumb buffers, each one blocking commit of the primary plane's FB_ID.
 * It prints `atomic modeset`, `atomic flip <n>` for each flip and
 * `atomic ok`.
 *
 * A blocking commit parks its caller until the vblank that completes its
 * flip. On a display machine that vblank is the GPU worker's, and only the
 * display records the commit queued start that worker; no other call of
 * this program touches the GPU. So a commit whose records wait for some
 * later kernel entry never completes, and the program hangs at
 * `atomic modeset`.
 *
 * Raw ioctls with the Linux uAPI structs (wasm32 layouts), as
 * kgpu-kms-dumb.c, so the program links nothing beyond libc. Properties
 * are looked up by name, as libdrm users do; the object ids are Kandelo's
 * one CRTC, connector and primary plane, as kgpu-kms-dumb.c names them.
 */
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

#define DRM_IOCTL_SET_MASTER              0x0000641eu
#define DRM_IOCTL_SET_CLIENT_CAP          0x4010640du
#define DRM_IOCTL_MODE_GETCONNECTOR       0xc05064a7u
#define DRM_IOCTL_MODE_GETPROPERTY        0xc04064aau
#define DRM_IOCTL_MODE_CREATE_DUMB        0xc02064b2u
#define DRM_IOCTL_MODE_MAP_DUMB           0xc01064b3u
#define DRM_IOCTL_MODE_ADDFB2             0xc06864b8u
#define DRM_IOCTL_MODE_OBJ_GETPROPERTIES  0xc02064b9u
#define DRM_IOCTL_MODE_ATOMIC             0xc03864bcu
#define DRM_IOCTL_MODE_CREATEPROPBLOB     0xc01064bdu

#define DRM_CLIENT_CAP_ATOMIC 3u
#define DRM_MODE_ATOMIC_ALLOW_MODESET 0x0400u
#define DRM_MODE_OBJECT_CRTC 0xccccccccu
#define DRM_MODE_OBJECT_CONNECTOR 0xc0c0c0c0u
#define DRM_MODE_OBJECT_PLANE 0xeeeeeeeeu
#define DRM_FORMAT_XRGB8888 0x34325258u
#define CRTC_ID 1u
#define CONNECTOR_ID 3u
#define PRIMARY_PLANE_ID 4u
#define MAX_MODES 64
#define MAX_PROPS 64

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

struct drm_set_client_cap { uint64_t capability, value; };

struct drm_mode_get_property {
  uint64_t values_ptr, enum_blob_ptr;
  uint32_t prop_id, flags;
  char name[32];
  uint32_t count_values, count_enum_blobs;
};

struct drm_mode_obj_get_properties {
  uint64_t props_ptr, prop_values_ptr;
  uint32_t count_props, obj_id, obj_type, pad;
};

struct drm_mode_create_blob { uint64_t data; uint32_t length, blob_id; };

struct drm_mode_create_dumb {
  uint32_t height, width, bpp, flags;
  uint32_t handle, pitch;
  uint64_t size;
};

struct drm_mode_map_dumb { uint32_t handle, pad; uint64_t offset; };

struct drm_mode_fb_cmd2 {
  uint32_t fb_id, width, height, pixel_format, flags;
  uint32_t handles[4], pitches[4], offsets[4];
  uint64_t modifier[4];
};

struct drm_mode_atomic {
  uint32_t flags, count_objs;
  uint64_t objs_ptr, count_props_ptr, props_ptr, prop_values_ptr, reserved, user_data;
};

static int fail(const char *what) {
  printf("kgpu-atomic-dumb: %s failed: %s\n", what, strerror(errno));
  return 1;
}

/* The id of `object`'s property `name`, or 0. */
static uint32_t prop(int fd, uint32_t object, uint32_t type, const char *name) {
  static uint32_t ids[MAX_PROPS];
  static uint64_t values[MAX_PROPS];
  struct drm_mode_obj_get_properties props = {
    .props_ptr = (uint64_t)(uintptr_t)ids, .prop_values_ptr = (uint64_t)(uintptr_t)values,
    .count_props = MAX_PROPS, .obj_id = object, .obj_type = type,
  };
  if (ioctl(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES, &props) < 0) return 0;
  for (uint32_t i = 0; i < props.count_props && i < MAX_PROPS; i++) {
    struct drm_mode_get_property p = { .prop_id = ids[i] };
    if (ioctl(fd, DRM_IOCTL_MODE_GETPROPERTY, &p) == 0 && strncmp(p.name, name, sizeof p.name) == 0) return ids[i];
  }
  return 0;
}

/* A dumb buffer of `width` x `height` filled with `pixel`, and its
 * framebuffer. */
static int dumb_fb(int fd, uint32_t width, uint32_t height, uint32_t pixel, uint32_t *fb_id) {
  struct drm_mode_create_dumb cd = { .width = width, .height = height, .bpp = 32 };
  if (ioctl(fd, DRM_IOCTL_MODE_CREATE_DUMB, &cd) < 0) return fail("CREATE_DUMB");
  struct drm_mode_map_dumb map = { .handle = cd.handle };
  if (ioctl(fd, DRM_IOCTL_MODE_MAP_DUMB, &map) < 0) return fail("MAP_DUMB");
  uint32_t *pixels = mmap(NULL, cd.size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, (off_t)map.offset);
  if (pixels == MAP_FAILED) return fail("mmap");
  for (uint64_t i = 0; i < cd.size / 4; i++) pixels[i] = pixel;
  struct drm_mode_fb_cmd2 fb = { .width = width, .height = height, .pixel_format = DRM_FORMAT_XRGB8888 };
  fb.handles[0] = cd.handle;
  fb.pitches[0] = cd.pitch;
  if (ioctl(fd, DRM_IOCTL_MODE_ADDFB2, &fb) < 0) return fail("ADDFB2");
  *fb_id = fb.fb_id;
  return 0;
}

/* One blocking atomic commit of `count` (object, property, value) rows,
 * grouped by object in order, as drmModeAtomicCommit lays them out. */
static int commit(int fd, uint32_t flags, const uint32_t (*rows)[2], const uint64_t *values, uint32_t count) {
  uint32_t objs[4], counts[4], props[32];
  uint32_t nobjs = 0;
  for (uint32_t i = 0; i < count; i++) {
    if (nobjs == 0 || objs[nobjs - 1] != rows[i][0]) {
      objs[nobjs] = rows[i][0];
      counts[nobjs++] = 0;
    }
    counts[nobjs - 1]++;
    props[i] = rows[i][1];
  }
  struct drm_mode_atomic req = {
    .flags = flags, .count_objs = nobjs, .objs_ptr = (uint64_t)(uintptr_t)objs,
    .count_props_ptr = (uint64_t)(uintptr_t)counts, .props_ptr = (uint64_t)(uintptr_t)props,
    .prop_values_ptr = (uint64_t)(uintptr_t)values,
  };
  return ioctl(fd, DRM_IOCTL_MODE_ATOMIC, &req);
}

int main(int argc, char **argv) {
  int flips = argc > 1 ? atoi(argv[1]) : 10;
  setvbuf(stdout, NULL, _IONBF, 0);
  int fd = open("/dev/dri/card0", O_RDWR);
  if (fd < 0) return fail("open card0");
  if (ioctl(fd, DRM_IOCTL_SET_MASTER, 0) < 0) return fail("SET_MASTER");
  struct drm_set_client_cap cap = { DRM_CLIENT_CAP_ATOMIC, 1 };
  if (ioctl(fd, DRM_IOCTL_SET_CLIENT_CAP, &cap) < 0) return fail("SET_CLIENT_CAP");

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
  struct drm_mode_create_blob blob = { .data = (uint64_t)(uintptr_t)&mode, .length = sizeof mode };
  if (ioctl(fd, DRM_IOCTL_MODE_CREATEPROPBLOB, &blob) < 0) return fail("CREATEPROPBLOB");

  uint32_t fbs[2];
  if (dumb_fb(fd, w, h, 0x00ff0000u, &fbs[0]) || dumb_fb(fd, w, h, 0x000000ffu, &fbs[1])) return 1;

  const uint32_t mode_id = prop(fd, CRTC_ID, DRM_MODE_OBJECT_CRTC, "MODE_ID");
  const uint32_t active = prop(fd, CRTC_ID, DRM_MODE_OBJECT_CRTC, "ACTIVE");
  const uint32_t conn_crtc = prop(fd, CONNECTOR_ID, DRM_MODE_OBJECT_CONNECTOR, "CRTC_ID");
  const char *plane_names[] = { "FB_ID", "CRTC_ID", "SRC_X", "SRC_Y", "SRC_W", "SRC_H",
    "CRTC_X", "CRTC_Y", "CRTC_W", "CRTC_H" };
  uint32_t plane[10];
  for (int i = 0; i < 10; i++) {
    plane[i] = prop(fd, PRIMARY_PLANE_ID, DRM_MODE_OBJECT_PLANE, plane_names[i]);
    if (plane[i] == 0) return fail(plane_names[i]);
  }
  if (!mode_id || !active || !conn_crtc) return fail("CRTC or connector property");

  const uint32_t modeset[13][2] = {
    { CRTC_ID, mode_id }, { CRTC_ID, active }, { CONNECTOR_ID, conn_crtc },
    { PRIMARY_PLANE_ID, plane[0] }, { PRIMARY_PLANE_ID, plane[1] }, { PRIMARY_PLANE_ID, plane[2] },
    { PRIMARY_PLANE_ID, plane[3] }, { PRIMARY_PLANE_ID, plane[4] }, { PRIMARY_PLANE_ID, plane[5] },
    { PRIMARY_PLANE_ID, plane[6] }, { PRIMARY_PLANE_ID, plane[7] }, { PRIMARY_PLANE_ID, plane[8] },
    { PRIMARY_PLANE_ID, plane[9] },
  };
  const uint64_t modeset_values[13] = {
    blob.blob_id, 1, CRTC_ID, fbs[0], CRTC_ID, 0, 0, (uint64_t)w << 16, (uint64_t)h << 16, 0, 0, w, h,
  };
  if (commit(fd, DRM_MODE_ATOMIC_ALLOW_MODESET, modeset, modeset_values, 13) < 0) return fail("atomic modeset");
  printf("atomic modeset\n");

  for (int i = 1; i <= flips; i++) {
    const uint32_t flip[1][2] = { { PRIMARY_PLANE_ID, plane[0] } };
    const uint64_t flip_values[1] = { fbs[i & 1] };
    if (commit(fd, 0, flip, flip_values, 1) < 0) return fail("atomic flip");
    printf("atomic flip %d\n", i);
  }
  printf("atomic ok\n");
  return 0;
}
