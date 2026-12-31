/*
 * wlegl_frame_layout_matches_c (Rust GPU slice 5 Task 10, review M5): the
 * wasm32 layouts kandelo-gl asserts for its mirror of libwayland-egl's
 * private frame struct, and for the head of struct wl_egl_window it reads
 * the surface from (crates/kandelo-gl/src/egl/native/wayland.rs), checked
 * here against the headers themselves. It compiles only if they agree.
 */
#include <stddef.h>
#include "wayland-native.h"
#include "wayland-egl-include/wayland-egl-backend.h"

_Static_assert(sizeof(struct kandelo_wlegl_frame) == 24, "kandelo_wlegl_frame size");
_Static_assert(offsetof(struct kandelo_wlegl_frame, fd) == 0, "fd");
_Static_assert(offsetof(struct kandelo_wlegl_frame, handle) == 4, "handle");
_Static_assert(offsetof(struct kandelo_wlegl_frame, width) == 8, "width");
_Static_assert(offsetof(struct kandelo_wlegl_frame, height) == 12, "height");
_Static_assert(offsetof(struct kandelo_wlegl_frame, owner) == 16, "owner");
_Static_assert(offsetof(struct kandelo_wlegl_frame, bo_owner) == 20, "bo_owner");
_Static_assert(offsetof(struct wl_egl_window, surface) == 40, "wl_egl_window.surface");

int main(void) { return 0; }
