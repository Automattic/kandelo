/*
 * A program whose picture is in a GPU buffer object, for
 * host/test/machine-restore.test.ts.
 *
 * It makes a 64x64 ARGB8888 GPU BO with gbm_bo_create, imports its dma-buf
 * as an EGLImage and makes a renderbuffer its sibling, the color of a
 * framebuffer object. Its pbuffer has 24 bits of depth and 8 of stencil.
 * It gives a GL buffer the vertices of a triangle that
 * covers the target, links a program, sets its color uniform and uses it,
 * sets its vertex array to the buffer, draws the triangle and clears. It
 * prints "drawn r g b a", the pixel it reads back, sets another clear
 * color, clears an RGBA4 renderbuffer of one pixel and an RGBA16F
 * renderbuffer of one pixel with it and a
 * renderbuffer of 16 bits of depth to the depth 0.25, clears a renderbuffer
 * of stencil alone to 0xa5, clears the depth of
 * its pbuffer to 0.25 and the stencil to 0xa5, gives a
 * texture, each face of a cube map texture, a texture of RGB bytes, a
 * texture of RGB 5-6-5 shorts, a texture of luminance-alpha bytes and a
 * texture of RGBA half floats one texel. It makes an ES3 context with a framebuffer object of 4 samples
 * for each pixel, clears its color with that clear color, its depth to
 * 0.25 and its stencil to 0xa5, clears a texture of 16 bits of depth to
 * 0.25 and an RGBA8UI renderbuffer of one pixel to (1, 20, 200, 255),
 * gives a 3D texture of RGBA bytes two layers of one texel and a texture
 * of RGBA 32-bit floats, one of RGBA16I, one of RGB10_A2 and one of
 * SRGB8_ALPHA8 one texel each, and makes the first context current
 * again.
 * It prints "ready", and waits for a byte on its standard input. The
 * test freezes the machine there and restores it in a new host. With the
 * argument "image" the first context also holds an EGLImage of its RGBA4
 * renderbuffer, which a machine checkpoint does not carry.
 *
 * With the byte it reads a pixel with its context and prints
 * "status 0x...", the error of that read: GL_CONTEXT_LOST_KHR when the new
 * host could not make the context again. A context that is not lost
 * prints "read r g b a", clears with the color it set before the freeze,
 * and prints "cleared r g b a". It then draws the triangle again, with
 * the vertex array and the program it set before the freeze, and prints
 * "drew r g b a": the color of the uniform. It attaches the texture to a
 * framebuffer object and prints "texel r g b a": the texel it gave. It
 * does the same with the last face of the cube map and prints
 * "face r g b a", with the texture of RGB bytes and prints
 * "rgb r g b a", and with the texture of 5-6-5 shorts and prints
 * "packed r g b a", and with the renderbuffer and prints
 * "renderbuffer r g b a", and with the RGBA16F renderbuffer and prints
 * "floats r g b a", the floats of the pixel. With the depth renderbuffer as the depth of that
 * framebuffer object it draws the triangle at the depth 0.3, which the
 * depth test refuses, and prints "farther r g b a": the color of the
 * renderbuffer. It draws at the depth 0.2 and prints "nearer r g b a":
 * the color of the uniform. It clears the color of its pbuffer, draws
 * into it at the same two depths and prints "surface-farther r g b a" and
 * "surface-nearer r g b a". It clears the color again, draws with a stencil
 * test that passes where the stencil is 0xa4 and prints "other r g b a":
 * the clear color. It draws where the stencil is 0xa5 and prints
 * "same r g b a": the color of the uniform. With the renderbuffer of
 * stencil alone as the stencil of the framebuffer object it clears the
 * color, draws with the same two stencil tests and prints
 * "stencil-other r g b a" and "stencil-same r g b a". No framebuffer object takes a luminance-alpha
 * texture, so it draws the triangle into the first texture with a program
 * that samples the luminance-alpha texture, and prints "sampled r g b a".
 * It draws again with the texture of half floats and prints
 * "half-float r g b a".
 * The program then makes the ES3 context current, resolves its
 * multisampled framebuffer object, reads a pixel of the resolve and prints
 * "multisample-status 0x...", the error of that read. A context that is
 * not lost prints "multisample r g b a": the clear color. It draws into
 * the samples at the same two depths and with
 * the same two stencil tests, and prints "multisample-farther r g b a",
 * "multisample-nearer r g b a", "multisample-other r g b a" and
 * "multisample-same r g b a". With a texture of 16 bits of depth, which
 * it cleared to 0.25 before the freeze, as the depth of the framebuffer
 * object of the resolve, it draws at the same two depths and prints
 * "depth-texture-farther r g b a" and "depth-texture-nearer r g b a".
 * It reads the RGBA8UI renderbuffer through a framebuffer object and
 * prints "integers r g b a", the integers of the pixel. It attaches the
 * second layer of the 3D texture and prints "layer r g b a": the texel it
 * gave that layer. It attaches the texture of 32-bit floats and prints
 * "float-texel r g b a": the floats it gave. It attaches the texture of
 * RGBA16I, of RGB10_A2 and of SRGB8_ALPHA8 in turn and prints
 * "integer-texel r g b a", "ten-bit-texel r g b a" and
 * "srgb-texel r g b a": the integers, the four fields of the word and the
 * bytes it gave, which a read does not decode.
 * The program then makes one more context,
 * imports the same BO again, and prints "kept r g b a": the pixel that the
 * BO holds now.
 *
 * WHY C: the test uses EGL, GLES and GBM as their C consumers do.
 */
