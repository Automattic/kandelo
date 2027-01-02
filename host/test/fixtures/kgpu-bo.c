/*
 * kgpu-bo: a kgpu BO survives a GPU device restart (Rust GPU slice 5
 * rulings G6 and G9), for host/test/kgpu-host.test.ts `bo_crash`.
 *
 * On a kgpu display computer it makes one GPU BO through the DRM render
 * node, then runs rounds: each creates a kgpu context, submits a clear and
 * readback whose buffer table lists the BO by its GEM handle (a
 * `kandelo.kgpu.v2` BO entry), waits, and destroys the context, printing
 * `round <n> <create> <submit> <wait>` (0 or a negative errno). The test
 * kills the GPU worker after the first round. A round in flight then fails
 * with EIO, and a context create waits until the kernel has restarted the
 * device (slice 7 Task 3: it answered ENODEV before). Once the test has
 * seen the restart it writes a byte to stdin. A round after the restart
 * succeeds only if the new executor was given the BO again (an executor
 * that does not know a listed BO faults the whole device). The program
 * then prints `recovered` and exits 0, or exits 1 after `ROUNDS` rounds
 * without recovering.
 */
#include <errno.h>
#include <fcntl.h>
#include <kandelo/kgpu_stream.h>
#include <kandelo/kgpu_v2.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <time.h>
#include <unistd.h>

/* wasm_posix_shared::dri::DRM_IOCTL_KANDELO_CREATE_GPU_BO and its argument
 * (KandeloDrmGpuBoCreate: format and usage come back as handle and stride). */
#define DRM_IOCTL_KANDELO_CREATE_GPU_BO 0xc01064e0u
#define DRM_FORMAT_ARGB8888 0x34325241u
#define ROUNDS 4000

struct gpu_bo_create {
  uint32_t width, height, format, usage;
};

static uint8_t stream[256] __attribute__((aligned(64)));
static size_t stream_len;
static uint8_t pixels[16 * 4];

static void record(uint16_t op, const void *payload, uint32_t len) {
  struct kgpu_record_header h = {.op = op, .flags = 0, .len = len};
  memcpy(stream + stream_len, &h, sizeof h);
  memcpy(stream + stream_len + sizeof h, payload, len);
  stream_len += sizeof h + len;
}

static void encode(uint32_t context) {
  stream_len = sizeof(struct kgpu_stream_header);
  struct kgpu_surface_create surface = {1, 4, 4};
  record(KGPU_OP_SURFACE_CREATE, &surface, sizeof surface);
  struct kgpu_surface_bind bind = {1};
  record(KGPU_OP_SURFACE_BIND, &bind, sizeof bind);
  struct kgpu_clear clear = {KGPU_CLEAR_COLOR_BIT};
  record(KGPU_OP_CLEAR, &clear, sizeof clear);
  struct kgpu_read_pixels read = {0, 0, 4, 4, 0x1401 /* UNSIGNED_BYTE */, 0};
  record(KGPU_OP_READ_PIXELS, &read, sizeof read);
  struct kgpu_stream_header header = {
      .magic = KGPU_STREAM_MAGIC,
      .version = KGPU_STREAM_VERSION,
      .reserved = 0,
      .context = context,
      .record_bytes = (uint32_t)(stream_len - sizeof header),
  };
  memcpy(stream, &header, sizeof header);
}

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);
  int drm = open("/dev/dri/renderD128", O_RDWR | O_CLOEXEC);
  if (drm < 0) {
    printf("open %d\n", -errno);
    return 1;
  }
  struct gpu_bo_create bo = {64, 64, DRM_FORMAT_ARGB8888, 5};
  if (ioctl(drm, DRM_IOCTL_KANDELO_CREATE_GPU_BO, &bo) != 0) {
    printf("bo %d\n", -errno);
    return 1;
  }
  printf("bo %u %u\n", bo.format, bo.usage);
  /* The test's restart notice arrives on stdin, read without blocking. */
  fcntl(0, F_SETFL, fcntl(0, F_GETFL) | O_NONBLOCK);
  int failed = 0, restarted = 0;
  for (int n = 0; n < ROUNDS; n++) {
    char notice;
    if (!restarted && read(0, &notice, 1) == 1) restarted = 1;
    struct kgpu2_context_create create = {0};
    int c = __kandelo_kgpu_v2(&create, sizeof create, KGPU2_OP_CONTEXT_CREATE);
    int s = c, w = c;
    if (c == 0) {
      encode(create.context);
      struct kgpu2_buffer buffers[2] = {
          {.addr = (uintptr_t)pixels, .len = sizeof pixels, .access = KGPU2_ACCESS_WRITE, .fd = -1, .handle = 0},
          {.addr = 0, .len = 0, .access = KGPU2_ACCESS_BO | KGPU2_ACCESS_READ | KGPU2_ACCESS_WRITE, .fd = drm,
           .handle = bo.format},
      };
      struct kgpu2_submit submit = {
          .context = create.context,
          .stream_addr = (uintptr_t)stream,
          .stream_len = (uint32_t)stream_len,
          .buffer_count = 2,
          .buffers_addr = (uintptr_t)buffers,
      };
      s = __kandelo_kgpu_v2(&submit, sizeof submit, KGPU2_OP_SUBMIT);
      w = s;
      if (s == 0) {
        struct kgpu2_wait wait = {.context = create.context, .seqno = submit.seqno, .timeout_ns = -1};
        w = __kandelo_kgpu_v2(&wait, sizeof wait, KGPU2_OP_WAIT);
      }
      struct kgpu2_context_destroy destroy = {.context = create.context};
      __kandelo_kgpu_v2(&destroy, sizeof destroy, KGPU2_OP_CONTEXT_DESTROY);
    }
    printf("round %d %d %d %d\n", n, c, s, w);
    if (c != 0 || s != 0 || w != 0) {
      failed = 1;
    } else if (failed || restarted) {
      printf("recovered\n");
      return 0;
    }
    struct timespec pause = {0, 5 * 1000 * 1000};
    nanosleep(&pause, NULL);
  }
  return 1;
}
