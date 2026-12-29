/*
 * kgpu-park-signal: a kgpu submission parked on another source's fence is
 * interruptible (Rust GPU slice 5 ruling F18, Task 6 review I2; Task 7
 * review M6), for host/node/test/kgpu-display.test.ts.
 *
 * On a kgpu display machine whose GPU worker sends no vblanks (the
 * `stopVblanks` test hook), an atomic flip of a kgpu BO stays pending, and
 * so does its out-fence. The program imports that out-fence into the BO's
 * dma-buf as its writer, so a kgpu submission that lists the BO parks on
 * it (ruling G8). A forked child then signals the parent:
 *
 *   argv[1] "eintr":   SIGUSR1 without SA_RESTART. The raw kgpu call
 *                      answers -EINTR; it prints `submit <answer>`.
 *   argv[1] "restart": SIGUSR1 with SA_RESTART, then SIGKILL. The raw call
 *                      still answers -EINTR (the import has no libc restart
 *                      path), and the program re-issues it as the driver
 *                      does; it parks again until SIGKILL ends it.
 *
 * The import is completed by JavaScript, not libc's syscall trampoline,
 * so the kernel leaves an interrupting signal pending (defect D1). The
 * program delivers it at once with libc's `__wasm_posix_signal_checkpoint`,
 * exactly as kandelo-gl's `kgpu::raw` does, so the handler runs before
 * `submit` is printed. The handler writes `handler` with write(2). A
 * re-issue that answers -EINTR without a new handler run would spin; the
 * program reports that as `spin`.
 *
 * Raw ioctls with the Linux uAPI structs (wasm32 layouts) and the raw
 * `kandelo.kgpu.v2` import, so the driver's own EINTR retry (kandelo-gl
 * `retry_interrupted`) is not in the way.
 */
#include <errno.h>
#include <fcntl.h>
#include <kandelo/kgpu_stream.h>
#include <kandelo/kgpu_v2.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <time.h>
#include <unistd.h>

#define DRM_IOCTL_SET_MASTER         0x0000641eu
#define DRM_IOCTL_SET_CLIENT_CAP     0x4010640du
#define DRM_IOCTL_PRIME_HANDLE_TO_FD 0xc00c642du
#define DRM_IOCTL_MODE_SETCRTC       0xc06864a2u
#define DRM_IOCTL_MODE_GETCONNECTOR  0xc05064a7u
#define DRM_IOCTL_MODE_ADDFB2        0xc06864b8u
#define DRM_IOCTL_MODE_ATOMIC        0xc03864bcu
#define DRM_IOCTL_WPK_CREATE_GPU_BO  0xc01064e0u
#define DMA_BUF_IOCTL_IMPORT_SYNC_FILE 0x40086203u

#define DRM_FORMAT_XRGB8888 0x34325258u
#define DRM_CLIENT_CAP_ATOMIC 3
#define DRM_MODE_ATOMIC_NONBLOCK 0x0200u
#define DMA_BUF_SYNC_WRITE 2u
#define CRTC_ID 1u
#define CONNECTOR_ID 3u
#define PRIMARY_PLANE_ID 4u
/* runtime-core dri::kms property ids (DRM_IOCTL_MODE_GETPROPERTY names
 * them FB_ID and OUT_FENCE_PTR). */
#define PROP_FB_ID 13u
#define PROP_OUT_FENCE_PTR 27u
#define MAX_MODES 64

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

struct drm_mode_fb_cmd2 {
  uint32_t fb_id, width, height, pixel_format, flags;
  uint32_t handles[4], pitches[4], offsets[4];
  uint64_t modifier[4];
};

struct drm_mode_atomic {
  uint32_t flags, count_objs;
  uint64_t objs_ptr, count_props_ptr, props_ptr, prop_values_ptr, reserved, user_data;
};

struct gpu_bo_create { uint32_t width, height, format, usage; };
struct drm_set_client_cap { uint64_t capability, value; };
struct drm_prime_handle { uint32_t handle, flags; int32_t fd; };
struct dma_buf_import_sync_file { uint32_t flags; int32_t fd; };

/* libc's signal checkpoint (libc/glue/channel_syscall.c). */
void __wasm_posix_signal_checkpoint(void);

static volatile sig_atomic_t handled;

static void handler(int signal) {
  (void)signal;
  static const char line[] = "handler\n";
  write(1, line, sizeof line - 1);
  handled++;
}

/* One raw kgpu call; an interrupting signal is delivered before it returns. */
static int kgpu(void *arg, int size, int op) {
  int r = __kandelo_kgpu_v2(arg, size, op);
  if (r == -EINTR) __wasm_posix_signal_checkpoint();
  return r;
}