#define EGL_EGLEXT_PROTOTYPES
#define GL_GLEXT_PROTOTYPES
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <GLES2/gl2ext.h>
#include <GLES3/gl3.h>
#include <fcntl.h>
#include <gbm.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#define SIZE 64
#define SAMPLED 4

static int fail(const char *call, unsigned error) {
  printf("machine-restore-gl: %s failed: 0x%x\n", call, error);
  return 1;
}

/* A new ES2 context of `dpy` that reports its loss, current on a new
 * pbuffer, with a framebuffer object whose color is the BO of `prime`. */
static int context_on_bo(EGLDisplay dpy, EGLConfig config, int prime) {
  const EGLint surface_attribs[] = {EGL_WIDTH, SIZE, EGL_HEIGHT, SIZE, EGL_NONE};
  EGLSurface surface = eglCreatePbufferSurface(dpy, config, surface_attribs);
  const EGLint context_attribs[] = {
      EGL_CONTEXT_MAJOR_VERSION, 2,
      EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY_EXT, EGL_LOSE_CONTEXT_ON_RESET_EXT, EGL_NONE,
  };
  EGLContext context = eglCreateContext(dpy, config, EGL_NO_CONTEXT, context_attribs);
  if (surface == EGL_NO_SURFACE || context == EGL_NO_CONTEXT || !eglMakeCurrent(dpy, surface, surface, context))
    return fail("context setup", eglGetError());
  const EGLint image_attribs[] = {
      EGL_WIDTH, SIZE, EGL_HEIGHT, SIZE, EGL_LINUX_DRM_FOURCC_EXT, GBM_FORMAT_ARGB8888,
      EGL_DMA_BUF_PLANE0_FD_EXT, prime, EGL_DMA_BUF_PLANE0_OFFSET_EXT, 0,
      EGL_DMA_BUF_PLANE0_PITCH_EXT, SIZE * 4, EGL_NONE,
  };
  EGLImageKHR image = eglCreateImageKHR(dpy, EGL_NO_CONTEXT, EGL_LINUX_DMA_BUF_EXT, NULL, image_attribs);
  if (image == EGL_NO_IMAGE_KHR) return fail("eglCreateImageKHR", eglGetError());
  GLuint rb, fb;
  glGenRenderbuffers(1, &rb);
  glBindRenderbuffer(GL_RENDERBUFFER, rb);
  glEGLImageTargetRenderbufferStorageOES(GL_RENDERBUFFER, (GLeglImageOES)image);
  glGenFramebuffers(1, &fb);
  glBindFramebuffer(GL_FRAMEBUFFER, fb);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
  GLenum status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
  return status == GL_FRAMEBUFFER_COMPLETE ? 0 : fail("glCheckFramebufferStatus", status);
}

