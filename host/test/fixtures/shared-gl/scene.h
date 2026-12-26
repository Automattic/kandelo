/* The interface of libscene, a library that draws with EGL and OpenGL ES. */
#ifndef SCENE_H
#define SCENE_H
#include <EGL/egl.h>
#include <GLES2/gl2.h>
#include <sys/types.h>

#define SCENE_SIZE 16

struct scene {
  EGLDisplay display;
  EGLSurface surface;
  EGLContext context;
};

/* From eglInitialize to eglMakeCurrent on a pbuffer. NULL, or the call that failed. */
const char *scene_open(struct scene *scene);
/* Release the thread's context and terminate the display. */
const char *scene_close(struct scene *scene);
/* Clear the 4x4 pixels at the bottom left to blue and draw a green triangle
 * over the top right half of the current surface. */
const char *scene_draw(void);
EGLContext scene_current(void);
/* The library's own view of an entry point: &glClear, and what
 * eglGetProcAddress says. */
void *scene_address_of_clear(void);
void *scene_proc(const char *name);
/* Leave GL_INVALID_ENUM for the next glGetError, whoever calls it. */
void scene_make_error(void);
/* fork, called with the library's frame on the stack. */
pid_t scene_fork(void);
/* Nanoseconds for each of `count` calls made by the library. */
double scene_time_get_error(int count);
double scene_time_uniform(GLint location, int count);
double scene_time_draw(int count);

#endif
