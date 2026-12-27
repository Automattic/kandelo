/* Calls that pass a callback more arguments than it takes, through pointers
 * whose type has a prototype, the way GLib makes them. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef void (*Func) (void *data, void *user_data);
typedef void (*DestroyNotify) (void *data);
typedef int (*CompareDataFunc) (const void *a, const void *b, void *user_data);
typedef int (*CompareFunc) (const void *a, const void *b);
typedef void (*ClassInit) (void *klass, void *class_data);
typedef double (*Scale) (int a, double b, long long c);

static void destroy (void *data) { printf ("destroy %s\n", (char *) data); }
static void both (void *data, void *user) { printf ("both %s %s\n", (char *) data, (char *) user); }
static int compare (const void *a, const void *b) { return strcmp (a, b); }
static int class_init (void) { puts ("class_init"); return 3; }
static double scale (int a, double b) { return a * b; }
static void takes_number (double n) { printf ("%g\n", n); }

/* Volatile, so the optimizer cannot see which function a pointer holds. */
static void each (char **items, int n, Func func, void *user)
{
  Func volatile call = func;
  for (int i = 0; i < n; i++) call (items[i], user);
}

int main (int argc, char **argv)
{
  char *items[] = { "a", "b" };
  setvbuf (stdout, 0, _IOLBF, 0);
  each (items, 2, both, "user");
  each (items, 2, (Func) (DestroyNotify) destroy, "user");
  CompareDataFunc volatile cmp = (CompareDataFunc) (CompareFunc) compare;
  printf ("compare %d\n", cmp ("a", "a", argv));
  ClassInit volatile init = (ClassInit) class_init;
  init (items, argv);
  Scale volatile s = (Scale) scale;
  printf ("scale %g\n", s (3, 1.5, 7));
  if (argc > 1)
    {
      Func volatile wrong = (Func) takes_number;
      wrong (items, argv); /* another type of argument still traps */
    }
  return 0;
}
