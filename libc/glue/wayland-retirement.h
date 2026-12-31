#ifndef KANDELO_WAYLAND_RETIREMENT_H
#define KANDELO_WAYLAND_RETIREMENT_H
#include "drm_owned.h"
#include <stdarg.h>
/* Private C continuations, never guest/kernel wire layout. Parent records
 * root these capsules before effects and hold an independent exclusive actor. */
enum kandelo_wl_retire_result {
    KANDELO_WL_RETIRE_ERROR=-1,
    KANDELO_WL_RETIRE_PENDING=0,
    KANDELO_WL_RETIRE_COMPLETE=1,
    KANDELO_WL_RETIRE_BOUNDARY_TRANSFERRED=2
};
struct kandelo_wl_log_message;
struct kandelo_wl_log_scope {
    struct kandelo_wl_log_message *messages,*tail;
    struct kandelo_wl_log_scope *previous;
    struct kandelo_drm_actor_claim capture_claim,origin_claim;
    int capturing;
};
typedef struct kandelo_wl_log_scope *(*kandelo_wl_log_resolver)(void);
int _kandelo_wl_log_set_resolver(kandelo_wl_log_resolver);
void _kandelo_wl_logv(const char *,va_list);
int _kandelo_wl_log_capture_begin(struct kandelo_wl_log_scope *);
void _kandelo_wl_log_capture_end_locked(struct kandelo_wl_log_scope *);
void _kandelo_wl_log_capture_end(struct kandelo_wl_log_scope *);
int _kandelo_wl_log_capture_abandon_locked(struct kandelo_wl_log_scope *);
struct kandelo_wl_log_scope *_kandelo_wl_log_capture_suspend(void);
void _kandelo_wl_log_capture_resume(struct kandelo_wl_log_scope *);
struct kandelo_wl_log_scope *_kandelo_wl_log_capture_current(void);
/* Intrusive cold registration of an audited hidden platform queue. Connection
 * is borrowed from the retained surface hold: withdraw before dropping that
 * lifetime, before queue free/reuse, and before whole-owner boundary transfer. */
struct kandelo_wl_private_queue_token {
    struct kandelo_wl_private_queue_token *next;
    void *queue,*display,*connection,*owner;
    struct kandelo_drm_actor_claim *owner_claim;
    struct kandelo_wl_log_scope *owner_logs;
    uint64_t identity,process_epoch,native_epoch;
    unsigned active;
};
int _kandelo_wl_private_queue_register(struct kandelo_wl_private_queue_token *,void *,void *,void *,struct kandelo_drm_actor_claim *,struct kandelo_wl_log_scope *);
void _kandelo_wl_private_queue_withdraw_locked(struct kandelo_wl_private_queue_token *);
void _kandelo_wl_private_queue_withdraw(struct kandelo_wl_private_queue_token *);
int _kandelo_wl_log_defer(struct kandelo_wl_log_scope *);
int _kandelo_wl_log_drain_deferred(void);
int _kandelo_wl_log_deliver(struct kandelo_wl_log_scope *);
/* live is one exact caller hold. retired owns any withdrawn continuation until
 * COMPLETE, or until the approved inherited owner explicitly accepts transfer.
 * No caller may infer completion from a raw void native release returning. */
struct kandelo_wl_display_retirement { void *live,*retired; };
struct kandelo_wl_surface_retirement { void *live,*retired; };
struct kandelo_wlegl_retirement { void *live,*retired; };
struct kandelo_wl_proxy_retirement {
    void *live;
    struct kandelo_wl_log_scope logs;
};
struct kandelo_wl_queue_retirement {
    void *live;
    struct kandelo_wl_log_scope logs;
};
int _kandelo_wl_surface_acquire_pending(const void *,const void **,uint64_t *,void **);
int _kandelo_wl_display_boundary_required(void *);
int _kandelo_wl_surface_boundary_required(void *);
int _kandelo_wl_display_transfer_boundary(void *);
int _kandelo_wl_surface_transfer_boundary(void *);
enum kandelo_wl_retire_result _kandelo_wl_display_release_pending(struct kandelo_wl_display_retirement *);
enum kandelo_wl_retire_result _kandelo_wl_surface_release_pending(struct kandelo_wl_surface_retirement *);
enum kandelo_wl_retire_result _kandelo_wlegl_release_pending(struct kandelo_wlegl_retirement *);
enum kandelo_wl_retire_result _kandelo_wl_proxy_destroy_pending(struct kandelo_wl_proxy_retirement *,uint32_t);
enum kandelo_wl_retire_result _kandelo_wl_proxy_destroy_local_pending(struct kandelo_wl_proxy_retirement *);
enum kandelo_wl_retire_result _kandelo_wl_proxy_discard_pending(struct kandelo_wl_proxy_retirement *);
enum kandelo_wl_retire_result _kandelo_wl_queue_discard_pending(struct kandelo_wl_queue_retirement *);
enum kandelo_wl_retire_result _kandelo_wl_queue_destroy_pending(struct kandelo_wl_queue_retirement *);
#endif
