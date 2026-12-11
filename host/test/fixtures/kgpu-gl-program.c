/*
 * Slice 4b Task 2 on Node: a GLES 2 program reaches the GPU worker. The
 * program compiles and links two GLSL ES 1.00 shaders, which the driver
 * emits as GLSL ES 3.00 and sends without waiting; glUseProgram changes
 * only the driver's model. glFinish then waits for the submission: had the
 * GPU worker's WebGL 2 (the test double, which judges GLSL with glslang)
 * refused the emitted program, the context would be lost and the driver
 * would say so on stderr. Uniforms are set and read back through the C
 * entry points (Task 3). No draw is made.
 */
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <stdio.h>
#include <string.h>

static const char *vs =
  "attribute vec4 a_pos;\n"
  "attribute mat2 a_m;\n"
  "struct Light { vec3 dir; float k[2]; };\n"
  "uniform Light u_lights[2];\n"
  "uniform mat4 u_mvp;\n"
  "varying vec2 v_uv;\n"
  "void main() {\n"
  "  v_uv = a_m[0] + a_m[1] * u_lights[1].k[1];\n"
  "  gl_Position = u_mvp * a_pos + vec4(u_lights[0].dir, 0.0);\n"
  "}\n";

static const char *fs =
  "#extension GL_OES_standard_derivatives : enable\n"
  "precision mediump float;\n"
  "uniform sampler2D u_tex[2];\n"
  "varying vec2 v_uv;\n"
  "void main() {\n"
  "  vec4 c = vec4(0.0);\n"
  "  for (int i = 0; i < 2; i++) c += texture2D(u_tex[i], v_uv);\n"
  "  gl_FragColor = c + vec4(fwidth(v_uv), dFdx(v_uv.x), 1.0);\n"
  "}\n";

static GLuint shader(GLenum type, const char *text) {
  GLuint s = glCreateShader(type);
  glShaderSource(s, 1, &text, NULL);
  glCompileShader(s);
  GLint ok = 0;
  glGetShaderiv(s, GL_COMPILE_STATUS, &ok);
  if (!ok) {
    char log[512];
    glGetShaderInfoLog(s, sizeof log, NULL, log);
    printf("compile failed: %s\n", log);
  }
  return s;
}

int main(void) {
  EGLDisplay dpy = eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, NULL);
  EGLint major, minor;
  if (dpy == EGL_NO_DISPLAY || !eglInitialize(dpy, &major, &minor)) {
    printf("no display 0x%x\n", (unsigned)eglGetError());
    return 1;
  }
  static const EGLint attribs[] = {EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE};
  EGLContext ctx = eglCreateContext(dpy, EGL_NO_CONFIG_KHR, EGL_NO_CONTEXT, attribs);
  if (ctx == EGL_NO_CONTEXT || !eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, ctx)) {
    printf("context 0x%x\n", (unsigned)eglGetError());
    return 1;
  }
  const char *extensions = (const char *)glGetString(GL_EXTENSIONS);
  printf("derivatives %d\n", extensions && strstr(extensions, "GL_OES_standard_derivatives") != NULL);
  GLuint p = glCreateProgram();
  glAttachShader(p, shader(GL_VERTEX_SHADER, vs));
  glAttachShader(p, shader(GL_FRAGMENT_SHADER, fs));
  glLinkProgram(p);
  GLint linked = 0;
  glGetProgramiv(p, GL_LINK_STATUS, &linked);
  glUseProgram(p);
  /* Uniforms through the C entry points (slice 4b Task 3): set in the
   * model, read back from it. No draw, so nothing is uploaded yet. */
  static const GLfloat mvp[16] = {1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16};
  static const GLint units[2] = {3, 4};
  glUniformMatrix4fv(glGetUniformLocation(p, "u_mvp"), 1, GL_FALSE, mvp);
  glUniform1f(glGetUniformLocation(p, "u_lights[1].k[1]"), 2.5f);
  glUniform1iv(glGetUniformLocation(p, "u_tex"), 2, units);
  GLfloat got[16] = {0}, k = 0;
  GLint unit = 0;
  glGetUniformfv(p, glGetUniformLocation(p, "u_mvp"), got);
  glGetUniformfv(p, glGetUniformLocation(p, "u_lights[1].k[1]"), &k);
  glGetUniformiv(p, glGetUniformLocation(p, "u_tex[1]"), &unit);
  printf("uniforms %d\n", memcmp(got, mvp, sizeof mvp) == 0 && k == 2.5f && unit == 4);
  /* A second program, relinked and deleted: its executables come and go. */
  GLuint q = glCreateProgram();
  glAttachShader(q, shader(GL_VERTEX_SHADER, vs));
  glAttachShader(q, shader(GL_FRAGMENT_SHADER, fs));
  glLinkProgram(q);
  glLinkProgram(q);
  glDeleteProgram(q);
  glFinish();
  printf("linked %d error 0x%x\n", linked, (unsigned)glGetError());
  eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
  eglDestroyContext(dpy, ctx);
  eglTerminate(dpy);
  return 0;
}
