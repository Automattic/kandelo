/*
 * EGLImages of GL objects across two contexts of one process (Rust GPU
 * slice 5 Task 12, EGL 1.5 section 3.9), on the surfaceless display.
 *
 * Context A fills a 64x64 RGBA texture green, makes it an EGLImage
 * (EGL_GL_TEXTURE_2D, EGL_IMAGE_PRESERVED) and deletes the texture.
 * Context B, unshared, makes a texture sibling of the image and draws it:
 * 0 255 0 255. B then makes a renderbuffer sibling and clears it blue
 * through a framebuffer object; A makes a texture sibling of its own and
 * draws it: 0 0 255 255, the write through B's sibling seen through A's.
 * Then A clears an RGBA4 renderbuffer magenta, makes it an EGLImage
 * (EGL_GL_RENDERBUFFER) and B samples it as a texture: 255 0 255 255.
 * Red and half-float images (stream version 23, slice 6 Task 8): A fills
 * a GL_EXT_texture_rg RED texture with 128 and makes it an image, which B
 * samples as (R, 0, 0, 1): 128 0 0 255; A clears an RGBA16F renderbuffer
 * (GL_EXT_color_buffer_half_float) to 0.25 0.5 0.75 1, whose image moves
 * into an RGBA16F texture, and B samples it: 64 128 191 255, give or take
 * the last bit of each component's conversion to bytes.
 * Each check reads exact bytes but the half-float one; the program prints
 * "gl image ok".
 *
 * Links the Rust driver alone (scripts/build-programs.sh, kgpu-gl-*.c).
 */
#define EGL_EGLEXT_PROTOTYPES
#define GL_GLEXT_PROTOTYPES
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <GLES2/gl2ext.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define SIZE 64

static EGLDisplay dpy;
static EGLConfig config;

static int fail(const char *call, unsigned error) {
  printf("kgpu-gl-image: %s failed: 0x%x\n", call, error);
  return 1;
}

/* A context current on a SIZE x SIZE pbuffer of its own. */
static EGLContext context_with_pbuffer(EGLSurface *surface) {
  const EGLint surface_attribs[] = {EGL_WIDTH, SIZE, EGL_HEIGHT, SIZE, EGL_NONE};
  const EGLint context_attribs[] = {EGL_CONTEXT_MAJOR_VERSION, 2, EGL_NONE};
  *surface = eglCreatePbufferSurface(dpy, config, surface_attribs);
  EGLContext context = eglCreateContext(dpy, config, EGL_NO_CONTEXT, context_attribs);
  if (*surface == EGL_NO_SURFACE || context == EGL_NO_CONTEXT) return EGL_NO_CONTEXT;
  return context;
}

static GLuint shader(GLenum type, const char *source) {
  GLuint s = glCreateShader(type);
  glShaderSource(s, 1, &source, NULL);
  glCompileShader(s);
  GLint ok = 0;
  glGetShaderiv(s, GL_COMPILE_STATUS, &ok);
  return ok ? s : 0;
}

/* Draw texture `texture` over the current pbuffer and read its center. */
static int draw_texture(GLuint texture, unsigned char px[4]) {
  glBindTexture(GL_TEXTURE_2D, texture);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
  GLuint v = shader(GL_VERTEX_SHADER,
      "attribute vec4 a_pos; varying vec2 v_uv;\n"
      "void main() { v_uv = a_pos.xy * 0.5 + 0.5; gl_Position = a_pos; }\n");
  GLuint f = shader(GL_FRAGMENT_SHADER,
      "precision mediump float; uniform sampler2D u_tex; varying vec2 v_uv;\n"
      "void main() { gl_FragColor = texture2D(u_tex, v_uv); }\n");
  if (!v || !f) return fail("glCompileShader", glGetError());
  GLuint p = glCreateProgram();
  glAttachShader(p, v);
  glAttachShader(p, f);
  glBindAttribLocation(p, 0, "a_pos");
  glLinkProgram(p);
  glUseProgram(p);
  glUniform1i(glGetUniformLocation(p, "u_tex"), 0);
  static const GLfloat quad[] = {-1, -1, 0, 1, 3, -1, 0, 1, -1, 3, 0, 1};
  glBindFramebuffer(GL_FRAMEBUFFER, 0);
  glVertexAttribPointer(0, 4, GL_FLOAT, GL_FALSE, 0, quad);
  glEnableVertexAttribArray(0);
  glViewport(0, 0, SIZE, SIZE);
  glClearColor(0.5f, 0.5f, 0.5f, 1);
  glClear(GL_COLOR_BUFFER_BIT);
  glDrawArrays(GL_TRIANGLES, 0, 3);
  memset(px, 0, 4);
  glReadPixels(SIZE / 2, SIZE / 2, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, px);
  GLenum error = glGetError();
  return error == GL_NO_ERROR ? 0 : fail("draw", error);
}

