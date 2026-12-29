/*
 * kgpu-egl-triangle: the first draws of the Rust GL driver
 * (crates/kandelo-gl, the SDK sysroot's libEGL.a), GLES 2.0 shaders
 * that the driver emits as GLSL ES 3.00 and the GPU worker compiles.
 *
 * After the same EGL setup as kgpu-egl-clear (here a 64x64 pbuffer and an
 * ES2 context), it clears to opaque black and draws four triangles, one
 * at each corner but the top right and one at the center:
 *
 *  1. bottom left, glDrawArrays from client arrays, with red, green and
 *     blue vertices interpolated across it (program A);
 *  2. bottom right, all green, glDrawElements of 16-bit indices in an
 *     element buffer over an interleaved vertex buffer (program A);
 *  3. top left, all blue, glDrawElements of 8-bit client indices over
 *     client arrays (program A);
 *  4. the center, yellow from a uniform of program B, which is set while
 *     program B is in use but drawn only after program A's three draws: so
 *     the upload reaches the GPU while program A is the one the GL context
 *     last installed, which the WebGL 2 backend must install B for and
 *     put back (slice 4b Task 5 obligation 8).
 *
 * It reads the whole surface back and prints the pixels at the four
 * corners and the center, then `triangle ok`. The solid triangles' pixels
 * and the untouched corner are exact on every renderer; the interpolated
 * corner pixel is (0.96875, 0.015625, 0.015625) of full scale, which a
 * renderer may round either way.
 *
 * WHY it exists: it proves drawing end to end on the engine's own WebGL 2
 * (apps/browser-demos/test/kgpu-egl-triangle.spec.ts) and the WebGL 2 test
 * double (host/node/test/kgpu-host.test.ts): program creation from emitted
 * GLSL, uniforms, client and buffer vertex arrays, both index sources and
 * the draw-time state. Only the Khronos headers are used.
 *
 * A failing EGL or GL call prints `kgpu-egl-triangle: <call> failed:
 * 0x<error>` and exits 1.
 */
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#define SIZE 64

static int egl_fail(const char *call) {
  printf("kgpu-egl-triangle: %s failed: 0x%x\n", call, (unsigned)eglGetError());
  return 1;
}

static int gl_check(const char *call) {
  GLenum error = glGetError();
  if (error == GL_NO_ERROR) return 0;
  printf("kgpu-egl-triangle: %s failed: 0x%x\n", call, (unsigned)error);
  return 1;
}

static GLuint shader(GLenum type, const char *source) {
  GLuint s = glCreateShader(type);
  glShaderSource(s, 1, &source, NULL);
  glCompileShader(s);
  GLint ok = 0;
  glGetShaderiv(s, GL_COMPILE_STATUS, &ok);
  if (!ok) {
    char log[512] = "";
    glGetShaderInfoLog(s, sizeof log, NULL, log);
    printf("kgpu-egl-triangle: compile failed: %s\n", log);
    return 0;
  }
  return s;
}

/* Links a program of the two sources with a_pos at 0 and a_color at 1. */
static GLuint program(const char *vs, const char *fs) {
  GLuint v = shader(GL_VERTEX_SHADER, vs), f = shader(GL_FRAGMENT_SHADER, fs);
  if (!v || !f) return 0;
  GLuint p = glCreateProgram();
  glAttachShader(p, v);
  glAttachShader(p, f);
  glBindAttribLocation(p, 0, "a_pos");
  glBindAttribLocation(p, 1, "a_color");
  glLinkProgram(p);
  GLint ok = 0;
  glGetProgramiv(p, GL_LINK_STATUS, &ok);
  if (!ok) {
    char log[512] = "";
    glGetProgramInfoLog(p, sizeof log, NULL, log);
    printf("kgpu-egl-triangle: link failed: %s\n", log);
    return 0;
  }
  return p;
}

static const char *vertex_color_vs =
    "attribute vec4 a_pos; attribute vec4 a_color; varying vec4 v_color;\n"
    "void main() { v_color = a_color; gl_Position = a_pos; }\n";
static const char *vertex_color_fs =
    "precision mediump float; varying vec4 v_color;\n"
    "void main() { gl_FragColor = v_color; }\n";
static const char *uniform_color_vs = "attribute vec4 a_pos; void main() { gl_Position = a_pos; }\n";
static const char *uniform_color_fs =
    "precision mediump float; uniform vec4 u_color;\n"
    "void main() { gl_FragColor = u_color; }\n";