static GLuint shader(GLenum type, const char *source) {
  GLuint name = glCreateShader(type);
  glShaderSource(name, 1, &source, NULL);
  glCompileShader(name);
  return name;
}

/* A linked program with the fragment shader `fragment`. */
static GLuint program_of(const char *fragment) {
  GLuint program = glCreateProgram();
  glAttachShader(program, shader(GL_VERTEX_SHADER, "attribute vec4 pos; void main() { gl_Position = pos; }"));
  glAttachShader(program, shader(GL_FRAGMENT_SHADER, fragment));
  glBindAttribLocation(program, 0, "pos");
  glLinkProgram(program);
  return program;
}

static int print_pixel(const char *name) {
  unsigned char pixel[4] = {0};
  glReadPixels(0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, pixel);
  GLenum error = glGetError();
  if (error != GL_NO_ERROR) return fail("glReadPixels", error);
  printf("%s %u %u %u %u\n", name, pixel[0], pixel[1], pixel[2], pixel[3]);
  return 0;
}

/* Resolve the multisampled framebuffer object `samples` into `resolved`,
 * and make `resolved` the framebuffer that a read reads. */
static void resolve(GLuint samples, GLuint resolved) {
  glBindFramebuffer(GL_READ_FRAMEBUFFER, samples);
  glBindFramebuffer(GL_DRAW_FRAMEBUFFER, resolved);
  glBlitFramebuffer(0, 0, SAMPLED, SAMPLED, 0, 0, SAMPLED, SAMPLED, GL_COLOR_BUFFER_BIT, GL_NEAREST);
  glBindFramebuffer(GL_READ_FRAMEBUFFER, resolved);
}

/* Print the pixel that the resolve of `samples` gives, and bind `samples`
 * again. */
static int print_resolved(const char *name, GLuint samples, GLuint resolved) {
  resolve(samples, resolved);
  int failed = print_pixel(name);
  glBindFramebuffer(GL_FRAMEBUFFER, samples);
  return failed;
}

/* A new ES3 context of `dpy`, current on a new pbuffer, that draws the
 * triangle in the color of the uniform into its framebuffer object `fb`:
 * the color and the depth and stencil of `fb` have 4 samples for each
 * pixel, cleared to the color (0.4, 0.6, 0.8, 1), the depth 0.25 and the
 * stencil 0xa5. `depth` is a texture of 16 bits of depth of the same size,
 * cleared to the depth 0.25. `integers` is an RGBA8UI renderbuffer of one
 * pixel, cleared to (1, 20, 200, 255). `volume` is a 3D texture of RGBA
 * bytes with the layers (11, 12, 13, 14) and (21, 22, 23, 24). `floats` is
 * a texture of RGBA 32-bit floats with the texel (0.25, 100000.5, -3, 1),
 * whose green no half float holds. `exact` is three textures of one texel:
 * of RGBA16I with (-1, 2, -32768, 32767), of RGB10_A2 with the word of
 * (1, 1023, 512, 3), and of SRGB8_ALPHA8 with (10, 128, 200, 77). */
