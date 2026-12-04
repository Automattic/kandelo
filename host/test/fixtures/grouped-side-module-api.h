// The interface between grouped-side-module-main.cc and
// grouped-side-module-lib.cc (host/test/grouped-side-modules.test.ts).
// Each class with a vtable has an out-of-line key function, so its vtable
// and typeinfo have exactly one definition: Shape's and MainError's in the
// main executable, Circle's in the side module. The side module reaches
// the main executable's through its imports, as a ScummVM engine plugin
// reaches the program's.
#pragma once
#include <stdexcept>

struct Shape {
  virtual ~Shape();
  virtual int area() const = 0;
  virtual const char *label() const;
};

/** Thrown by the main executable and caught in the side module. */
struct MainError : std::runtime_error {
  explicit MainError(int code);
  ~MainError() override;
  int code;
};

extern "C" {
typedef int (*main_callback)(int);
typedef void (*main_thrower)(int);

struct SideApi {
  Shape *(*make_circle)(int radius);
  int (*area_of)(const Shape *shape);
  const char *(*label_of)(const Shape *shape);
  int (*is_circle)(const Shape *shape);
  int (*call_back)(main_callback callback, int value);
  void (*throw_from_side)(int value);
  int (*catch_from_main)(main_thrower thrower, int value);
  int (*tls_get)(void);
  void (*tls_set)(int value);
  int (*count)(void);
};

const SideApi *side_api(void);
}