int main(void) {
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
  const EGLint surface_attribs[] = {EGL_WIDTH, SIZE, EGL_HEIGHT, SIZE, EGL_NONE};
  EGLSurface surface = eglCreatePbufferSurface(dpy, config, surface_attribs);
  if (surface == EGL_NO_SURFACE) return egl_fail("eglCreatePbufferSurface");
  if (!eglBindAPI(EGL_OPENGL_ES_API)) return egl_fail("eglBindAPI");
  const EGLint context_attribs[] = {EGL_CONTEXT_MAJOR_VERSION, 2, EGL_NONE};
  EGLContext context = eglCreateContext(dpy, config, EGL_NO_CONTEXT, context_attribs);
  if (context == EGL_NO_CONTEXT) return egl_fail("eglCreateContext");
  if (!eglMakeCurrent(dpy, surface, surface, context)) return egl_fail("eglMakeCurrent");

  GLuint a = program(vertex_color_vs, vertex_color_fs);
  GLuint b = program(uniform_color_vs, uniform_color_fs);
  if (!a || !b) return 1;
  glClearColor(0.0f, 0.0f, 0.0f, 1.0f);
  glClear(GL_COLOR_BUFFER_BIT);

  /* Program B's color, set while B is in use; B draws last. */
  glUseProgram(b);
  glUniform4f(glGetUniformLocation(b, "u_color"), 1.0f, 1.0f, 0.0f, 1.0f);
  glUseProgram(a);
  if (gl_check("program setup")) return 1;

  /* 1. Client arrays, interpolated red, green and blue. */
  static const GLfloat corner_pos[] = {-1, -1, 0, 1, 0, -1, 0, 1, -1, 0, 0, 1};
  static const GLfloat corner_color[] = {1, 0, 0, 1, 0, 1, 0, 1, 0, 0, 1, 1};
  glVertexAttribPointer(0, 4, GL_FLOAT, GL_FALSE, 0, corner_pos);
  glVertexAttribPointer(1, 4, GL_FLOAT, GL_FALSE, 0, corner_color);
  glEnableVertexAttribArray(0);
  glEnableVertexAttribArray(1);
  glDrawArrays(GL_TRIANGLES, 0, 3);
  if (gl_check("glDrawArrays")) return 1;

  /* 2. An interleaved vertex buffer (position, color) and 16-bit indices
   * in an element buffer, reaching vertex 3 of 4. */
  static const GLfloat green[] = {
      9, 9, 0, 1, 0, 0, 0, 1, /* unused: index 0 is never named */
      1, -1, 0, 1, 0, 1, 0, 1,
      1, 0, 0, 1, 0, 1, 0, 1,
      0, -1, 0, 1, 0, 1, 0, 1,
  };
  static const GLushort green_indices[] = {1, 2, 3};
  GLuint buffers[2];
  glGenBuffers(2, buffers);
  glBindBuffer(GL_ARRAY_BUFFER, buffers[0]);
  glBufferData(GL_ARRAY_BUFFER, sizeof green, green, GL_STATIC_DRAW);
  glBindBuffer(GL_ELEMENT_ARRAY_BUFFER, buffers[1]);
  glBufferData(GL_ELEMENT_ARRAY_BUFFER, sizeof green_indices, green_indices, GL_STATIC_DRAW);
  glVertexAttribPointer(0, 4, GL_FLOAT, GL_FALSE, 32, (const void *)0);
  glVertexAttribPointer(1, 4, GL_FLOAT, GL_FALSE, 32, (const void *)16);
  glDrawElements(GL_TRIANGLES, 3, GL_UNSIGNED_SHORT, (const void *)0);
  if (gl_check("glDrawElements (buffer)")) return 1;

  /* 3. Client arrays and 8-bit client indices. */
  glBindBuffer(GL_ARRAY_BUFFER, 0);
  glBindBuffer(GL_ELEMENT_ARRAY_BUFFER, 0);
  static const GLfloat blue_pos[] = {-1, 1, 0, 1, -1, 0, 0, 1, 0, 1, 0, 1};
  static const GLfloat blue_color[] = {0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1};
  static const GLubyte blue_indices[] = {0, 1, 2};
  glVertexAttribPointer(0, 4, GL_FLOAT, GL_FALSE, 0, blue_pos);
  glVertexAttribPointer(1, 4, GL_FLOAT, GL_FALSE, 0, blue_color);
  glDrawElements(GL_TRIANGLES, 3, GL_UNSIGNED_BYTE, blue_indices);
  if (gl_check("glDrawElements (client)")) return 1;

  /* 4. Program B at the center, its uniform uploaded at this draw. */
  glUseProgram(b);
  glDisableVertexAttribArray(1);
  static const GLfloat center_pos[] = {-0.25f, -0.25f, 0, 1, 0.25f, -0.25f, 0, 1, 0, 0.25f, 0, 1};
  glVertexAttribPointer(0, 4, GL_FLOAT, GL_FALSE, 0, center_pos);
  glDrawArrays(GL_TRIANGLES, 0, 3);
  if (gl_check("glDrawArrays (program B)")) return 1;

  static uint8_t pixels[SIZE * SIZE * 4];
  memset(pixels, 0xee, sizeof pixels);
  glReadPixels(0, 0, SIZE, SIZE, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
  if (gl_check("glReadPixels")) return 1;
  static const int at[][2] = {{0, 0}, {SIZE - 1, 0}, {0, SIZE - 1}, {SIZE - 1, SIZE - 1}, {SIZE / 2, SIZE / 2}};
  for (unsigned i = 0; i < sizeof at / sizeof at[0]; i++) {
    const uint8_t *p = pixels + 4 * (at[i][1] * SIZE + at[i][0]);
    printf("pixel %d,%d %u %u %u %u\n", at[i][0], at[i][1], p[0], p[1], p[2], p[3]);
  }
  if (!eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT)) return egl_fail("eglMakeCurrent");
  eglDestroyContext(dpy, context);
  eglDestroySurface(dpy, surface);
  eglTerminate(dpy);
  printf("triangle ok\n");
  return 0;
}
