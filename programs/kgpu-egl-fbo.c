/*
 * kgpu-egl-fbo: clears and reads through GLES 2.0 framebuffer objects on
 * the Rust GL driver (crates/kandelo-gl, the SDK sysroot's libEGL.a).
 *
 * After the same EGL setup as kgpu-egl-clear (a 16x8 pbuffer and an ES2
 * context), it:
 *
 *  1. attaches a 16x8 RGBA/UNSIGNED_SHORT_4_4_4_4 texture to a framebuffer
 *     object, clears it to (0.2, 0.4, 0.6, 1.0) -- exactly 3, 6, 9 and 15
 *     of 15 -- and reads it back as RGBA bytes and, at PACK_ALIGNMENT 1, as
 *     the implementation read pair, which follows the color format;
 *  2. copies that framebuffer into a second texture (CopyTexImage2D),
 *     attaches the copy to another framebuffer object and reads it back;
 *  3. clears an RGB565 renderbuffer with a DEPTH_COMPONENT16 one to
 *     (1, 0, 1, 0) and reads 3x2 pixels as RGB/UNSIGNED_SHORT_5_6_5 at
 *     PACK_ALIGNMENT 8, so each 6-byte row is padded to 8;
 *  4. binds the default framebuffer again and reads the pbuffer;
 *  5. copies between color buffers whose component sizes differ, which
 *     GLES 2.0 allows and WebGL 2 refuses as one copy (ES 3.0 §3.8.5):
 *     the RGBA8 pbuffer into the 4444 texture and into an RGB565 texture,
 *     the 4444 framebuffer into an RGBA/UNSIGNED_BYTE texture and into a
 *     LUMINANCE_ALPHA texture (CopyTexSubImage2D), and the 4444
 *     framebuffer into new LUMINANCE_ALPHA and RGB images
 *     (CopyTexImage2D). Each color copy is read back through a
 *     framebuffer object; a luminance-alpha texture cannot be read in
 *     GLES 2.0, so a read of the source after it shows the context
 *     survived.
 *
 * It prints one line per step and `fbo ok`. Every value printed is exact
 * in the formats used, so the lines are the same on every renderer.
 *
 * WHY it exists: it proves the driver's framebuffer objects end to end, as
 * kgpu-egl-clear proves the default framebuffer: the model, the lazy
 * executor framebuffers, the attachments, the RGBA8 reads the driver packs
 * into the requested pair, and a copy whose type follows its source, on
 * the engine's own WebGL 2 (apps/browser-demos/test/kgpu-egl-clear.spec.ts)
 * and the WebGL 2 test double (host/node/test/kgpu-host.test.ts). Only the
 * Khronos headers are used.
 *
 * A failing EGL or GL call prints `kgpu-egl-fbo: <call> failed: 0x<error>`
 * and exits 1.
 */
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define WIDTH 16
#define HEIGHT 8

static int egl_fail(const char *call) {
  printf("kgpu-egl-fbo: %s failed: 0x%x\n", call, (unsigned)eglGetError());
  return 1;
}

static int gl_check(const char *call) {
  GLenum error = glGetError();
  if (error == GL_NO_ERROR) return 0;
  printf("kgpu-egl-fbo: %s failed: 0x%x\n", call, (unsigned)error);
  return 1;
}

static int status_check(const char *what) {
  GLenum status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
  if (status == GL_FRAMEBUFFER_COMPLETE) return 0;
  printf("kgpu-egl-fbo: %s status 0x%x\n", what, (unsigned)status);
  return 1;
}

/* Reads the bound framebuffer as RGBA bytes; prints its first pixel after
 * checking every pixel matches it. */