static int expect(const char *what, const unsigned char px[4], unsigned r, unsigned g, unsigned b, unsigned a) {
  printf("kgpu-gl-image %s: %u %u %u %u\n", what, px[0], px[1], px[2], px[3]);
  return px[0] == r && px[1] == g && px[2] == b && px[3] == a ? 0 : 1;
}

/* `expect` within one step of each component: a float's conversion to
 * bytes may round either way at a half. */
static int expect_near(const char *what, const unsigned char px[4], unsigned r, unsigned g, unsigned b, unsigned a) {
  printf("kgpu-gl-image %s: %u %u %u %u\n", what, px[0], px[1], px[2], px[3]);
  const unsigned want[4] = {r, g, b, a};
  for (int i = 0; i < 4; i++) {
    if (px[i] + 1 < want[i] || px[i] > want[i] + 1) return 1;
  }
  return 0;
}

/* Make a SIZE x SIZE image of `object` in context `owner` (current), then
 * in context `reader` (on `surface`) a texture sibling of it, drawn: px. */
static int sample_in_other(EGLContext owner, EGLenum target, GLuint object, EGLSurface surface, EGLContext reader,
    unsigned char px[4]) {
  EGLImageKHR image = eglCreateImageKHR(dpy, owner, target, (EGLClientBuffer)(uintptr_t)object,
      (const EGLint[]){EGL_IMAGE_PRESERVED_KHR, EGL_TRUE, EGL_NONE});
  if (image == EGL_NO_IMAGE_KHR) return fail("eglCreateImageKHR", eglGetError());
  if (!eglMakeCurrent(dpy, surface, surface, reader)) return fail("eglMakeCurrent reader", eglGetError());
  GLuint sibling;
  glGenTextures(1, &sibling);
  glBindTexture(GL_TEXTURE_2D, sibling);
  glEGLImageTargetTexture2DOES(GL_TEXTURE_2D, (GLeglImageOES)image);
  GLenum error = glGetError();
  if (error != GL_NO_ERROR) return fail("glEGLImageTargetTexture2DOES", error);
  int failed = draw_texture(sibling, px);
  eglDestroyImageKHR(dpy, image);
  return failed;
}

