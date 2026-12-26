/* The program half of the shared GL driver test. It and libscene both call
 * EGL and GLES, so every check here fails if they have a driver each.
 * It prints `shared-gl passed` at the end.
 *
 * WHY C: the test uses EGL and GLES as their C users do. */
#include "scene.h"

#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static const char *who = "program";

static void check(int ok, const char *what) {
  if (ok) return;
  printf("%s: %s failed (EGL 0x%x, GL 0x%x)\n", who, what, (unsigned)eglGetError(), (unsigned)glGetError());
  _exit(1);
}
static void run(const char *failed) { check(!failed, failed); }

/* The program clears to red, the library draws over it, and the program
 * reads both back. Returns the triangle's pixel, which only a renderer that
 * rasterizes turns green: Node's test double does not. */
static const uint8_t *frame(void) {
  static const uint8_t red[] = {255, 0, 0, 255}, blue[] = {0, 0, 255, 255};
  static _Thread_local uint8_t pixels[SCENE_SIZE * SCENE_SIZE * 4];
  glClearColor(1, 0, 0, 1);
  glClear(GL_COLOR_BUFFER_BIT);
  run(scene_draw());
  glReadPixels(0, 0, SCENE_SIZE, SCENE_SIZE, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
  check(glGetError() == GL_NO_ERROR, "glReadPixels");
  check(!memcmp(pixels, blue, 4), "the library's pixel");
  check(!memcmp(pixels + (8 * SCENE_SIZE + 1) * 4, red, 4), "the program's pixel");
  return pixels + sizeof(pixels) - 4;
}

static void one_driver(const struct scene *scene) {
  GLuint texture = 0;
  check(eglGetCurrentContext() == scene->context, "the program sees the library's context");
  check(scene_current() == scene->context, "the library sees its context");
  check((void *)glClear == scene_address_of_clear(), "glClear has one address");
  check((void *)eglGetProcAddress("glClear") == scene_proc("glClear"), "eglGetProcAddress has one answer");
  scene_make_error();
  check(glGetError() == GL_INVALID_ENUM, "the program reads the library's error");
  glGenTextures(1, &texture);
  glBindTexture(GL_TEXTURE_2D, texture);
  check(texture && glIsTexture(texture), "glIsTexture");
}

static void *thread(void *argument) {
  const struct scene *other = argument;
  struct scene mine;
  check(eglGetCurrentContext() == EGL_NO_CONTEXT && scene_current() == EGL_NO_CONTEXT, "a new thread has no context");
  run(scene_open(&mine));
  check(mine.context != other->context, "a thread's own context");
  one_driver(&mine);
  frame();
  run(scene_close(&mine));
  return NULL;
}

/* `forker` is fork itself or the library's call to it. The child has none
 * of the parent's GPU contexts, starts EGL again and draws. */
static void fork_with_a_context(pid_t (*forker)(void), const struct scene *parent, const char *name) {
  int status = 0;
  pid_t child = forker();
  check(child >= 0, "fork");
  if (child == 0) {
    struct scene mine;
    who = name;
    check(eglGetCurrentContext() == EGL_NO_CONTEXT && scene_current() == EGL_NO_CONTEXT, "no inherited context");
    run(scene_open(&mine));
    one_driver(&mine);
    frame();
    run(scene_close(&mine));
    printf("%s passed\n", name);
    fflush(stdout);
    _exit(0);
  }
  check(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0, "the child");
  one_driver(parent);
  frame();
}

int main(void) {
  struct scene scene;
  pthread_t id;
  run(scene_open(&scene));
  const uint8_t *triangle = frame();
  printf("triangle %d %d %d %d\n", triangle[0], triangle[1], triangle[2], triangle[3]);
  fflush(stdout);
  one_driver(&scene);
  fork_with_a_context(fork, &scene, "child of the program");
  fork_with_a_context(scene_fork, &scene, "child of the library");
  check(pthread_create(&id, NULL, thread, &scene) == 0 && pthread_join(id, NULL) == 0, "the thread");
  one_driver(&scene);
  frame();
  run(scene_close(&scene));
  check(eglTerminate(scene.display), "eglTerminate");
  printf("shared-gl passed\n");
  return 0;
}