static int read_uniform(const char *label) {
  static uint8_t pixels[WIDTH * HEIGHT * 4];
  memset(pixels, 0xee, sizeof pixels);
  glReadPixels(0, 0, WIDTH, HEIGHT, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
  if (gl_check("glReadPixels")) return 1;
  for (int i = 1; i < WIDTH * HEIGHT; i++) {
    if (memcmp(pixels + 4 * i, pixels, 4) != 0) {
      printf("kgpu-egl-fbo: %s pixel %d differs\n", label, i);
      return 1;
    }
  }
  printf("%s %u %u %u %u\n", label, pixels[0], pixels[1], pixels[2], pixels[3]);
  return 0;
}

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);

  EGLDisplay dpy = eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, NULL);
  if (dpy == EGL_NO_DISPLAY) return egl_fail("eglGetPlatformDisplay");
  if (!eglInitialize(dpy, NULL, NULL)) return egl_fail("eglInitialize");
  const EGLint config_attribs[] = {
      EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
      EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8, EGL_NONE,
  };
  EGLConfig config;
  EGLint configs = 0;
  if (!eglChooseConfig(dpy, config_attribs, &config, 1, &configs) || configs < 1) return egl_fail("eglChooseConfig");
  const EGLint surface_attribs[] = {EGL_WIDTH, WIDTH, EGL_HEIGHT, HEIGHT, EGL_NONE};
  EGLSurface surface = eglCreatePbufferSurface(dpy, config, surface_attribs);
  if (surface == EGL_NO_SURFACE) return egl_fail("eglCreatePbufferSurface");
  if (!eglBindAPI(EGL_OPENGL_ES_API)) return egl_fail("eglBindAPI");
  const EGLint context_attribs[] = {EGL_CONTEXT_MAJOR_VERSION, 2, EGL_NONE};
  EGLContext context = eglCreateContext(dpy, config, EGL_NO_CONTEXT, context_attribs);
  if (context == EGL_NO_CONTEXT) return egl_fail("eglCreateContext");
  if (!eglMakeCurrent(dpy, surface, surface, context)) return egl_fail("eglMakeCurrent");

  /* 1. A texture-backed framebuffer object. */
  GLuint textures[7], framebuffers[5], renderbuffers[2];
  glGenTextures(7, textures);
  glGenFramebuffers(5, framebuffers);
  glGenRenderbuffers(2, renderbuffers);
  glBindTexture(GL_TEXTURE_2D, textures[0]);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, WIDTH, HEIGHT, 0, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, NULL);
  glBindFramebuffer(GL_FRAMEBUFFER, framebuffers[0]);
  glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, textures[0], 0);
  if (gl_check("glFramebufferTexture2D") || status_check("texture")) return 1;
  glClearColor(0.2f, 0.4f, 0.6f, 1.0f);
  glClear(GL_COLOR_BUFFER_BIT);
  if (read_uniform("texture")) return 1;
  GLint read_format = 0, read_type = 0;
  glGetIntegerv(GL_IMPLEMENTATION_COLOR_READ_FORMAT, &read_format);
  glGetIntegerv(GL_IMPLEMENTATION_COLOR_READ_TYPE, &read_type);
  uint16_t packed[3 * 2];
  glPixelStorei(GL_PACK_ALIGNMENT, 1);
  glReadPixels(0, 0, 3, 2, (GLenum)read_format, (GLenum)read_type, packed);
  if (gl_check("glReadPixels pair")) return 1;
  printf("texture pair 0x%x 0x%x 0x%04x\n", (unsigned)read_format, (unsigned)read_type, packed[5]);

  /* 2. Copy it into a second texture and read that through another. */
  glBindTexture(GL_TEXTURE_2D, textures[1]);
  glCopyTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, 0, 0, WIDTH, HEIGHT, 0);
  if (gl_check("glCopyTexImage2D")) return 1;
  glBindFramebuffer(GL_FRAMEBUFFER, framebuffers[1]);
  glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, textures[1], 0);
  if (status_check("copy")) return 1;
  if (read_uniform("copy")) return 1;

  /* 3. Renderbuffers: RGB565 color and 16-bit depth. */
  glBindRenderbuffer(GL_RENDERBUFFER, renderbuffers[0]);
  glRenderbufferStorage(GL_RENDERBUFFER, GL_RGB565, WIDTH, HEIGHT);
  glBindRenderbuffer(GL_RENDERBUFFER, renderbuffers[1]);
  glRenderbufferStorage(GL_RENDERBUFFER, GL_DEPTH_COMPONENT16, WIDTH, HEIGHT);
  glBindFramebuffer(GL_FRAMEBUFFER, framebuffers[2]);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, renderbuffers[0]);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, renderbuffers[1]);
  if (gl_check("glFramebufferRenderbuffer") || status_check("renderbuffer")) return 1;
  glClearColor(1.0f, 0.0f, 1.0f, 0.0f);
  glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
  if (read_uniform("renderbuffer")) return 1;
  /* Two rows of three 565 pixels at alignment 8: 6 bytes, padded to 8. */
  uint8_t rows[8 + 6];
  memset(rows, 0xee, sizeof rows);
  glPixelStorei(GL_PACK_ALIGNMENT, 8);
  glReadPixels(0, 0, 3, 2, GL_RGB, GL_UNSIGNED_SHORT_5_6_5, rows);
  if (gl_check("glReadPixels 565")) return 1;
  printf("renderbuffer 565 0x%02x%02x pad 0x%02x%02x row2 0x%02x%02x\n", rows[1], rows[0], rows[7], rows[6],
         rows[9], rows[8]);

  /* 4. The default framebuffer again. */
  glBindFramebuffer(GL_FRAMEBUFFER, 0);
  glClearColor(0.2f, 0.4f, 0.6f, 1.0f);
  glClear(GL_COLOR_BUFFER_BIT);
  if (read_uniform("default")) return 1;

  /* 5. Sub-copies between sizes. The pbuffer holds (0.2, 0.4, 0.6, 1.0),
   * exact in both 8 and 4 bits. First the 4444 texture of step 1 is
   * cleared to red, so the copy is what puts the color back. */
  glBindFramebuffer(GL_FRAMEBUFFER, framebuffers[0]);
  glClearColor(1.0f, 0.0f, 0.0f, 1.0f);
  glClear(GL_COLOR_BUFFER_BIT);
  glBindFramebuffer(GL_FRAMEBUFFER, 0);
  glBindTexture(GL_TEXTURE_2D, textures[0]);
  glCopyTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, 0, 0, WIDTH, HEIGHT);
  if (gl_check("glCopyTexSubImage2D surface to 4444")) return 1;
  glBindFramebuffer(GL_FRAMEBUFFER, framebuffers[0]);
  if (read_uniform("surface to 4444")) return 1;

  /* The pbuffer, cleared to magenta (exact in 565), into an RGB565
   * texture. */
  glBindFramebuffer(GL_FRAMEBUFFER, 0);
  glClearColor(1.0f, 0.0f, 1.0f, 1.0f);
  glClear(GL_COLOR_BUFFER_BIT);
  glBindTexture(GL_TEXTURE_2D, textures[2]);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_RGB, WIDTH, HEIGHT, 0, GL_RGB, GL_UNSIGNED_SHORT_5_6_5, NULL);
  glCopyTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, 0, 0, WIDTH, HEIGHT);
  if (gl_check("glCopyTexSubImage2D surface to 565")) return 1;
  glBindFramebuffer(GL_FRAMEBUFFER, framebuffers[3]);
  glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, textures[2], 0);
  if (status_check("565") || read_uniform("surface to 565")) return 1;

  /* The 4444 framebuffer (0.2, 0.4, 0.6, 1.0 again) into an RGBA texture
   * of bytes, which GL_OES_rgb8_rgba8 makes renderable. */
  glBindTexture(GL_TEXTURE_2D, textures[3]);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, WIDTH, HEIGHT, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
  glBindFramebuffer(GL_FRAMEBUFFER, framebuffers[0]);
  glCopyTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, 0, 0, WIDTH, HEIGHT);
  if (gl_check("glCopyTexSubImage2D 4444 to rgba8")) return 1;
  glBindFramebuffer(GL_FRAMEBUFFER, framebuffers[4]);
  glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, textures[3], 0);
  if (status_check("rgba8") || read_uniform("4444 to rgba8")) return 1;

  /* The 4444 framebuffer into a LUMINANCE_ALPHA texture of bytes. */
  glBindTexture(GL_TEXTURE_2D, textures[4]);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_LUMINANCE_ALPHA, WIDTH, HEIGHT, 0, GL_LUMINANCE_ALPHA, GL_UNSIGNED_BYTE, NULL);
  glBindFramebuffer(GL_FRAMEBUFFER, framebuffers[0]);
  glCopyTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, 0, 0, WIDTH, HEIGHT);
  if (gl_check("glCopyTexSubImage2D 4444 to luminance_alpha")) return 1;
  if (read_uniform("4444 to luminance_alpha")) return 1;

  /* New images copied from the 4444 framebuffer: LUMINANCE_ALPHA, and RGB
   * (RGB565 in WebGL 2's terms, from 4-bit components). */
  glBindTexture(GL_TEXTURE_2D, textures[5]);
  glCopyTexImage2D(GL_TEXTURE_2D, 0, GL_LUMINANCE_ALPHA, 0, 0, WIDTH, HEIGHT, 0);
  if (gl_check("glCopyTexImage2D 4444 to luminance_alpha")) return 1;
  glBindTexture(GL_TEXTURE_2D, textures[6]);
  glCopyTexImage2D(GL_TEXTURE_2D, 0, GL_RGB, 0, 0, WIDTH, HEIGHT, 0);
  if (gl_check("glCopyTexImage2D 4444 to rgb")) return 1;
  if (read_uniform("copies from 4444")) return 1;

  glDeleteFramebuffers(5, framebuffers);
  glDeleteRenderbuffers(2, renderbuffers);
  glDeleteTextures(7, textures);
  if (gl_check("glDelete*")) return 1;
  if (!eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT)) return egl_fail("eglMakeCurrent");
  if (!eglDestroyContext(dpy, context)) return egl_fail("eglDestroyContext");
  if (!eglDestroySurface(dpy, surface)) return egl_fail("eglDestroySurface");
  if (!eglTerminate(dpy)) return egl_fail("eglTerminate");
  printf("fbo ok\n");
  return 0;
}
