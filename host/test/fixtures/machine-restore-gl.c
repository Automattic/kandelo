/*
 * A program whose picture is in a GPU buffer object, for
 * host/test/machine-restore.test.ts.
 *
 * It makes a 64x64 ARGB8888 GPU BO with gbm_bo_create, imports its dma-buf
 * as an EGLImage and makes a renderbuffer its sibling, the color of a
 * framebuffer object. It gives a GL buffer the vertices of a triangle that
 * covers the target, links a program, sets its color uniform and uses it,
 * sets its vertex array to the buffer, draws the triangle and clears. It
 * prints "drawn r g b a", the pixel it reads back, sets another clear
 * color, gives a texture, each face of a cube map texture, a texture of
 * RGB bytes and a texture of RGB 5-6-5 shorts one texel, prints "ready",
 * and waits for a byte on its standard input. The test
 * freezes the machine there and restores it in a new host. With the
 * argument "luminance" the context also holds a luminance texture, which
 * a machine checkpoint does not carry.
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
 * "packed r g b a".
 * The program then makes a second context,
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
#include <fcntl.h>
#include <gbm.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#define SIZE 64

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

/* A linked program that gives every fragment the color of its uniform. */
static GLuint color_program(void) {
  GLuint program = glCreateProgram();
  glAttachShader(program, shader(GL_VERTEX_SHADER, "attribute vec4 pos; void main() { gl_Position = pos; }"));
  glAttachShader(program, shader(GL_FRAGMENT_SHADER, "precision mediump float; uniform vec4 color; void main() { gl_FragColor = color; }"));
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
      EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8, EGL_NONE,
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
  GLuint program = color_program();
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
  if (argc > 1 && strcmp(argv[1], "luminance") == 0) {
    GLuint luminance;
    glGenTextures(1, &luminance);
    glBindTexture(GL_TEXTURE_2D, luminance);
    glTexImage2D(GL_TEXTURE_2D, 0, GL_LUMINANCE, 1, 1, 0, GL_LUMINANCE, GL_UNSIGNED_BYTE, NULL);
  }
  glFinish();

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
  }
  if (context_on_bo(dpy, config, prime) || print_pixel("kept")) return 1;
  return 0;
}
