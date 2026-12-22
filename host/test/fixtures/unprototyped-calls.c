/* Calls through function pointers without a prototype.
 *
 * WHY C: the interface under test is what a C program's calls compile to.
 *
 * Each case prints what its callee saw, so a wrong or missing argument
 * shows up in the output as well as a trap. */
#include <pthread.h>
#include <setjmp.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

typedef int Function ();
typedef void VFunction ();
typedef double DFunction ();
struct big { int a, b, c, d; };
typedef struct big BFunction ();

static void none (void) { puts ("none"); }
static int none_int (void) { puts ("none_int"); return 41; }
static void one (void *p) { printf ("one %s\n", (char *) p); }
static int one_int (void *p) { printf ("one_int %s\n", (char *) p); return 7; }
static long long ret_i64 (void) { puts ("ret_i64"); return 1LL << 40; }
static float ret_f32 (void) { puts ("ret_f32"); return 1.5f; }
static double ret_f64 (void) { puts ("ret_f64"); return 2.5; }
static void two (int a, double b) { printf ("two %d %g\n", a, b); }
static void wide (long long a) { printf ("wide %lld\n", a); }
static double dbl (int a) { printf ("dbl %d\n", a); return a / 2.0; }
static void by_value (struct big s) { printf ("by_value %d %d\n", s.a, s.d); }
static struct big make (void) { struct big s = { 1, 2, 3, 4 }; puts ("make"); return s; }
static int knr (a, b) int a; char *b; { printf ("knr %d %s\n", a, b); return a; }
static jmp_buf env;
static void jump (void) { puts ("jump"); longjmp (env, 3); }
static void fork_none (void)
{
  pid_t pid = fork ();
  if (pid == 0) { puts ("child"); fflush (stdout); _exit (9); }
  int status = 0;
  waitpid (pid, &status, 0);
  printf ("parent %d\n", WEXITSTATUS (status));
}

static int evaluated;
static int bump (void) { return ++evaluated; }

/* Volatile, so the optimizer cannot see which function a pointer holds. */
#define CALL(type, fn) (*(type *volatile *) &(type *volatile) { (type *) (fn) })

static int accepted (void)
{
  char *s = "arg";
  struct big b = { 5, 6, 7, 8 };
  /* The callee's own signature, and one or more arguments too many. */
  (*CALL (Function, one_int)) (s);
  (*CALL (Function, none_int)) (s);
  (*CALL (Function, knr)) (3, s, 4, 5);
  /* An ignored result may have any type, or none. */
  (*CALL (Function, one)) (s);
  (*CALL (Function, none)) (s);
  (*CALL (VFunction, one_int)) (s);
  (*CALL (VFunction, none_int)) (s, s, s);
  (*CALL (Function, ret_i64)) (s);
  (*CALL (Function, ret_f32)) (s);
  (*CALL (Function, ret_f64)) (s);
  (*CALL (VFunction, ret_f64)) ();
  /* The kept arguments arrive unchanged. */
  (*CALL (Function, two)) (1, 2.5, 3, 4LL);
  (*CALL (Function, wide)) (1LL << 40, s);
  (*CALL (Function, by_value)) (b, s);
  /* A used result of the type the call expects. */
  printf ("result %d\n", (*CALL (Function, none_int)) (s));
  printf ("result %g\n", (*CALL (DFunction, dbl)) (9, s));
  struct big m = (*CALL (BFunction, make)) (s);
  printf ("result %d %d\n", m.a, m.d);
  /* Dropped arguments are still evaluated, once. */
  (*CALL (Function, none)) (bump (), bump ());
  printf ("evaluated %d\n", evaluated);
  /* longjmp out of a call that dropped an argument. */
  int r = setjmp (env);
  if (r == 0) (*CALL (Function, jump)) (s);
  printf ("longjmp %d\n", r);
  return 0;
}

/* The same calls on a thread, which has a function table of its own. */
static void *thread (void *s)
{
  (*CALL (Function, none_int)) (s);
  (*CALL (Function, one_int)) (s);
  return 0;
}

/* Calls made inside a shared library, to its own functions and to ours. Only
 * built when asked for: a program that can load code is instrumented for
 * fork differently, and the other cases should not be. */
#ifdef LIBRARY
#include <dlfcn.h>
static int library (char *s)
{
  void *lib = dlopen ("/usr/lib/unprototyped.so", RTLD_NOW);
  if (!lib) { printf ("dlopen: %s\n", dlerror ()); return 1; }
  void (*call) (void (*) (void), char *) = (void (*) (void (*) (void), char *)) dlsym (lib, "call");
  call ((void (*) (void)) none_int, s);
  call ((void (*) (void)) one_int, s);
  call ((void (*) (void)) dlsym (lib, "lib_none"), s);
  (*CALL (Function, dlsym (lib, "lib_none"))) (s);
  return 0;
}
#endif

int main (int argc, char **argv)
{
  char *mode = argc > 1 ? argv[1] : "", *s = "arg";
  setvbuf (stdout, 0, _IOLBF, 0);
  if (!strcmp (mode, "accepted")) return accepted ();
  if (!strcmp (mode, "fork")) { (*CALL (Function, fork_none)) (s); puts ("back"); return 0; }
  if (!strcmp (mode, "thread"))
    {
      pthread_t t;
      pthread_create (&t, 0, thread, s);
      return pthread_join (t, 0);
    }
#ifdef LIBRARY
  if (!strcmp (mode, "library")) return library (s);
#endif
  puts ("before");
  if (!strcmp (mode, "too-few")) (*CALL (Function, one)) ();
  if (!strcmp (mode, "wrong-type")) (*CALL (Function, wide)) (1);
  if (!strcmp (mode, "wrong-second")) (*CALL (Function, two)) (1, 2);
  if (!strcmp (mode, "void-result")) printf ("%d\n", (*CALL (Function, none)) (s));
  if (!strcmp (mode, "null")) (*CALL (Function, 0)) (s);
  if (!strcmp (mode, "bad-address")) (*CALL (Function, 0x7ffffff0)) (s);
  if (!strcmp (mode, "prototyped")) ((void (*) (void *)) CALL (Function, none)) (s);
  puts ("after");
  return 0;
}