int main(void) {
  dpy = eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, NULL);
  if (dpy == EGL_NO_DISPLAY || !eglInitialize(dpy, NULL, NULL)) return fail("eglInitialize", eglGetError());
  const char *extensions = eglQueryString(dpy, EGL_EXTENSIONS);
  if (!extensions || !strstr(extensions, "EGL_KHR_gl_texture_2D_image")
      || !strstr(extensions, "EGL_KHR_gl_renderbuffer_image")) {
    return fail("EGL_KHR_gl_*_image", 0);
  }
  const EGLint config_attribs[] = {
      EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
      EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8, EGL_NONE,
  };
  EGLint n = 0;
  if (!eglChooseConfig(dpy, config_attribs, &config, 1, &n) || n < 1) return fail("eglChooseConfig", eglGetError());
  EGLSurface sa, sb;
  EGLContext a = context_with_pbuffer(&sa), b = context_with_pbuffer(&sb);
  if (a == EGL_NO_CONTEXT || b == EGL_NO_CONTEXT) return fail("context setup", eglGetError());
  unsigned char px[4];

  /* A: a green texture becomes an image; the texture is deleted. */
  if (!eglMakeCurrent(dpy, sa, sa, a)) return fail("eglMakeCurrent a", eglGetError());
  unsigned char *green = malloc(SIZE * SIZE * 4);
  for (int i = 0; i < SIZE * SIZE; i++) memcpy(green + i * 4, "\x00\xff\x00\xff", 4);
  GLuint source;
  glGenTextures(1, &source);
  glBindTexture(GL_TEXTURE_2D, source);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, SIZE, SIZE, 0, GL_RGBA, GL_UNSIGNED_BYTE, green);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
  free(green);
  glFinish();
  const EGLint level0[] = {EGL_GL_TEXTURE_LEVEL_KHR, 0, EGL_IMAGE_PRESERVED_KHR, EGL_TRUE, EGL_NONE};
  EGLImageKHR image = eglCreateImageKHR(dpy, a, EGL_GL_TEXTURE_2D_KHR, (EGLClientBuffer)(uintptr_t)source, level0);
  if (image == EGL_NO_IMAGE_KHR) return fail("eglCreateImageKHR texture", eglGetError());
  glDeleteTextures(1, &source);

  /* B: a texture sibling shows the green; a renderbuffer sibling is
   * cleared blue. */
  if (!eglMakeCurrent(dpy, sb, sb, b)) return fail("eglMakeCurrent b", eglGetError());
  GLuint sibling;
  glGenTextures(1, &sibling);
  glBindTexture(GL_TEXTURE_2D, sibling);
  glEGLImageTargetTexture2DOES(GL_TEXTURE_2D, (GLeglImageOES)image);
  if (glGetError() != GL_NO_ERROR) return fail("glEGLImageTargetTexture2DOES b", 0);
  if (draw_texture(sibling, px) || expect("texture", px, 0, 255, 0, 255)) return 1;
  GLuint rb, fb;
  glGenRenderbuffers(1, &rb);
  glBindRenderbuffer(GL_RENDERBUFFER, rb);
  glEGLImageTargetRenderbufferStorageOES(GL_RENDERBUFFER, (GLeglImageOES)image);
  glGenFramebuffers(1, &fb);
  glBindFramebuffer(GL_FRAMEBUFFER, fb);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
  GLenum status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
  if (status != GL_FRAMEBUFFER_COMPLETE) return fail("glCheckFramebufferStatus b", status);
  glViewport(0, 0, SIZE, SIZE);
  glClearColor(0, 0, 1, 1);
  glClear(GL_COLOR_BUFFER_BIT);
  glFinish();
  if (glGetError() != GL_NO_ERROR) return fail("clear b", 0);

  /* A: its own texture sibling shows B's write. The image may go once
   * the siblings exist; they keep the storage. */
  if (!eglMakeCurrent(dpy, sa, sa, a)) return fail("eglMakeCurrent a", eglGetError());
  GLuint mine;
  glGenTextures(1, &mine);
  glBindTexture(GL_TEXTURE_2D, mine);
  glEGLImageTargetTexture2DOES(GL_TEXTURE_2D, (GLeglImageOES)image);
  if (glGetError() != GL_NO_ERROR) return fail("glEGLImageTargetTexture2DOES a", 0);
  if (!eglDestroyImageKHR(dpy, image)) return fail("eglDestroyImageKHR", eglGetError());
  if (draw_texture(mine, px) || expect("written", px, 0, 0, 255, 255)) return 1;

  /* A: an RGBA4 renderbuffer cleared magenta becomes an image ... */
  GLuint color, cfb;
  glGenRenderbuffers(1, &color);
  glBindRenderbuffer(GL_RENDERBUFFER, color);
  glRenderbufferStorage(GL_RENDERBUFFER, GL_RGBA4, SIZE, SIZE);
  glGenFramebuffers(1, &cfb);
  glBindFramebuffer(GL_FRAMEBUFFER, cfb);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, color);
  glViewport(0, 0, SIZE, SIZE);
  glClearColor(1, 0, 1, 1);
  glClear(GL_COLOR_BUFFER_BIT);
  glFinish();
  EGLImageKHR rb_image = eglCreateImageKHR(dpy, a, EGL_GL_RENDERBUFFER_KHR, (EGLClientBuffer)(uintptr_t)color,
      (const EGLint[]){EGL_IMAGE_PRESERVED_KHR, EGL_TRUE, EGL_NONE});
  if (rb_image == EGL_NO_IMAGE_KHR) return fail("eglCreateImageKHR renderbuffer", eglGetError());

  /* ... which B samples as a texture. */
  if (!eglMakeCurrent(dpy, sb, sb, b)) return fail("eglMakeCurrent b", eglGetError());
  GLuint from_rb;
  glGenTextures(1, &from_rb);
  glBindTexture(GL_TEXTURE_2D, from_rb);
  glEGLImageTargetTexture2DOES(GL_TEXTURE_2D, (GLeglImageOES)rb_image);
  if (glGetError() != GL_NO_ERROR) return fail("glEGLImageTargetTexture2DOES renderbuffer image", 0);
  if (draw_texture(from_rb, px) || expect("renderbuffer", px, 255, 0, 255, 255)) return 1;
  eglDestroyImageKHR(dpy, rb_image);

  /* A: a RED byte texture of 128 becomes an image; B samples (R, 0, 0, 1). */
  if (!eglMakeCurrent(dpy, sa, sa, a)) return fail("eglMakeCurrent a", eglGetError());
  unsigned char *red = malloc(SIZE * SIZE);
  memset(red, 128, SIZE * SIZE);
  GLuint red_texture;
  glGenTextures(1, &red_texture);
  glBindTexture(GL_TEXTURE_2D, red_texture);
  glPixelStorei(GL_UNPACK_ALIGNMENT, 1);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_RED_EXT, SIZE, SIZE, 0, GL_RED_EXT, GL_UNSIGNED_BYTE, red);
  free(red);
  if (glGetError() != GL_NO_ERROR) return fail("glTexImage2D RED", 0);
  if (sample_in_other(a, EGL_GL_TEXTURE_2D_KHR, red_texture, sb, b, px) || expect("red", px, 128, 0, 0, 255)) return 1;

  /* A: an RGBA16F renderbuffer cleared to 0.25 0.5 0.75 1 becomes an
   * image (its storage moves into an RGBA16F texture); B samples it. */
  if (!eglMakeCurrent(dpy, sa, sa, a)) return fail("eglMakeCurrent a", eglGetError());
  GLuint half, hfb;
  glGenRenderbuffers(1, &half);
  glBindRenderbuffer(GL_RENDERBUFFER, half);
  glRenderbufferStorage(GL_RENDERBUFFER, GL_RGBA16F_EXT, SIZE, SIZE);
  glGenFramebuffers(1, &hfb);
  glBindFramebuffer(GL_FRAMEBUFFER, hfb);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, half);
  status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
  if (status != GL_FRAMEBUFFER_COMPLETE) return fail("glCheckFramebufferStatus RGBA16F", status);
  glViewport(0, 0, SIZE, SIZE);
  glClearColor(0.25f, 0.5f, 0.75f, 1);
  glClear(GL_COLOR_BUFFER_BIT);
  glFinish();
  if (sample_in_other(a, EGL_GL_RENDERBUFFER_KHR, half, sb, b, px) || expect_near("half float", px, 64, 128, 191, 255)) {
    return 1;
  }
  eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
  eglTerminate(dpy);
  printf("kgpu-gl-image: gl image ok\n");
  return 0;
}
