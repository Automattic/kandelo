/*
 * kgpu-egl-float: a floating-point color buffer keeps colors outside
 * [0, 1] (GL_EXT_color_buffer_half_float §3.8.2), and a fixed-point one
 * clamps them (GLES 2.0.25 §4.1.8), through the Rust GL driver
 * (crates/kandelo-gl) on the engine's own WebGL 2.
 *
 * After a surfaceless ES2 context on a 4x4 pbuffer, it draws one
 * full-target triangle whose fragment color is (2, -1, 0.5, 3) into an
 * RGBA16F renderbuffer, and then into an RGBA8 one, and reads each back:
 * RGBA floats from the first (`float <r> <g> <b> <a>`), RGBA bytes from the
 * second (`fixed <r> <g> <b> <a>`). Then `float ok`.
 *
 * WHY it exists: the driver's fragment wrapper clamps the color to the
 * draw target's bounds (ruling F12, half-float review C1). The WebGL 2
 * test double does not rasterize floating-point targets, so only a real
 * engine (apps/browser-demos/test/kgpu-egl-float.spec.ts) shows that a
 * draw into a half-float buffer is not clamped. Only the Khronos headers
 * are used.
 *
 * A failing EGL or GL call prints `kgpu-egl-float: <call> failed:
 * 0x<error>` and exits 1.
 */
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <GLES2/gl2ext.h>
#include <stdio.h>
#include <string.h>

#define SIZE 4

static int egl_fail(const char *call) {
  printf("kgpu-egl-float: %s failed: 0x%x\n", call, (unsigned)eglGetError());
  return 1;
}

static int gl_check(const char *call) {
  GLenum error = glGetError();
  if (error == GL_NO_ERROR) return 0;
  printf("kgpu-egl-float: %s failed: 0x%x\n", call, (unsigned)error);
  return 1;
}

static GLuint shader(GLenum type, const char *source) {
  GLuint s = glCreateShader(type);
  glShaderSource(s, 1, &source, NULL);
  glCompileShader(s);
  GLint ok = 0;
  glGetShaderiv(s, GL_COMPILE_STATUS, &ok);
  return ok ? s : 0;
}

static const char *vs = "attribute vec4 a_pos; void main() { gl_Position = a_pos; }\n";
static const char *fs = "precision mediump float; void main() { gl_FragColor = vec4(2.0, -1.0, 0.5, 3.0); }\n";
static const GLfloat triangle[] = {-1, -1, 0, 1, 3, -1, 0, 1, -1, 3, 0, 1};

/* A framebuffer object with a SIZE x SIZE renderbuffer of `format`. */
static GLuint target(GLenum format) {
  GLuint rb = 0, fb = 0;
  glGenRenderbuffers(1, &rb);
  glBindRenderbuffer(GL_RENDERBUFFER, rb);
  glRenderbufferStorage(GL_RENDERBUFFER, format, SIZE, SIZE);
  glGenFramebuffers(1, &fb);
  glBindFramebuffer(GL_FRAMEBUFFER, fb);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
  return glCheckFramebufferStatus(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE ? fb : 0;
}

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
  const char *extensions = (const char *)glGetString(GL_EXTENSIONS);
  if (!extensions || !strstr(extensions, "GL_EXT_color_buffer_half_float")) {
    printf("kgpu-egl-float: GL_EXT_color_buffer_half_float is not advertised\n");
    return 1;
  }

  GLuint v = shader(GL_VERTEX_SHADER, vs), f = shader(GL_FRAGMENT_SHADER, fs);
  if (!v || !f) return gl_check("glCompileShader") ? 1 : (printf("kgpu-egl-float: compile failed\n"), 1);
  GLuint p = glCreateProgram();
  glAttachShader(p, v);
  glAttachShader(p, f);
  glBindAttribLocation(p, 0, "a_pos");
  glLinkProgram(p);
  glUseProgram(p);
  glEnableVertexAttribArray(0);
  glVertexAttribPointer(0, 4, GL_FLOAT, GL_FALSE, 0, triangle);
  if (gl_check("program setup")) return 1;

  if (!target(GL_RGBA16F_EXT)) return gl_check("RGBA16F framebuffer") ? 1 : (printf("kgpu-egl-float: RGBA16F incomplete\n"), 1);
  glViewport(0, 0, SIZE, SIZE);
  glDrawArrays(GL_TRIANGLES, 0, 3);
  GLfloat floats[SIZE * SIZE * 4];
  glReadPixels(0, 0, SIZE, SIZE, GL_RGBA, GL_FLOAT, floats);
  if (gl_check("float draw and read")) return 1;
  printf("float %g %g %g %g\n", floats[0], floats[1], floats[2], floats[3]);

  if (!target(GL_RGBA8_OES)) return gl_check("RGBA8 framebuffer") ? 1 : (printf("kgpu-egl-float: RGBA8 incomplete\n"), 1);
  glDrawArrays(GL_TRIANGLES, 0, 3);
  unsigned char bytes[SIZE * SIZE * 4];
  glReadPixels(0, 0, SIZE, SIZE, GL_RGBA, GL_UNSIGNED_BYTE, bytes);
  if (gl_check("fixed draw and read")) return 1;
  printf("fixed %u %u %u %u\n", bytes[0], bytes[1], bytes[2], bytes[3]);
  printf("float ok\n");
  return 0;
}
