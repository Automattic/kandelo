#ifndef KANDELO_WAYLAND_NATIVE_H
#define KANDELO_WAYLAND_NATIVE_H
#include <stdint.h>
#ifndef KANDELO_WAYLAND_OPTIONAL
#define KANDELO_WAYLAND_OPTIONAL
#endif
/* Private same-module capabilities. Never exported on the guest/kernel wire. */
/* Cold work only: called by EGL after dropping context metadata. A return of
 * one requests another pass for work reserved to a different live actor. */
KANDELO_WAYLAND_OPTIONAL int _kandelo_wlegl_drain_deferred(void);
KANDELO_WAYLAND_OPTIONAL int _kandelo_wl_log_drain_deferred(void);
KANDELO_WAYLAND_OPTIONAL int _kandelo_wl_display_metadata(const void *, uint64_t *);
KANDELO_WAYLAND_OPTIONAL void *_kandelo_wl_display_acquire(const void *, uint64_t);
KANDELO_WAYLAND_OPTIONAL int _kandelo_wl_display_alive(void *);
KANDELO_WAYLAND_OPTIONAL void _kandelo_wl_display_release(void *);
KANDELO_WAYLAND_OPTIONAL void _kandelo_wl_display_release_inherited(void *);
KANDELO_WAYLAND_OPTIONAL void *_kandelo_wl_surface_acquire(const void *, const void **, uint64_t *);
KANDELO_WAYLAND_OPTIONAL int _kandelo_wl_surface_alive(void *);
KANDELO_WAYLAND_OPTIONAL int _kandelo_wl_surface_present(void *, void *, int, int);
KANDELO_WAYLAND_OPTIONAL void _kandelo_wl_surface_release(void *);
KANDELO_WAYLAND_OPTIONAL void _kandelo_wl_surface_release_inherited(void *);
KANDELO_WAYLAND_OPTIONAL void _kandelo_wl_proxy_discard_inherited(void *,void *);
KANDELO_WAYLAND_OPTIONAL void _kandelo_wl_queue_discard_inherited(void *,void *);
struct kandelo_drm_owner;
struct kandelo_wlegl_frame {int fd; uint32_t handle, width, height; struct kandelo_drm_owner *owner,*bo_owner;};
KANDELO_WAYLAND_OPTIONAL int _kandelo_wlegl_acquire(const void *, const void *, uint64_t, void **, struct kandelo_wlegl_frame *);
KANDELO_WAYLAND_OPTIONAL int _kandelo_wlegl_prepare(void *, struct kandelo_wlegl_frame *);
/* Reserves a distinct normalized front; caller must finish on every path. */
KANDELO_WAYLAND_OPTIONAL int _kandelo_wlegl_prepare_present(void *, struct kandelo_wlegl_frame *);
KANDELO_WAYLAND_OPTIONAL int _kandelo_wlegl_finish(void *, int);
KANDELO_WAYLAND_OPTIONAL void _kandelo_wlegl_release(void *);
KANDELO_WAYLAND_OPTIONAL void _kandelo_wlegl_release_inherited(void *);
#endif
