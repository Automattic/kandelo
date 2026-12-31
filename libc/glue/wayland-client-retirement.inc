/* Appended after pinned upstream client internals by the native lifetime bridge.
 * The caller proves ordinary or safe single-thread inherited provenance and
 * owns a rooted exclusive capsule before every effect. */
#include "wayland-retirement.h"
enum kandelo_wl_retire_result _kandelo_wl_proxy_destroy_pending(struct kandelo_wl_proxy_retirement *state,uint32_t opcode) {
    if(!state)return KANDELO_WL_RETIRE_ERROR;
    int prior;pthread_setcancelstate(PTHREAD_CANCEL_DISABLE,&prior);
    if(state->live){
        if(!_kandelo_wl_log_capture_begin(&state->logs)){pthread_setcancelstate(prior,NULL);return KANDELO_WL_RETIRE_PENDING;}
        struct wl_proxy *proxy=state->live;
        wl_proxy_marshal_array_flags(proxy,opcode,NULL,wl_proxy_get_version(proxy),WL_MARSHAL_FLAG_DESTROY,NULL);
        _kandelo_drm_owned_publication_begin();state->live=NULL;_kandelo_wl_log_capture_end_locked(&state->logs);
        _kandelo_drm_owned_publication_end();
    }
    enum kandelo_wl_retire_result result=_kandelo_wl_log_deliver(&state->logs)?KANDELO_WL_RETIRE_COMPLETE:KANDELO_WL_RETIRE_PENDING;
    pthread_setcancelstate(prior,NULL);return result;
}
/* Registry has no protocol destructor. Preserve ordinary upstream local
 * destruction, including its native display locking, before sealing the slot. */
enum kandelo_wl_retire_result _kandelo_wl_proxy_destroy_local_pending(struct kandelo_wl_proxy_retirement *state) {
    if(!state)return KANDELO_WL_RETIRE_ERROR;
    int prior;pthread_setcancelstate(PTHREAD_CANCEL_DISABLE,&prior);
    if(state->live){
        if(!_kandelo_wl_log_capture_begin(&state->logs)){pthread_setcancelstate(prior,NULL);return KANDELO_WL_RETIRE_PENDING;}
        wl_proxy_destroy(state->live);
        _kandelo_drm_owned_publication_begin();state->live=NULL;
        _kandelo_wl_log_capture_end_locked(&state->logs);_kandelo_drm_owned_publication_end();
    }
    enum kandelo_wl_retire_result result=_kandelo_wl_log_deliver(&state->logs)?KANDELO_WL_RETIRE_COMPLETE:KANDELO_WL_RETIRE_PENDING;
    pthread_setcancelstate(prior,NULL);return result;
}
/* Caller proves safe inherited ownership after the cold D59 query. These
 * preserve local discard semantics and never marshal into the parent's stream
 * or acquire a copied native mutex. Only shim-owned FD-free proxies reach the
 * pure local-proxy transaction; arbitrary queue/closure teardown stays outside. */
enum kandelo_wl_retire_result _kandelo_wl_proxy_discard_pending(struct kandelo_wl_proxy_retirement *state) {
    if(!state)return KANDELO_WL_RETIRE_ERROR;
    int prior;pthread_setcancelstate(PTHREAD_CANCEL_DISABLE,&prior);
    if(!_kandelo_drm_actor_prepare()){pthread_setcancelstate(prior,NULL);return KANDELO_WL_RETIRE_PENDING;}
    _kandelo_drm_owned_publication_begin();
    struct wl_proxy *proxy=state->live;
    KANDELO_WL_NATIVE_METADATA_BEGIN();
    if(proxy&&!(proxy->flags&WL_PROXY_FLAG_DESTROYED))proxy_destroy(proxy);
    KANDELO_WL_NATIVE_METADATA_END();
    state->live=NULL;_kandelo_drm_owned_publication_end();
    enum kandelo_wl_retire_result result=_kandelo_wl_log_deliver(&state->logs)?KANDELO_WL_RETIRE_COMPLETE:KANDELO_WL_RETIRE_PENDING;
    pthread_setcancelstate(prior,NULL);return result;
}
enum kandelo_wl_retire_result _kandelo_wl_queue_discard_pending(struct kandelo_wl_queue_retirement *state) {
    if(!state)return KANDELO_WL_RETIRE_ERROR;
    int prior;pthread_setcancelstate(PTHREAD_CANCEL_DISABLE,&prior);
    if(state->live){
        if(!_kandelo_wl_log_capture_begin(&state->logs)){pthread_setcancelstate(prior,NULL);return KANDELO_WL_RETIRE_PENDING;}
        struct wl_event_queue *queue=state->live;
#ifdef KANDELO_WL_RAW_ENTRY_ENABLED
        kandelo_wl_private_queue_forget(queue);
#endif
        wl_event_queue_release(queue);
        _kandelo_drm_owned_publication_begin();
        free(queue->name);free(queue);state->live=NULL;
        _kandelo_wl_log_capture_end_locked(&state->logs);_kandelo_drm_owned_publication_end();
    }
    enum kandelo_wl_retire_result result=_kandelo_wl_log_deliver(&state->logs)?KANDELO_WL_RETIRE_COMPLETE:KANDELO_WL_RETIRE_PENDING;
    pthread_setcancelstate(prior,NULL);return result;
}
enum kandelo_wl_retire_result _kandelo_wl_queue_destroy_pending(struct kandelo_wl_queue_retirement *state) {
    if(!state)return KANDELO_WL_RETIRE_ERROR;
    int prior;pthread_setcancelstate(PTHREAD_CANCEL_DISABLE,&prior);
    if(state->live){
        if(!_kandelo_wl_log_capture_begin(&state->logs)){pthread_setcancelstate(prior,NULL);return KANDELO_WL_RETIRE_PENDING;}
        wl_event_queue_destroy(state->live);
        _kandelo_drm_owned_publication_begin();state->live=NULL;_kandelo_wl_log_capture_end_locked(&state->logs);
        _kandelo_drm_owned_publication_end();
    }
    enum kandelo_wl_retire_result result=_kandelo_wl_log_deliver(&state->logs)?KANDELO_WL_RETIRE_COMPLETE:KANDELO_WL_RETIRE_PENDING;
    pthread_setcancelstate(prior,NULL);return result;
}
