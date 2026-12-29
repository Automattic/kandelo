// The side module of host/node/test/grouped-side-modules.test.ts. Shape's and
// MainError's vtables and typeinfo resolve against the main executable's
// exports; the module's catch handler needs its own unwinder (see the test).
#include <stdexcept>
#include <typeinfo>
#include "grouped-side-module-api.h"

namespace {
struct Circle : Shape {
  explicit Circle(int radius) : radius(radius) {}
  ~Circle() override;
  int area() const override { return 3 * radius * radius; }
  const char *label() const override { return "circle"; }
  int radius;
};
Circle::~Circle() = default;

struct Box : Rect {
  explicit Box(int side) : Rect(side, side) {}
  ~Box() override;
  const char *label() const override { return "box"; }
};
Box::~Box() = default;

thread_local int tls_value = 7;
}  // namespace

// An exported thread-local object: dlsym of it names the calling thread's
// instance (glibc's behavior), which the fork child case checks.
extern "C" thread_local int side_tls_exported = 9;

namespace {
int counter;

Shape *make_circle(int radius) { return new Circle(radius); }
int area_of(const Shape *shape) { return shape->area(); }
const char *label_of(const Shape *shape) { return shape->label(); }
int is_circle(const Shape *shape) { return dynamic_cast<const Circle *>(shape) != nullptr; }
int call_back(main_callback callback, int value) { return callback(value) + 1; }
void throw_from_side(int value) {
  throw std::out_of_range(value == 5 ? "side-five" : "side-other");
}
int catch_from_main(main_thrower thrower, int value) {
  try {
    thrower(value);
  } catch (const MainError &error) {
    return error.code;
  }
  return -1;
}
int tls_get() { return tls_value; }
void tls_set(int value) { tls_value = value; }
int count() { return ++counter; }
Shape *make_box(int side) { return new Box(side); }
const std::type_info *box_type() { return &typeid(Box); }
int *tls_address() { return &tls_value; }
int *exported_tls_address() { return &side_tls_exported; }

const SideApi api = {
  make_circle, area_of, label_of, is_circle, call_back, throw_from_side,
  catch_from_main, tls_get, tls_set, count, make_box, box_type, tls_address,
  exported_tls_address,
};
}  // namespace

extern "C" const SideApi *side_api(void) { return &api; }
