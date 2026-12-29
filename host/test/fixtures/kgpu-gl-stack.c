/*
 * kgpu-gl-stack: the GLSL front end's worst cases on a guest pthread.
 *
 * WHY it exists: kandelo-gl compiles shaders in the calling thread, and a
 * guest pthread has musl's default 128 KiB stack in linear memory, with no
 * guard page below it (an overflow corrupts memory silently), on top of
 * the engine's own call stack. The front end bounds its recursion
 * (kandelo-glsl MAX_NESTING, iterative operator and else-if chains,
 * structure facts computed once); this program checks that its worst
 * cases fit a default thread. host/node/test/kgpu-gl-link.test.ts runs it.
 *
 * It makes a surfaceless ES 2 context, starts one pthread with default
 * attributes, and there paints the unused part of the thread's stack,
 * compiles each shape, and finds the deepest byte the compiles changed.
 * It prints one line per shape, `<name> status <0|1> log <length>`, then
 * `stack used <bytes> of <bytes>`, and exits 0 when every status is the
 * expected one and the paint below the stack's low end was left intact.
 */
#define _GNU_SOURCE
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define PAINT 0xA5
/* Room left unpainted below the painting frame, for the calls it makes. */
#define MARGIN 4096

static EGLDisplay dpy;
static EGLContext ctx;

/* A growing string. */
typedef struct {
  char *p;
  size_t len, cap;
} Buf;

static void put(Buf *b, const char *s) {
  size_t n = strlen(s);
  if (b->len + n + 1 > b->cap) {
    b->cap = (b->len + n + 1) * 2;
    b->p = realloc(b->p, b->cap);
    if (!b->p)
      abort();
  }
  memcpy(b->p + b->len, s, n + 1);
  b->len += n;
}

static void repeat(Buf *b, const char *s, int n) {
  for (int i = 0; i < n; i++)
    put(b, s);
}

static void putf(Buf *b, const char *fmt, int a, int c) {
  char tmp[128];
  snprintf(tmp, sizeof tmp, fmt, a, c);
  put(b, tmp);
}

/* MAX_NESTING (64) levels: a parenthesis and a unary minus are two. */
static char *nesting_expr(void) {
  Buf b = {0};
  put(&b, "precision highp float;\nconst float k = ");
  for (int j = 0; j < 2; j++) {
    repeat(&b, "(1.0 + 2.0 * -", 31);
    put(&b, "1.0");
    repeat(&b, ")", 31);
    put(&b, j == 0 ? ";\nvoid main() { float y = k * " : "; }\n");
  }
  return b.p;
}

static char *nesting_calls(int levels) {
  Buf b = {0};
  put(&b, "precision highp float;\nconst float k = ");
  repeat(&b, "max(1.0 + 2.0 * ", levels - 1);
  put(&b, "1.0");
  repeat(&b, ", 0.0)", levels - 1);
  put(&b, ";\nvoid main() {}\n");
  return b.p;
}

static char *nesting_blocks(void) {
  Buf b = {0};
  put(&b, "precision highp float;\nvoid main() { float x; ");
  repeat(&b, "{ if (x < 1.0) ", 30);
  put(&b, "x = 1.0;");
  repeat(&b, "}", 30);
  put(&b, " }\n");
  return b.p;
}

/* A 10,000-term sum, folded and evaluated. */
static char *sum_chain(void) {
  Buf b = {0};
  put(&b, "precision mediump float;\nconst float k = 1.0");
  repeat(&b, " + 1.0", 9999);
  put(&b, ";\nvoid main() { float x = k");
  repeat(&b, " + k * 2.0", 9999);
  put(&b, "; }\n");
  return b.p;
}

static char *else_if_chain(void) {
  Buf b = {0};
  put(&b, "precision mediump float;\nuniform float u;\nvoid main() { float x; if (u < 0.0) x = 0.0;");
  repeat(&b, " else if (u < 1.0) x = 1.0;", 1999);
  put(&b, " else x = 2.0; gl_FragColor = vec4(x); }\n");
  return b.p;
}

static char *call_chain(void) {
  Buf b = {0};
  put(&b, "precision mediump float;\nvoid f0() {}");
  for (int i = 1; i < 2000; i++)
    putf(&b, " void f%d() { f%d(); }", i, i - 1);
  put(&b, "\nvoid main() { f1999(); }\n");
  return b.p;
}

/* `struct S0 { float x; };` and `levels` more, each with `fan_out`
 * fields of the one before; with `consts`, a constant of each built from
 * the one before. */
static void nested_structs(Buf *b, int levels, int fan_out, int consts) {
  static const char *names[] = {"a", "b", "c", "d", "e", "f", "g", "h"};
  put(b, "precision mediump float; struct S0 { float x; };");
  if (consts)
    put(b, " const S0 c0 = S0(1.0);");
  for (int k = 1; k <= levels; k++) {
    putf(b, " struct S%d { S%d ", k, k - 1);
    for (int f = 0; f < fan_out; f++) {
      put(b, names[f]);
      put(b, f + 1 < fan_out ? ", " : "; };");
    }
    if (consts) {
      putf(b, " const S%d c%d = ", k, k);
      putf(b, "S%d(c%d", k, k - 1);
      for (int f = 1; f < fan_out; f++)
        putf(b, ", c%d", k - 1, 0);
      put(b, ");");
    }
  }
}

