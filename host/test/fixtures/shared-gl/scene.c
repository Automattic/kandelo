/* libscene: the library half of the shared GL driver test. Without the
 * shared driver it is part of the program, the static half of the
 * measurements. WHY C: the test uses EGL and GLES as their C users do. */
#include "scene.h"

#include <EGL/eglext.h>
#include <time.h>
#include <unistd.h>

const char *scene_open(struct scene *scene) {
  static const EGLint config_attributes[] = {
      EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_NONE};
  static const EGLint surface_attributes[] = {EGL_WIDTH, SCENE_SIZE, EGL_HEIGHT, SCENE_SIZE, EGL_NONE};
  static const EGLint context_attributes[] = {EGL_CONTEXT_MAJOR_VERSION, 2, EGL_NONE};
  EGLConfig config;
  EGLint configs = 0;
  scene->display = eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, NULL);
  if (scene->display == EGL_NO_DISPLAY) return "eglGetPlatformDisplay";
  if (!eglInitialize(scene->display, NULL, NULL)) return "eglInitialize";
  if (!eglChooseConfig(scene->display, config_attributes, &config, 1, &configs) || configs < 1)
    return "eglChooseConfig";
  scene->surface = eglCreatePbufferSurface(scene->display, config, surface_attributes);
  if (scene->surface == EGL_NO_SURFACE) return "eglCreatePbufferSurface";
  scene->context = eglCreateContext(scene->display, config, EGL_NO_CONTEXT, context_attributes);
  if (scene->context == EGL_NO_CONTEXT) return "eglCreateContext";
  if (!eglMakeCurrent(scene->display, scene->surface, scene->surface, scene->context)) return "eglMakeCurrent";
  return NULL;
}

const char *scene_close(struct scene *scene) {
  if (!eglMakeCurrent(scene->display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT)) return "eglMakeCurrent";
  if (!eglDestroyContext(scene->display, scene->context)) return "eglDestroyContext";
  if (!eglDestroySurface(scene->display, scene->surface)) return "eglDestroySurface";
  return NULL;
}

static GLuint compile(GLenum type, const char *source) {
  GLuint shader = glCreateShader(type);
  glShaderSource(shader, 1, &source, NULL);
  glCompileShader(shader);
  return shader;
}

const char *scene_draw(void) {
  static const GLfloat corners[] = {1, 1, -1, 1, 1, -1};
  GLint linked = 0;
  GLuint program = glCreateProgram();
  glEnable(GL_SCISSOR_TEST);
  glScissor(0, 0, 4, 4);
  glClearColor(0, 0, 1, 1);
  glClear(GL_COLOR_BUFFER_BIT);
  glDisable(GL_SCISSOR_TEST);
  glAttachShader(program, compile(GL_VERTEX_SHADER,
      "attribute vec2 a_pos; void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }"));
  glAttachShader(program, compile(GL_FRAGMENT_SHADER,
      "precision mediump float; uniform vec4 u_color; void main() { gl_FragColor = u_color; }"));
  glBindAttribLocation(program, 0, "a_pos");
  glLinkProgram(program);
  glGetProgramiv(program, GL_LINK_STATUS, &linked);
  if (!linked) return "glLinkProgram";
  glUseProgram(program);
  glUniform4f(glGetUniformLocation(program, "u_color"), 0, 1, 0, 1);
  glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, corners);
  glEnableVertexAttribArray(0);
  glDrawArrays(GL_TRIANGLES, 0, 3);
  return glGetError() == GL_NO_ERROR ? NULL : "glDrawArrays";
}

EGLContext scene_current(void) { return eglGetCurrentContext(); }
void *scene_address_of_clear(void) { return (void *)glClear; }
void *scene_proc(const char *name) { return (void *)eglGetProcAddress(name); }
void scene_make_error(void) { glEnable(GL_TRIANGLES); }
pid_t scene_fork(void) { return fork(); }

static double now(void) {
  struct timespec time;
  clock_gettime(CLOCK_MONOTONIC, &time);
  return time.tv_sec * 1e9 + time.tv_nsec;
}

double scene_time_get_error(int count) {
  double start = now();
  for (int i = 0; i < count; i++) glGetError();
  return (now() - start) / count;
}

double scene_time_uniform(GLint location, int count) {
  double start = now();
  for (int i = 0; i < count; i++) glUniform4f(location, i, 0, 0, 1);
  return (now() - start) / count;
}

double scene_time_draw(int count) {
  double start = now();
  for (int i = 0; i < count; i++) glDrawArrays(GL_TRIANGLES, 0, 3);
  glFinish();
  return (now() - start) / count;
}