static int fail(const char *what) {
  printf("kgpu-park-signal: %s failed: %d\n", what, -errno);
  return 1;
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  int restart = argc > 1 && strcmp(argv[1], "restart") == 0;
  int fd = open("/dev/dri/card0", O_RDWR);
  if (fd < 0) return fail("open card0");
  if (ioctl(fd, DRM_IOCTL_SET_MASTER, 0) < 0) return fail("SET_MASTER");
  struct drm_set_client_cap cap = { DRM_CLIENT_CAP_ATOMIC, 1 };
  if (ioctl(fd, DRM_IOCTL_SET_CLIENT_CAP, &cap) < 0) return fail("SET_CLIENT_CAP");

  static struct drm_mode_modeinfo modes[MAX_MODES];
  struct drm_mode_get_connector conn = {
    .connector_id = CONNECTOR_ID, .count_modes = MAX_MODES, .modes_ptr = (uint64_t)(uintptr_t)modes,
  };
  if (ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR, &conn) < 0 || conn.count_modes == 0) return fail("GETCONNECTOR");
  struct drm_mode_modeinfo mode = modes[0];
  for (uint32_t i = 1; i < conn.count_modes && i < MAX_MODES; i++) {
    if ((uint64_t)modes[i].hdisplay * modes[i].vdisplay < (uint64_t)mode.hdisplay * mode.vdisplay) mode = modes[i];
  }

  struct gpu_bo_create bo = { mode.hdisplay, mode.vdisplay, DRM_FORMAT_XRGB8888, 5 };
  if (ioctl(fd, DRM_IOCTL_WPK_CREATE_GPU_BO, &bo) < 0) return fail("CREATE_GPU_BO");
  /* WpkDrmGpuBoCreate answers the handle in `format` and the pitch in `usage`. */
  uint32_t handle = bo.format, pitch = bo.usage;
  struct drm_mode_fb_cmd2 fb = { .width = mode.hdisplay, .height = mode.vdisplay, .pixel_format = DRM_FORMAT_XRGB8888 };
  fb.handles[0] = handle;
  fb.pitches[0] = pitch;
  if (ioctl(fd, DRM_IOCTL_MODE_ADDFB2, &fb) < 0) return fail("ADDFB2");
  uint32_t connector_id = CONNECTOR_ID;
  struct drm_mode_crtc crtc = {
    .set_connectors_ptr = (uint64_t)(uintptr_t)&connector_id, .count_connectors = 1,
    .crtc_id = CRTC_ID, .fb_id = fb.fb_id, .mode_valid = 1, .mode = mode,
  };
  if (ioctl(fd, DRM_IOCTL_MODE_SETCRTC, &crtc) < 0) return fail("SETCRTC");

  /* A non-blocking flip with an out-fence: pending while no vblank comes. */
  int32_t out_fence = -1;
  uint32_t objs[2] = { CRTC_ID, PRIMARY_PLANE_ID };
  uint32_t counts[2] = { 1, 1 };
  uint32_t props[2] = { PROP_OUT_FENCE_PTR, PROP_FB_ID };
  uint64_t values[2] = { (uint64_t)(uintptr_t)&out_fence, fb.fb_id };
  struct drm_mode_atomic atomic = {
    .flags = DRM_MODE_ATOMIC_NONBLOCK, .count_objs = 2, .objs_ptr = (uint64_t)(uintptr_t)objs,
    .count_props_ptr = (uint64_t)(uintptr_t)counts, .props_ptr = (uint64_t)(uintptr_t)props,
    .prop_values_ptr = (uint64_t)(uintptr_t)values,
  };
  if (ioctl(fd, DRM_IOCTL_MODE_ATOMIC, &atomic) < 0 || out_fence < 0) return fail("ATOMIC");

  /* The out-fence becomes the BO's writer. */
  struct drm_prime_handle prime = { .handle = handle, .flags = O_CLOEXEC | O_RDWR, .fd = -1 };
  if (ioctl(fd, DRM_IOCTL_PRIME_HANDLE_TO_FD, &prime) < 0) return fail("PRIME_HANDLE_TO_FD");
  struct dma_buf_import_sync_file import = { DMA_BUF_SYNC_WRITE, out_fence };
  if (ioctl(prime.fd, DMA_BUF_IOCTL_IMPORT_SYNC_FILE, &import) < 0) return fail("IMPORT_SYNC_FILE");

  struct kgpu2_context_create create = {0};
  int r = __kandelo_kgpu_v2(&create, sizeof create, KGPU2_OP_CONTEXT_CREATE);
  if (r != 0) { printf("create %d\n", r); return 1; }
  static uint8_t stream[16] __attribute__((aligned(16)));
  struct kgpu_stream_header header = {
    .magic = KGPU_STREAM_MAGIC, .version = KGPU_STREAM_VERSION, .reserved = 0, .context = create.context, .record_bytes = 0,
  };
  memcpy(stream, &header, sizeof header);
  struct kgpu2_buffer buffer = {
    .addr = 0, .len = 0, .access = KGPU2_ACCESS_BO | KGPU2_ACCESS_READ, .fd = fd, .handle = handle,
  };
  struct kgpu2_submit submit = {
    .context = create.context, .stream_addr = (uintptr_t)stream, .stream_len = sizeof stream,
    .buffer_count = 1, .buffers_addr = (uintptr_t)&buffer,
  };

  struct sigaction action;
  memset(&action, 0, sizeof action);
  action.sa_handler = handler;
  action.sa_flags = restart ? SA_RESTART : 0;
  sigemptyset(&action.sa_mask);
  if (sigaction(SIGUSR1, &action, NULL) < 0) return fail("sigaction");

  pid_t parent = getpid();
  pid_t child = fork();
  if (child < 0) return fail("fork");
  if (child == 0) {
    struct timespec pause = { 0, 300 * 1000 * 1000 };
    nanosleep(&pause, NULL);
    kill(parent, SIGUSR1);
    if (restart) {
      nanosleep(&pause, NULL);
      kill(parent, SIGKILL);
    }
    _exit(0);
  }
  printf("parking\n");
  r = kgpu(&submit, sizeof submit, KGPU2_OP_SUBMIT);
  printf("submit %d\n", r);
  if (!restart) return r == -EINTR && handled == 1 ? 0 : 1;
  /* Re-issue as the driver does (drmIoctl's loop); each -EINTR must have
   * run a handler, or the loop spins on a signal never delivered. */
  while (r == -EINTR) {
    sig_atomic_t before = handled;
    r = kgpu(&submit, sizeof submit, KGPU2_OP_SUBMIT);
    if (r == -EINTR && handled == before) { printf("spin\n"); return 1; }
  }
  printf("submit %d\n", r);
  return 1;
}