static char *deep_struct_chain(void) {
  Buf b = {0};
  nested_structs(&b, 16000, 1, 1);
  put(&b, " const S15999 d = c16000.a; void main() {}\n");
  return b.p;
}

static char *doubling_constants(void) {
  Buf b = {0};
  nested_structs(&b, 30, 2, 1);
  put(&b, " void main() {}\n");
  return b.p;
}

static char *fan_out_walk(void) {
  Buf b = {0};
  nested_structs(&b, 12, 8, 0);
  put(&b, " void main() { S12 v; }\n");
  return b.p;
}

static const struct {
  const char *name;
  char *(*make)(void);
  int expect;
} shapes[] = {
    {"nesting_expr", nesting_expr, 1},
    {"nesting_blocks", nesting_blocks, 1},
    {"sum_chain", sum_chain, 1},
    {"else_if_chain", else_if_chain, 1},
    {"call_chain", call_chain, 1},
    {"deep_struct_chain", deep_struct_chain, 1},
    {"doubling_constants", doubling_constants, 0},
    {"fan_out_walk", fan_out_walk, 1},
};

static int compile(const char *name, const char *src, int expect) {
  GLuint s = glCreateShader(GL_FRAGMENT_SHADER);
  glShaderSource(s, 1, &src, NULL);
  glCompileShader(s);
  GLint status = -1, log = -1;
  glGetShaderiv(s, GL_COMPILE_STATUS, &status);
  glGetShaderiv(s, GL_INFO_LOG_LENGTH, &log);
  printf("%s status %d log %d\n", name, status, log);
  if (status != expect) {
    char text[512] = "";
    glGetShaderInfoLog(s, sizeof text, NULL, text);
    printf("  unexpected; log: %s\n", text);
  }
  glDeleteShader(s);
  return status == expect && glGetError() == GL_NO_ERROR;
}

static void *thread(void *arg) {
  (void)arg;
  pthread_attr_t attr;
  void *low;
  size_t size;
  if (pthread_getattr_np(pthread_self(), &attr) || pthread_attr_getstack(&attr, &low, &size)) {
    printf("no stack bounds\n");
    return (void *)1;
  }
  volatile unsigned char here = 0;
  unsigned char *lo = low, *hi = lo + size;
  unsigned char *limit = (unsigned char *)&here - MARGIN;
  if (limit <= lo || (unsigned char *)&here >= hi) {
    printf("frame outside the stack\n");
    return (void *)1;
  }
  for (volatile unsigned char *p = lo; p < limit; p++)
    *p = PAINT;

  int ok = eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, ctx) == EGL_TRUE;
  if (!ok)
    printf("eglMakeCurrent error 0x%x\n", (unsigned)eglGetError());
  for (size_t i = 0; ok && i < sizeof shapes / sizeof shapes[0]; i++) {
    char *src = shapes[i].make();
    ok &= compile(shapes[i].name, src, shapes[i].expect);
    free(src);
  }
  /* 63 nested calls with operator chains in them compile (the limit is
   * reached with the initializer's own level); 65 fail, cleanly. */
  for (int calls = 63; ok && calls <= 65; calls += 2) {
    char *src = nesting_calls(calls + 1);
    char name[32];
    snprintf(name, sizeof name, "nested_calls_%d", calls);
    ok &= compile(name, src, calls == 63);
    free(src);
  }
  eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);

  unsigned char *deepest = lo;
  while (deepest < limit && *deepest == PAINT)
    deepest++;
  printf("stack used %zu of %zu\n", (size_t)(hi - deepest), size);
  if (deepest == lo) {
    printf("the paint at the stack's low end was overwritten\n");
    ok = 0;
  }
  return ok ? NULL : (void *)1;
}

int main(void) {
  dpy = eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, NULL);
  EGLint major, minor;
  if (dpy == EGL_NO_DISPLAY || !eglInitialize(dpy, &major, &minor)) {
    printf("no display 0x%x\n", (unsigned)eglGetError());
    return 1;
  }
  static const EGLint attribs[] = {EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE};
  ctx = eglCreateContext(dpy, EGL_NO_CONFIG_KHR, EGL_NO_CONTEXT, attribs);
  if (ctx == EGL_NO_CONTEXT) {
    printf("no context 0x%x\n", (unsigned)eglGetError());
    return 1;
  }
  pthread_t t;
  void *result = (void *)1;
  if (pthread_create(&t, NULL, thread, NULL) || pthread_join(t, &result))
    return 1;
  eglDestroyContext(dpy, ctx);
  eglTerminate(dpy);
  return result == NULL ? 0 : 1;
}
