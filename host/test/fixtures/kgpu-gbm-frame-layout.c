/*
 * gbm_frame_layout_matches_c (Rust GPU slice 5 Task 9, review M5): the
 * wasm32 layouts kandelo-gl asserts for its mirrors of libgbm's private
 * window structs (crates/kandelo-gl/src/egl/native/gbm.rs), checked here
 * against the header itself. It compiles only if they agree.
 */
#include <stddef.h>
#include "gbm_window.h"

_Static_assert(sizeof(struct kandelo_gbm_frame) == 32, "kandelo_gbm_frame size");
_Static_assert(offsetof(struct kandelo_gbm_frame, fd) == 0, "fd");
_Static_assert(offsetof(struct kandelo_gbm_frame, handle) == 4, "handle");
_Static_assert(offsetof(struct kandelo_gbm_frame, width) == 8, "width");
_Static_assert(offsetof(struct kandelo_gbm_frame, height) == 12, "height");
_Static_assert(offsetof(struct kandelo_gbm_frame, format) == 16, "format");
_Static_assert(offsetof(struct kandelo_gbm_frame, pitch) == 20, "pitch");
_Static_assert(offsetof(struct kandelo_gbm_frame, owner) == 24, "owner");
_Static_assert(offsetof(struct kandelo_gbm_frame, bo_owner) == 28, "bo_owner");
_Static_assert(sizeof(struct kandelo_gbm_window_retirement) == 8, "retirement size");
_Static_assert(offsetof(struct kandelo_gbm_window_retirement, live) == 0, "live");
_Static_assert(offsetof(struct kandelo_gbm_window_retirement, retired) == 4, "retired");

int main(void) { return 0; }
