/* Calls through prototyped pointers to functions that take fewer arguments,
 * the way GLib calls `(GFunc) g_free`.
 *
 * WHY C: the interface under test is what a C program's calls compile to. */
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

typedef void (*GFunc) (void *data, void *user_data);
typedef int (*Compare) (const void *a, const void *b, void *user_data);
typedef void (*Destroy) (void *data);

static void none (void) { puts ("none"); }
static void one (void *p) { printf ("one %s\n", (char *) p); }
static void two (void *p, void *q) { printf ("two %s %s\n", (char *) p, (char *) q); }
static int one_int (void *p) { printf ("one_int %s\n", (char *) p); return 7; }
static int compare (const void *a, const void *b) { return strcmp (a, b); }
static void wide (double v) { printf ("wide %f\n", v); }
static void fork_one (void *p)
{
  pid_t pid = fork ();
  if (pid == 0) { printf ("child %s\n", (char *) p); fflush (stdout); _exit (9); }
  int status = 0;
  waitpid (pid, &status, 0);
  printf ("parent %d\n", WEXITSTATUS (status));
}

/* Volatile, so the optimizer cannot see which function a pointer holds. */
static void each (GFunc volatile f, void *data, void *user) { f (data, user); }

int main (int argc, char **argv)
{
  char *mode = argc > 1 ? argv[1] : "";
  setvbuf (stdout, 0, _IOLBF, 0);
  if (!strcmp (mode, "accepted"))
    {
      each ((GFunc) none, "a", "b");
      each ((GFunc) one, "a", "b");
      each (two, "a", "b");
      each ((GFunc) one_int, "a", "b");
      Destroy volatile destroy = (Destroy) one_int;
      destroy ("a");
      Compare volatile order = (Compare) compare;
      printf ("compare %d\n", order ("a", "a", "b"));
      return 0;
    }
  if (!strcmp (mode, "fork")) { each ((GFunc) fork_one, "a", "b"); puts ("back"); return 0; }
  puts ("before");
  if (!strcmp (mode, "extra")) each ((GFunc) one, "a", "b");
  if (!strcmp (mode, "too-few")) { Destroy volatile f = (Destroy) two; f ("a"); }
  if (!strcmp (mode, "wrong-type")) each ((GFunc) wide, "a", "b");
  if (!strcmp (mode, "void-result"))
    {
      Compare volatile f = (Compare) none;
      printf ("%d\n", f ("a", "b", "c"));
    }
  puts ("after");
  return 0;
}
