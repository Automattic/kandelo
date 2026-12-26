/* Opens libscene at run time, as an application opens a plugin that draws.
 * Nothing in this program calls EGL or GLES or is linked against either. It
 * closes the plugin while a GL context exists and then forks: the driver
 * must still be there to tell the child that it has no context.
 *
 * WHY C: a plugin's host is a C program. */
#include "scene.h"

#include <dlfcn.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

static int draw(const char *who) {
  struct scene scene;
  void *plugin = dlopen("libscene.so.1", RTLD_NOW);
  if (!plugin) {
    printf("%s: %s\n", who, dlerror());
    return 1;
  }
  const char *(*open_scene)(struct scene *) = (const char *(*)(struct scene *))dlsym(plugin, "scene_open");
  const char *(*draw_scene)(void) = (const char *(*)(void))dlsym(plugin, "scene_draw");
  const char *failed = open_scene(&scene);
  if (!failed) failed = draw_scene();
  if (!failed && dlclose(plugin)) failed = "dlclose";
  printf("%s %s\n", who, failed ? failed : "passed");
  fflush(stdout);
  return failed != NULL;
}

int main(void) {
  int status = 0;
  if (draw("plugin")) return 1;
  pid_t child = fork();
  if (child == 0) _exit(draw("plugin in a child"));
  if (child < 0 || waitpid(child, &status, 0) != child || status) {
    printf("the child ended with status 0x%x\n", status);
    return 1;
  }
  return draw("plugin again");
}
