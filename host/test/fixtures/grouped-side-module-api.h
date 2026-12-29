// The interface between grouped-side-module-main.cc and
// grouped-side-module-lib.cc (host/node/test/grouped-side-modules.test.ts).
// Each class with a vtable has an out-of-line key function, so its vtable
// and typeinfo have exactly one definition: Shape's, Rect's and MainError's
// in the main executable, Circle's and Box's in the side module. Box derives
// from the main executable's Rect, so typeinfo is read both ways: the side
// module casts the main executable's objects, and the main executable casts
// a side-module object to its own Rect through Box's typeinfo. The side module reaches
// the main executable's through its imports, as a ScummVM engine plugin
// reaches the program's.
#pragma once
#include <stdexcept>
#include <typeinfo>

struct Shape {
  virtual ~Shape();
  virtual int area() const = 0;
  virtual const char *label() const;
};

/** Defined in the main executable; the side module's Box derives from it. */
struct Rect : Shape {
  Rect(int width, int height);
  ~Rect() override;
  int area() const override;
  int width, height;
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
  Shape *(*make_box)(int side);
  const std::type_info *(*box_type)(void);
  /** The calling thread's thread-local object's address. */
  int *(*tls_address)(void);
  /** The calling thread's instance of the exported `side_tls_exported`. */
  int *(*exported_tls_address)(void);
};

const SideApi *side_api(void);
}