static int multisampled(EGLDisplay dpy, EGLConfig config, EGLSurface *surface, EGLContext *context, GLuint *fb,
                        GLuint *depth, GLuint *integers, GLuint *volume, GLuint *floats, GLuint exact[3]) {
  const EGLint surface_attribs[] = {EGL_WIDTH, SAMPLED, EGL_HEIGHT, SAMPLED, EGL_NONE};
  *surface = eglCreatePbufferSurface(dpy, config, surface_attribs);
  const EGLint context_attribs[] = {
      EGL_CONTEXT_MAJOR_VERSION, 3,
      EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY_EXT, EGL_LOSE_CONTEXT_ON_RESET_EXT, EGL_NONE,
  };
  *context = eglCreateContext(dpy, config, EGL_NO_CONTEXT, context_attribs);
  if (*surface == EGL_NO_SURFACE || *context == EGL_NO_CONTEXT || !eglMakeCurrent(dpy, *surface, *surface, *context))
    return fail("multisampled context setup", eglGetError());
  GLuint images[2], buffer;
  glGenRenderbuffers(2, images);
  glBindRenderbuffer(GL_RENDERBUFFER, images[0]);
  glRenderbufferStorageMultisample(GL_RENDERBUFFER, 4, GL_RGBA8, SAMPLED, SAMPLED);
  glBindRenderbuffer(GL_RENDERBUFFER, images[1]);
  glRenderbufferStorageMultisample(GL_RENDERBUFFER, 4, GL_DEPTH24_STENCIL8, SAMPLED, SAMPLED);
  glGenFramebuffers(1, fb);
  glBindFramebuffer(GL_FRAMEBUFFER, *fb);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, images[0]);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_DEPTH_STENCIL_ATTACHMENT, GL_RENDERBUFFER, images[1]);
  GLenum status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
  if (status != GL_FRAMEBUFFER_COMPLETE) return fail("glCheckFramebufferStatus", status);
  glViewport(0, 0, SAMPLED, SAMPLED);
  glClearColor(0.4f, 0.6f, 0.8f, 1.0f);
  glClearDepthf(0.25f);
  glClearStencil(0xa5);
  glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT);
  GLuint scratch;
  glGenTextures(1, depth);
  glBindTexture(GL_TEXTURE_2D, *depth);
  glTexStorage2D(GL_TEXTURE_2D, 1, GL_DEPTH_COMPONENT16, SAMPLED, SAMPLED);
  glGenFramebuffers(1, &scratch);
  glBindFramebuffer(GL_FRAMEBUFFER, scratch);
  glFramebufferTexture2D(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_TEXTURE_2D, *depth, 0);
  glClear(GL_DEPTH_BUFFER_BIT);
  glGenRenderbuffers(1, integers);
  glBindRenderbuffer(GL_RENDERBUFFER, *integers);
  glRenderbufferStorage(GL_RENDERBUFFER, GL_RGBA8UI, 1, 1);
  glFramebufferTexture2D(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_TEXTURE_2D, 0, 0);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, *integers);
  const GLuint cleared[4] = {1, 20, 200, 255};
  glClearBufferuiv(GL_COLOR, 0, cleared);
  glBindFramebuffer(GL_FRAMEBUFFER, *fb);
  glDeleteFramebuffers(1, &scratch);
  const unsigned char layers[8] = {11, 12, 13, 14, 21, 22, 23, 24};
  glGenTextures(1, volume);
  glBindTexture(GL_TEXTURE_3D, *volume);
  glTexImage3D(GL_TEXTURE_3D, 0, GL_RGBA8, 1, 1, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, layers);
  const GLfloat float_texel[4] = {0.25f, 100000.5f, -3.0f, 1.0f};
  glGenTextures(1, floats);
  glBindTexture(GL_TEXTURE_2D, *floats);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA32F, 1, 1, 0, GL_RGBA, GL_FLOAT, float_texel);
  const GLshort integer_texel[4] = {-1, 2, -32768, 32767};
  const GLuint ten_bit_texel = 1u | 1023u << 10 | 512u << 20 | 3u << 30;
  const unsigned char srgb_texel[4] = {10, 128, 200, 77};
  glGenTextures(3, exact);
  glBindTexture(GL_TEXTURE_2D, exact[0]);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA16I, 1, 1, 0, GL_RGBA_INTEGER, GL_SHORT, integer_texel);
  glBindTexture(GL_TEXTURE_2D, exact[1]);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_RGB10_A2, 1, 1, 0, GL_RGBA, GL_UNSIGNED_INT_2_10_10_10_REV, &ten_bit_texel);
  glBindTexture(GL_TEXTURE_2D, exact[2]);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_SRGB8_ALPHA8, 1, 1, 0, GL_RGBA, GL_UNSIGNED_BYTE, srgb_texel);
  glGenBuffers(1, &buffer);
  glBindBuffer(GL_ARRAY_BUFFER, buffer);
  const GLfloat triangle[6] = {-1, -1, 3, -1, -1, 3};
  glBufferData(GL_ARRAY_BUFFER, sizeof(triangle), triangle, GL_STATIC_DRAW);
  GLuint program = program_of("precision mediump float; uniform vec4 color; void main() { gl_FragColor = color; }");
  glUseProgram(program);
  glUniform4f(glGetUniformLocation(program, "color"), 0.8f, 0.6f, 0.4f, 1.0f);
  glEnableVertexAttribArray(0);
  glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, NULL);
  glFinish();
  GLenum error = glGetError();
  return error == GL_NO_ERROR ? 0 : fail("multisampled setup", error);
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  int drm = open("/dev/dri/renderD128", O_RDWR | O_CLOEXEC);
  struct gbm_device *gbm = drm < 0 ? NULL : gbm_create_device(drm);
  struct gbm_bo *bo = gbm ? gbm_bo_create(gbm, SIZE, SIZE, GBM_FORMAT_ARGB8888, GBM_BO_USE_RENDERING) : NULL;
  int prime = bo ? gbm_bo_get_fd(bo) : -1;
  if (prime < 0) return fail("gbm_bo_get_fd", 0);

  EGLDisplay dpy = eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, NULL);
  if (dpy == EGL_NO_DISPLAY || !eglInitialize(dpy, NULL, NULL)) return fail("eglInitialize", eglGetError());
  const EGLint config_attribs[] = {
      EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
      EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8,
      EGL_DEPTH_SIZE, 24, EGL_STENCIL_SIZE, 8, EGL_NONE,
  };
  EGLConfig config;
  EGLint count = 0;
  if (!eglChooseConfig(dpy, config_attribs, &config, 1, &count) || count < 1) return fail("eglChooseConfig", eglGetError());

  if (context_on_bo(dpy, config, prime)) return 1;
  glViewport(0, 0, SIZE, SIZE);
  GLuint buffer;
  glGenBuffers(1, &buffer);
  glBindBuffer(GL_ARRAY_BUFFER, buffer);
  const GLfloat triangle[6] = {-1, -1, 3, -1, -1, 3};
  glBufferData(GL_ARRAY_BUFFER, sizeof(triangle), triangle, GL_STATIC_DRAW);
  GLuint program = program_of("precision mediump float; uniform vec4 color; void main() { gl_FragColor = color; }");
  GLint linked = GL_FALSE;
  glGetProgramiv(program, GL_LINK_STATUS, &linked);
  if (!linked) return fail("glLinkProgram", glGetError());
  glUseProgram(program);
  glUniform4f(glGetUniformLocation(program, "color"), 0.8f, 0.6f, 0.4f, 1.0f);
  /* The driver sends the vertex array state with a draw. */
  glEnableVertexAttribArray(0);
  glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, NULL);
  glDrawArrays(GL_TRIANGLES, 0, 3);
  glClearColor(0.2f, 0.4f, 0.6f, 1.0f);
  glClear(GL_COLOR_BUFFER_BIT);
  glFinish();
  if (print_pixel("drawn")) return 1;
  glClearColor(0.4f, 0.6f, 0.8f, 1.0f);
  GLint bound;
  glGetIntegerv(GL_FRAMEBUFFER_BINDING, &bound);
  GLuint renderbuffer, floats, depth, stencil, scratch;
  glGenRenderbuffers(1, &renderbuffer);
  glBindRenderbuffer(GL_RENDERBUFFER, renderbuffer);
  glRenderbufferStorage(GL_RENDERBUFFER, GL_RGBA4, 1, 1);
  glGenRenderbuffers(1, &floats);
  glBindRenderbuffer(GL_RENDERBUFFER, floats);
  glRenderbufferStorage(GL_RENDERBUFFER, GL_RGBA16F, 1, 1);
  glGenRenderbuffers(1, &depth);
  glBindRenderbuffer(GL_RENDERBUFFER, depth);
  glRenderbufferStorage(GL_RENDERBUFFER, GL_DEPTH_COMPONENT16, 1, 1);
  glGenRenderbuffers(1, &stencil);
  glBindRenderbuffer(GL_RENDERBUFFER, stencil);
  glRenderbufferStorage(GL_RENDERBUFFER, GL_STENCIL_INDEX8, 1, 1);
  glGenFramebuffers(1, &scratch);
  glBindFramebuffer(GL_FRAMEBUFFER, scratch);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, renderbuffer);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, depth);
  glClearDepthf(0.25f);
  glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, floats);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, 0);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_STENCIL_ATTACHMENT, GL_RENDERBUFFER, stencil);
  glClearStencil(0xa5);
  glClear(GL_COLOR_BUFFER_BIT | GL_STENCIL_BUFFER_BIT);
  glBindFramebuffer(GL_FRAMEBUFFER, 0);
  glClear(GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT);
  glBindFramebuffer(GL_FRAMEBUFFER, bound);
  glDeleteFramebuffers(1, &scratch);
  const unsigned char texel[4] = {10, 20, 30, 40};
  GLuint texture;
  glGenTextures(1, &texture);
  glBindTexture(GL_TEXTURE_2D, texture);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, 1, 1, 0, GL_RGBA, GL_UNSIGNED_BYTE, texel);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
  GLuint cube;
  glGenTextures(1, &cube);
  glBindTexture(GL_TEXTURE_CUBE_MAP, cube);
  for (int face = 0; face < 6; face++) {
    const unsigned char of_face[4] = {50 + face, 60, 70, 80};
    glTexImage2D(GL_TEXTURE_CUBE_MAP_POSITIVE_X + face, 0, GL_RGBA, 1, 1, 0, GL_RGBA, GL_UNSIGNED_BYTE, of_face);
  }
  const unsigned char rgb_texel[3] = {90, 91, 92};
  GLuint rgb;
  glGenTextures(1, &rgb);
  glBindTexture(GL_TEXTURE_2D, rgb);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_RGB, 1, 1, 0, GL_RGB, GL_UNSIGNED_BYTE, rgb_texel);
  const unsigned short packed_texel = 16 << 11 | 32 << 5 | 31;
  GLuint packed;
  glGenTextures(1, &packed);
  glBindTexture(GL_TEXTURE_2D, packed);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_RGB, 1, 1, 0, GL_RGB, GL_UNSIGNED_SHORT_5_6_5, &packed_texel);
  const unsigned char gray_texel[2] = {77, 99};
  GLuint gray;
  glGenTextures(1, &gray);
  glBindTexture(GL_TEXTURE_2D, gray);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_LUMINANCE_ALPHA, 1, 1, 0, GL_LUMINANCE_ALPHA, GL_UNSIGNED_BYTE, gray_texel);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
  const unsigned short half_float_texel[4] = {0x3266, 0x3666, 0x38cd, 0x3c00};
  GLuint half_float;
  glGenTextures(1, &half_float);
  glBindTexture(GL_TEXTURE_2D, half_float);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, 1, 1, 0, GL_RGBA, GL_HALF_FLOAT_OES, half_float_texel);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
  if (argc > 1 && strcmp(argv[1], "image") == 0) {
    EGLClientBuffer source = (EGLClientBuffer)(uintptr_t)renderbuffer;
    if (eglCreateImageKHR(dpy, eglGetCurrentContext(), EGL_GL_RENDERBUFFER_KHR, source, NULL) == EGL_NO_IMAGE_KHR)
      return fail("eglCreateImageKHR", eglGetError());
  }
  glFinish();
  EGLSurface first_surface = eglGetCurrentSurface(EGL_DRAW), sampled_surface;
  EGLContext first_context = eglGetCurrentContext(), sampled_context;
  GLuint samples, depth_texture, integers, volume, float_texture, exact[3];
  if (multisampled(dpy, config, &sampled_surface, &sampled_context, &samples, &depth_texture, &integers, &volume,
                   &float_texture, exact))
    return 1;
  if (!eglMakeCurrent(dpy, first_surface, first_surface, first_context)) return fail("eglMakeCurrent", eglGetError());

  printf("ready\n");
  char byte;
  if (read(0, &byte, 1) != 1) return fail("read", 0);

  unsigned char pixel[4] = {0};
  glReadPixels(0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, pixel);
  GLenum status = glGetError();
  printf("status 0x%x\n", status);
  if (status == GL_NO_ERROR) {
    printf("read %u %u %u %u\n", pixel[0], pixel[1], pixel[2], pixel[3]);
    glClear(GL_COLOR_BUFFER_BIT);
    if (print_pixel("cleared")) return 1;
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (print_pixel("drew")) return 1;
    GLuint fb;
    glGenFramebuffers(1, &fb);
    glBindFramebuffer(GL_FRAMEBUFFER, fb);
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, texture, 0);
    if (print_pixel("texel")) return 1;
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_CUBE_MAP_NEGATIVE_Z, cube, 0);
    if (print_pixel("face")) return 1;
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, rgb, 0);
    if (print_pixel("rgb")) return 1;
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, packed, 0);
    if (print_pixel("packed")) return 1;
    glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, renderbuffer);
    if (print_pixel("renderbuffer")) return 1;
    glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, floats);
    float float_pixel[4] = {0};
    glReadPixels(0, 0, 1, 1, GL_RGBA, GL_FLOAT, float_pixel);
    if (glGetError() != GL_NO_ERROR) return fail("glReadPixels", 0);
    printf("floats %.3f %.3f %.3f %.3f\n", float_pixel[0], float_pixel[1], float_pixel[2], float_pixel[3]);
    glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, renderbuffer);
    glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, depth);
    glEnable(GL_DEPTH_TEST);
    glDepthMask(GL_FALSE);
    glDepthRangef(0.3f, 0.3f);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (print_pixel("farther")) return 1;
    glDepthRangef(0.2f, 0.2f);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (print_pixel("nearer")) return 1;
    glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, 0);
    glBindFramebuffer(GL_FRAMEBUFFER, 0);
    glClear(GL_COLOR_BUFFER_BIT);
    glDepthRangef(0.3f, 0.3f);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (print_pixel("surface-farther")) return 1;
    glDepthRangef(0.2f, 0.2f);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (print_pixel("surface-nearer")) return 1;
    glDisable(GL_DEPTH_TEST);
    glClear(GL_COLOR_BUFFER_BIT);
    glEnable(GL_STENCIL_TEST);
    glStencilFunc(GL_EQUAL, 0xa4, 0xff);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (print_pixel("other")) return 1;
    glStencilFunc(GL_EQUAL, 0xa5, 0xff);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (print_pixel("same")) return 1;
    glBindFramebuffer(GL_FRAMEBUFFER, fb);
    glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_STENCIL_ATTACHMENT, GL_RENDERBUFFER, stencil);
    glClear(GL_COLOR_BUFFER_BIT);
    glStencilFunc(GL_EQUAL, 0xa4, 0xff);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (print_pixel("stencil-other")) return 1;
    glStencilFunc(GL_EQUAL, 0xa5, 0xff);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (print_pixel("stencil-same")) return 1;
    glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_STENCIL_ATTACHMENT, GL_RENDERBUFFER, 0);
    glDisable(GL_STENCIL_TEST);
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, texture, 0);
    glUseProgram(program_of("precision mediump float; uniform sampler2D gray; void main() { gl_FragColor = texture2D(gray, vec2(0.5)); }"));
    glBindTexture(GL_TEXTURE_2D, gray);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (print_pixel("sampled")) return 1;
    glBindTexture(GL_TEXTURE_2D, half_float);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (print_pixel("half-float")) return 1;
  }
  if (!eglMakeCurrent(dpy, sampled_surface, sampled_surface, sampled_context)) return fail("eglMakeCurrent", eglGetError());
  GLuint resolved_image, resolved;
  glGenRenderbuffers(1, &resolved_image);
  glBindRenderbuffer(GL_RENDERBUFFER, resolved_image);
  glRenderbufferStorage(GL_RENDERBUFFER, GL_RGBA8, SAMPLED, SAMPLED);
  glGenFramebuffers(1, &resolved);
  glBindFramebuffer(GL_FRAMEBUFFER, resolved);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, resolved_image);
  resolve(samples, resolved);
  glReadPixels(0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, pixel);
  status = glGetError();
  printf("multisample-status 0x%x\n", status);
  if (status == GL_NO_ERROR) {
    printf("multisample %u %u %u %u\n", pixel[0], pixel[1], pixel[2], pixel[3]);
    glBindFramebuffer(GL_FRAMEBUFFER, samples);
    glEnable(GL_DEPTH_TEST);
    glDepthMask(GL_FALSE);
    glDepthRangef(0.3f, 0.3f);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (print_resolved("multisample-farther", samples, resolved)) return 1;
    glDepthRangef(0.2f, 0.2f);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (print_resolved("multisample-nearer", samples, resolved)) return 1;
    glDisable(GL_DEPTH_TEST);
    glClear(GL_COLOR_BUFFER_BIT);
    glEnable(GL_STENCIL_TEST);
    glStencilFunc(GL_EQUAL, 0xa4, 0xff);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (print_resolved("multisample-other", samples, resolved)) return 1;
    glStencilFunc(GL_EQUAL, 0xa5, 0xff);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (print_resolved("multisample-same", samples, resolved)) return 1;
    glDisable(GL_STENCIL_TEST);
    glBindFramebuffer(GL_FRAMEBUFFER, resolved);
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_TEXTURE_2D, depth_texture, 0);
    glClear(GL_COLOR_BUFFER_BIT);
    glEnable(GL_DEPTH_TEST);
    glDepthRangef(0.3f, 0.3f);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (print_pixel("depth-texture-farther")) return 1;
    glDepthRangef(0.2f, 0.2f);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (print_pixel("depth-texture-nearer")) return 1;
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_TEXTURE_2D, 0, 0);
    glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, integers);
    GLuint integer_pixel[4] = {0};
    glReadPixels(0, 0, 1, 1, GL_RGBA_INTEGER, GL_UNSIGNED_INT, integer_pixel);
    if (glGetError() != GL_NO_ERROR) return fail("glReadPixels", 0);
    printf("integers %u %u %u %u\n", integer_pixel[0], integer_pixel[1], integer_pixel[2], integer_pixel[3]);
    glFramebufferTextureLayer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, volume, 0, 1);
    if (print_pixel("layer")) return 1;
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, float_texture, 0);
    float float_texel[4] = {0};
    glReadPixels(0, 0, 1, 1, GL_RGBA, GL_FLOAT, float_texel);
    if (glGetError() != GL_NO_ERROR) return fail("glReadPixels", 0);
    printf("float-texel %.3f %.3f %.3f %.3f\n", float_texel[0], float_texel[1], float_texel[2], float_texel[3]);
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, exact[0], 0);
    GLint integer_texel[4] = {0};
    glReadPixels(0, 0, 1, 1, GL_RGBA_INTEGER, GL_INT, integer_texel);
    if (glGetError() != GL_NO_ERROR) return fail("glReadPixels", 0);
    printf("integer-texel %d %d %d %d\n", integer_texel[0], integer_texel[1], integer_texel[2], integer_texel[3]);
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, exact[1], 0);
    GLuint word = 0;
    glReadPixels(0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_INT_2_10_10_10_REV, &word);
    if (glGetError() != GL_NO_ERROR) return fail("glReadPixels", 0);
    printf("ten-bit-texel %u %u %u %u\n", word & 1023, word >> 10 & 1023, word >> 20 & 1023, word >> 30);
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, exact[2], 0);
    if (print_pixel("srgb-texel")) return 1;
  }
  if (context_on_bo(dpy, config, prime) || print_pixel("kept")) return 1;
  return 0;
}
