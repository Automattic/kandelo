/* Included only after the pinned upstream wayland-client.c. Public connection
 * entry points are renamed in that TU; all protocol/transport code stays
 * upstream. Private proxy access here retains actual native storage, rather
 * than trying to identify an arbitrary native pointer by dereferencing it. */
#undef wl_display_connect
#undef wl_display_connect_to_fd
#undef wl_display_disconnect
#include "wayland-native.h"
#include "drm_owned.h"
#include "wayland-retirement.h"
#include <limits.h>
#ifndef KANDELO_WL_NATIVE_METADATA_BEGIN
#define KANDELO_WL_NATIVE_METADATA_BEGIN() ((void)0)
#define KANDELO_WL_NATIVE_METADATA_END() ((void)0)
#endif

struct kandelo_wl_connection {
    struct wl_display *display;
    uint64_t identity,process_epoch,native_fork_epoch;
    unsigned boundary_reported;
    unsigned users;
    int alive;
    struct kandelo_wl_connection *next,*release_next;
    struct kandelo_drm_actor_claim release_claim;
    struct kandelo_wl_log_scope logs;
    struct kandelo_wl_boundary_hold boundary;
    uint64_t release_visit;
    int release_queued;
};
struct kandelo_wl_surface {
    struct kandelo_wl_connection *connection;
    struct wl_proxy *proxy;
    struct kandelo_wl_display_retirement display_retirement;
    struct kandelo_wl_surface_retirement self_retirement;
    struct kandelo_drm_actor_claim release_claim,construction_claim;
    int constructing;
    struct kandelo_wl_boundary_hold boundary;
    struct kandelo_wl_surface *release_next;
    uint64_t release_visit;
    int release_queued;
};
static struct kandelo_drm_mutex kandelo_wl_mutex=KANDELO_DRM_MUTEX_INITIALIZER;
static struct kandelo_wl_connection *kandelo_wl_connections;
static uint64_t kandelo_wl_serial;
static struct kandelo_wl_connection *kandelo_wl_connection_releases;
static struct kandelo_wl_surface *kandelo_wl_surface_releases;
static void kandelo_wl_drain_releases(void);
static void kandelo_wl_abandon_constructor(void *);
static struct kandelo_wl_connection *kandelo_wl_find(const void *native) {
    for(struct kandelo_wl_connection *p=kandelo_wl_connections;p;p=p->next)
        if(p->display==native)return p;
    return NULL;
}
#include "wayland-fork-boundary.inc"

static struct wl_display *kandelo_wl_register(struct wl_display *display) {
    if(!display)return NULL;
    struct kandelo_wl_connection *record=calloc(1,sizeof *record);
    _kandelo_drm_mutex_lock(&kandelo_wl_mutex);
    if(!record || kandelo_wl_serial==UINT64_MAX) {
        _kandelo_drm_mutex_unlock(&kandelo_wl_mutex);free(record);
        _kandelo_upstream_display_disconnect(display);errno=ENOMEM;return NULL;
    }
    *record=(struct kandelo_wl_connection){.display=display,.identity=++kandelo_wl_serial,.process_epoch=_kandelo_drm_process_generation(),
        .alive=1,.native_fork_epoch=_kandelo_drm_native_fork_epoch(),.next=kandelo_wl_connections};
    _kandelo_drm_owned_publication_begin();
    record->boundary.owner=record;
    kandelo_wl_connections=record;
    _kandelo_drm_owned_publication_end();
    _kandelo_drm_mutex_unlock(&kandelo_wl_mutex);return display;
}
WL_EXPORT struct wl_display *wl_display_connect(const char *name) {
    int prior;pthread_setcancelstate(PTHREAD_CANCEL_DISABLE,&prior);
    if(!_kandelo_drm_actor_prepare()){pthread_setcancelstate(prior,NULL);return NULL;}
#ifdef KANDELO_WL_RAW_ENTRY_ENABLED
    struct kandelo_wl_raw_entry entry;
    kandelo_wl_raw_entry_begin(&entry,NULL);
    struct wl_display *display=NULL;
    pthread_cleanup_push(kandelo_wl_raw_entry_abandon,&entry);
    kandelo_wl_drain_releases();
    display=kandelo_wl_register(_kandelo_upstream_display_connect(name));
    if(!kandelo_wl_raw_entry_end(&entry,display,KANDELO_RAW_DISPLAY))display=NULL;
    pthread_cleanup_pop(0);
#else
    kandelo_wl_drain_releases();
    struct wl_display *display=kandelo_wl_register(_kandelo_upstream_display_connect(name));
#endif
    pthread_cleanup_push(kandelo_wl_abandon_constructor,display);
    pthread_setcancelstate(prior,NULL);pthread_cleanup_pop(0);return display;
}
WL_EXPORT struct wl_display *wl_display_connect_to_fd(int fd) {
    int prior;pthread_setcancelstate(PTHREAD_CANCEL_DISABLE,&prior);
    if(!_kandelo_drm_actor_prepare()){
        int error=errno;close(fd);pthread_setcancelstate(prior,NULL);errno=error;return NULL;
    }
#ifdef KANDELO_WL_RAW_ENTRY_ENABLED
    struct kandelo_wl_raw_entry entry;
    kandelo_wl_raw_entry_begin(&entry,NULL);
    struct wl_display *display=NULL;
    pthread_cleanup_push(kandelo_wl_raw_entry_abandon,&entry);
    kandelo_wl_drain_releases();
    display=kandelo_wl_register(_kandelo_upstream_display_connect_to_fd(fd));
    if(!kandelo_wl_raw_entry_end(&entry,display,KANDELO_RAW_DISPLAY))display=NULL;
    pthread_cleanup_pop(0);
#else
    kandelo_wl_drain_releases();
    struct wl_display *display=kandelo_wl_register(_kandelo_upstream_display_connect_to_fd(fd));
#endif
    pthread_cleanup_push(kandelo_wl_abandon_constructor,display);
    pthread_setcancelstate(prior,NULL);pthread_cleanup_pop(0);return display;
}
/* Returns actual cleanup custody after unlinking, with no lock held while
 * upstream releases queues/proxies/connection storage. */
static struct kandelo_wl_connection *kandelo_wl_collect(struct kandelo_wl_connection *record) {
    if(record->alive || record->users)return NULL;
    struct kandelo_wl_connection **p=&kandelo_wl_connections;
    while(*p && *p!=record)p=&(*p)->next;
    if(*p)*p=record->next;
    return record;
}
static void kandelo_wl_queue_connection_locked(struct kandelo_wl_connection *record) {
    if(record->release_queued)abort();
    record->release_queued=1;record->release_next=kandelo_wl_connection_releases;
    kandelo_wl_connection_releases=record;
}
static void kandelo_wl_abandon_constructor(void *opaque) {
    if(!opaque)return;
    int ignored;pthread_setcancelstate(PTHREAD_CANCEL_DISABLE,&ignored);
    _kandelo_drm_mutex_lock(&kandelo_wl_mutex);
    struct kandelo_wl_connection *record=kandelo_wl_find(opaque);
    if(record&&record->alive){
        _kandelo_drm_owned_publication_begin();record->alive=0;
        struct kandelo_wl_connection *retired=kandelo_wl_collect(record);
        if(retired)kandelo_wl_queue_connection_locked(retired);
        _kandelo_drm_owned_publication_end();
    }
    _kandelo_drm_mutex_unlock(&kandelo_wl_mutex);
}
static void kandelo_wl_unlink_connection_locked(struct kandelo_wl_connection *record) {
    if(!record->release_queued)return;
    struct kandelo_wl_connection **link=&kandelo_wl_connection_releases;
    while(*link&&*link!=record)link=&(*link)->release_next;
    if(!*link)abort();*link=record->release_next;record->release_queued=0;
}
static enum kandelo_wl_retire_result kandelo_wl_finish_connection(
    struct kandelo_wl_connection *record,struct kandelo_wl_display_retirement *receiver) {
    if(record->display&&_kandelo_wl_display_boundary_required(record)){
        if(!_kandelo_wl_display_transfer_boundary(record))abort();
        _kandelo_drm_owned_publication_begin();
        kandelo_wl_unlink_connection_locked(record);
        if(receiver){if(receiver->retired!=record)abort();receiver->retired=NULL;}
        _kandelo_drm_actor_release_locked(&record->release_claim);
        _kandelo_drm_owned_publication_end();return KANDELO_WL_RETIRE_BOUNDARY_TRANSFERRED;
    }
    if(record->display){
        if(!_kandelo_wl_log_capture_begin(&record->logs))goto pending;
        /* WHY: upstream owns protocol/FD/queue semantics. Only its ordinary
         * logging callbacks are deferred, so cancellation-disabled native
         * teardown can finish/unlock before an arbitrary handler ends us. */
        _kandelo_upstream_display_disconnect(record->display);
        _kandelo_drm_owned_publication_begin();record->display=NULL;
        _kandelo_wl_log_capture_end_locked(&record->logs);_kandelo_drm_owned_publication_end();
    }
    if(!_kandelo_wl_log_deliver(&record->logs))goto pending;
    _kandelo_drm_owned_publication_begin();
    if(receiver){if(receiver->retired!=record)abort();receiver->retired=NULL;}
    kandelo_wl_unlink_connection_locked(record);
    _kandelo_drm_actor_release_locked(&record->release_claim);free(record);
    _kandelo_drm_owned_publication_end();return KANDELO_WL_RETIRE_COMPLETE;
pending:
    _kandelo_drm_owned_publication_begin();_kandelo_drm_actor_release_locked(&record->release_claim);
    _kandelo_drm_owned_publication_end();return KANDELO_WL_RETIRE_PENDING;
}
WL_EXPORT void wl_display_disconnect(struct wl_display *display) {
    int prior;pthread_setcancelstate(PTHREAD_CANCEL_DISABLE,&prior);
    int prepared=_kandelo_drm_actor_prepare(),report=0,transferred=0,shutdown_needed=0;
    _kandelo_drm_mutex_lock(&kandelo_wl_mutex);
    struct kandelo_wl_connection *record=kandelo_wl_find(display);
    if(record&&record->alive){
        transferred=kandelo_wl_transfer_connection_boundary_locked(record,&report);
        if(!transferred){
            _kandelo_drm_owned_publication_begin();record->alive=0;
            /* WHY: shutdown changes the shared socket OFD. A single-thread
             * child can retire its stable local native graph, but must not
             * shut down the parent transport while its copied holds drain. */
            shutdown_needed=record->users!=0&&record->process_epoch==_kandelo_drm_process_generation();
            struct kandelo_wl_connection *retired=kandelo_wl_collect(record);
            if(retired)kandelo_wl_queue_connection_locked(retired);
            _kandelo_drm_owned_publication_end();
            if(shutdown_needed)shutdown(display->fd,SHUT_RDWR);
        }
    }
    _kandelo_drm_mutex_unlock(&kandelo_wl_mutex);
    if(transferred)kandelo_wl_boundary_diagnose(report);
    else if(prepared)kandelo_wl_drain_releases();
#ifdef KANDELO_WL_RAW_ENTRY_ENABLED
    /* Incoming public withdrawal is durable before draining unrelated custom
     * diagnostics, whose handler may end this thread. */
    (void)kandelo_wl_raw_drain();
#endif
    pthread_setcancelstate(prior,NULL);
}
int _kandelo_wl_display_metadata(const void *native,uint64_t *identity) {
    _kandelo_drm_mutex_lock(&kandelo_wl_mutex);
    struct kandelo_wl_connection *record=kandelo_wl_find(native);
    int inherited=record&&record->process_epoch!=_kandelo_drm_process_generation();
    int boundary=inherited&&kandelo_wl_boundary_required_locked(record);
    int report=boundary&&kandelo_wl_boundary_mark_locked(record);
    int found=record&&record->alive&&!inherited;
    if(found)*identity=record->identity;
    _kandelo_drm_mutex_unlock(&kandelo_wl_mutex);
    if(boundary)kandelo_wl_boundary_diagnose(report);else if(inherited)errno=ECHILD;
    return found;
}
void *_kandelo_wl_display_acquire(const void *native,uint64_t identity) {
    _kandelo_drm_mutex_lock(&kandelo_wl_mutex);
    struct kandelo_wl_connection *record=kandelo_wl_find(native);
    int inherited=record&&record->process_epoch!=_kandelo_drm_process_generation();
    int boundary=inherited&&kandelo_wl_boundary_required_locked(record);
    int report=boundary&&kandelo_wl_boundary_mark_locked(record);
    _kandelo_drm_owned_publication_begin();
    if(!record||!record->alive||inherited||record->identity!=identity||record->users==UINT_MAX)record=NULL;
    else record->users++;
    _kandelo_drm_owned_publication_end();
    _kandelo_drm_mutex_unlock(&kandelo_wl_mutex);
    if(boundary)kandelo_wl_boundary_diagnose(report);else if(inherited)errno=ECHILD;
    return record;
}
int _kandelo_wl_display_alive(void *lease) {
    struct kandelo_wl_connection *record=lease;
    _kandelo_drm_mutex_lock(&kandelo_wl_mutex);
    int inherited=record&&record->process_epoch!=_kandelo_drm_process_generation();
    int boundary=inherited&&kandelo_wl_boundary_required_locked(record);
    int report=boundary&&kandelo_wl_boundary_mark_locked(record);
    int alive=record&&record->alive&&!inherited;
    _kandelo_drm_mutex_unlock(&kandelo_wl_mutex);
    if(boundary)kandelo_wl_boundary_diagnose(report);else if(inherited)errno=ECHILD;
    return alive;
}
enum kandelo_wl_retire_result _kandelo_wl_display_release_pending(struct kandelo_wl_display_retirement *state) {
    if(!state)return KANDELO_WL_RETIRE_ERROR;
    int prior;pthread_setcancelstate(PTHREAD_CANCEL_DISABLE,&prior);
    if(!_kandelo_drm_actor_prepare()){pthread_setcancelstate(prior,NULL);return KANDELO_WL_RETIRE_PENDING;}
    struct kandelo_wl_connection *record=state->live?state->live:state->retired;
    if(!record){pthread_setcancelstate(prior,NULL);return KANDELO_WL_RETIRE_COMPLETE;}
    if(record->display&&_kandelo_wl_display_boundary_required(record)){
        if(!_kandelo_wl_display_transfer_boundary(record))abort();
        _kandelo_drm_owned_publication_begin();
        state->live=state->retired=NULL;
        _kandelo_drm_owned_publication_end();pthread_setcancelstate(prior,NULL);
        return KANDELO_WL_RETIRE_BOUNDARY_TRANSFERRED;
    }
    _kandelo_drm_mutex_lock(&kandelo_wl_mutex);_kandelo_drm_owned_publication_begin();
    if(state->live){
        if(state->retired||!record->users)abort();
        --record->users;state->live=NULL;
        if(kandelo_wl_collect(record))state->retired=record;
    }
    record=state->retired;
    int entered=record&&_kandelo_drm_actor_try_claim_locked(&record->release_claim);
    _kandelo_drm_owned_publication_end();_kandelo_drm_mutex_unlock(&kandelo_wl_mutex);
    enum kandelo_wl_retire_result result=!record?KANDELO_WL_RETIRE_COMPLETE:
        entered?kandelo_wl_finish_connection(record,state):KANDELO_WL_RETIRE_PENDING;
    pthread_setcancelstate(prior,NULL);return result;
}
void _kandelo_wl_display_release(void *lease) {
    struct kandelo_wl_connection *record=lease;if(!record)return;
    int prior;pthread_setcancelstate(PTHREAD_CANCEL_DISABLE,&prior);
    int prepared=_kandelo_drm_actor_prepare(),report=0;
    _kandelo_drm_mutex_lock(&kandelo_wl_mutex);
    int transferred=kandelo_wl_transfer_connection_boundary_locked(record,&report);
    if(!transferred){
        _kandelo_drm_owned_publication_begin();
        if(!record->users)abort();--record->users;
        struct kandelo_wl_connection *retired=kandelo_wl_collect(record);
        if(retired)kandelo_wl_queue_connection_locked(retired);
        _kandelo_drm_owned_publication_end();
    }
    _kandelo_drm_mutex_unlock(&kandelo_wl_mutex);
    if(transferred)kandelo_wl_boundary_diagnose(report);
    else if(prepared)kandelo_wl_drain_releases();
    pthread_setcancelstate(prior,NULL);
}
struct kandelo_wl_lookup {const void *native;struct wl_proxy *found;};
static enum wl_iterator_result kandelo_wl_find_surface(void *element,void *data,uint32_t flags) {
    struct kandelo_wl_lookup *lookup=data;
    if(!(flags & WL_MAP_ENTRY_ZOMBIE) && element==lookup->native) {
        struct wl_proxy *proxy=element;
        if(proxy->object.interface==&wl_surface_interface && !(proxy->flags & WL_PROXY_FLAG_DESTROYED))lookup->found=proxy;
    }
    return WL_ITERATOR_CONTINUE;
}
int _kandelo_wl_surface_acquire_pending(const void *native,const void **display,uint64_t *identity,void **receiver) {
    if(!native||!receiver||*receiver){errno=EINVAL;return 0;}
    int prior;pthread_setcancelstate(PTHREAD_CANCEL_DISABLE,&prior);
    if(!_kandelo_drm_actor_prepare()){pthread_setcancelstate(prior,NULL);return 0;}
    _kandelo_drm_owned_publication_begin();
    struct kandelo_wl_surface *hold=calloc(1,sizeof *hold);
    if(hold){
        hold->boundary.owner=hold;hold->constructing=1;
        if(!_kandelo_drm_actor_try_claim_locked(&hold->construction_claim))abort();
        *receiver=hold;
    }
    _kandelo_drm_owned_publication_end();
    if(!hold){pthread_setcancelstate(prior,NULL);return 0;}
    _kandelo_drm_mutex_lock(&kandelo_wl_mutex);
    for(struct kandelo_wl_connection *p=kandelo_wl_connections;p;p=p->next)
        if(p->alive&&p->process_epoch==_kandelo_drm_process_generation()){
            struct kandelo_wl_lookup lookup={.native=native};
            pthread_mutex_lock(&p->display->mutex);
            wl_map_for_each(&p->display->objects,kandelo_wl_find_surface,&lookup);
            if(lookup.found&&lookup.found->refcount<INT_MAX){
                /* WHY: the initialized hold and matching native/users edges
                 * publish into its already-rooted caller slot together. A
                 * detached return value cannot own this constructor effect. */
                _kandelo_drm_owned_publication_begin();
                if(p->users<UINT_MAX){
                    lookup.found->refcount++;p->users++;
                    hold->connection=p;hold->proxy=lookup.found;
                    *display=p->display;*identity=p->identity;
                    hold->constructing=0;_kandelo_drm_actor_release_locked(&hold->construction_claim);
                }
                _kandelo_drm_owned_publication_end();
            }
            pthread_mutex_unlock(&p->display->mutex);
            if(hold->proxy)break;
        }
    _kandelo_drm_mutex_unlock(&kandelo_wl_mutex);
    int acquired=hold->proxy!=NULL;
    if(!acquired){
        _kandelo_drm_owned_publication_begin();
        if(*receiver!=hold)abort();*receiver=NULL;
        hold->constructing=0;_kandelo_drm_actor_release_locked(&hold->construction_claim);free(hold);
        _kandelo_drm_owned_publication_end();errno=EINVAL;
    }
    pthread_setcancelstate(prior,NULL);return acquired;
}
void *_kandelo_wl_surface_acquire(const void *native,const void **display,uint64_t *identity) {
    void *hold=NULL;
    return _kandelo_wl_surface_acquire_pending(native,display,identity,&hold)?hold:NULL;
}
static int kandelo_wl_surface_lock(struct kandelo_wl_surface *hold) {
    _kandelo_drm_mutex_lock(&kandelo_wl_mutex);
    struct kandelo_wl_connection *record=hold->connection;
    if(!record||!hold->proxy){_kandelo_drm_mutex_unlock(&kandelo_wl_mutex);return 0;}
    if(record->process_epoch!=_kandelo_drm_process_generation()){
        int boundary=kandelo_wl_boundary_required_locked(record);
        int report=boundary&&kandelo_wl_boundary_mark_locked(record);
        _kandelo_drm_mutex_unlock(&kandelo_wl_mutex);
        if(boundary)kandelo_wl_boundary_diagnose(report);else errno=ECHILD;
        return 0;
    }
    struct wl_display *display=record->display;
    pthread_mutex_lock(&display->mutex);
    int alive=record->alive&&!(hold->proxy->flags&WL_PROXY_FLAG_DESTROYED)&&!display->last_error;
    _kandelo_drm_mutex_unlock(&kandelo_wl_mutex);
    if(!alive)pthread_mutex_unlock(&display->mutex);
    return alive;
}
int _kandelo_wl_surface_alive(void *lease) {
    struct kandelo_wl_surface *hold=lease;
    if(!kandelo_wl_surface_lock(hold))return 0;
    pthread_mutex_unlock(&hold->connection->display->mutex);return 1;
}
/* Use upstream's exact closure/connection machinery while its display lock
 * serializes wl_surface destruction. No check-then-marshal race or wrapper
 * pretending to own the original proxy. */
static int kandelo_wl_request(struct wl_proxy *proxy,uint32_t opcode,union wl_argument *args) {
    const struct wl_message *message=&proxy->object.interface->methods[opcode];
    struct wl_closure *closure=wl_closure_marshal(&proxy->object,opcode,args,message);
    if(!closure) {display_fatal_error(proxy->display,errno);return 0;}
    int ok=wl_closure_send(closure,proxy->display->connection)==0;
    if(!ok)display_fatal_error(proxy->display,errno);
    wl_closure_destroy(closure);return ok;
}
int _kandelo_wl_surface_present(void *lease,void *buffer,int width,int height) {
    struct kandelo_wl_surface *hold=lease;
    if(!kandelo_wl_surface_lock(hold))return 0;
    union wl_argument attach[]={{.o=buffer},{.i=0},{.i=0}};
    union wl_argument damage[]={{.i=0},{.i=0},{.i=width},{.i=height}};
    int ok=kandelo_wl_request(hold->proxy,WL_SURFACE_ATTACH,attach)
        && kandelo_wl_request(hold->proxy,WL_SURFACE_DAMAGE,damage)
        && kandelo_wl_request(hold->proxy,WL_SURFACE_COMMIT,NULL);
    pthread_mutex_unlock(&hold->connection->display->mutex);return ok;
}
static enum kandelo_wl_retire_result kandelo_wl_surface_release_pending_impl(struct kandelo_wl_surface_retirement *state,int preclaimed) {
    if(!state)return KANDELO_WL_RETIRE_ERROR;
    int prior;pthread_setcancelstate(PTHREAD_CANCEL_DISABLE,&prior);
    if(!_kandelo_drm_actor_prepare()){pthread_setcancelstate(prior,NULL);return KANDELO_WL_RETIRE_PENDING;}
    struct kandelo_wl_surface *hold=state->live?state->live:state->retired;
    if(!hold){pthread_setcancelstate(prior,NULL);return KANDELO_WL_RETIRE_COMPLETE;}
    _kandelo_drm_owned_publication_begin();
    if(hold->constructing){
        if(_kandelo_drm_actor_claim_live_locked(&hold->construction_claim)){
            if(preclaimed)_kandelo_drm_actor_release_locked(&hold->release_claim);
            _kandelo_drm_owned_publication_end();pthread_setcancelstate(prior,NULL);return KANDELO_WL_RETIRE_PENDING;
        }
        hold->constructing=0;_kandelo_drm_actor_release_locked(&hold->construction_claim);
    }
    int entered=preclaimed||_kandelo_drm_actor_try_claim_locked(&hold->release_claim);
    _kandelo_drm_owned_publication_end();
    if(!entered){pthread_setcancelstate(prior,NULL);return KANDELO_WL_RETIRE_PENDING;}
    if(hold->proxy&&_kandelo_wl_surface_boundary_required(hold)){
        if(!_kandelo_wl_surface_transfer_boundary(hold))abort();
        _kandelo_drm_owned_publication_begin();
        if(hold->release_queued){
            struct kandelo_wl_surface **link=&kandelo_wl_surface_releases;
            while(*link&&*link!=hold)link=&(*link)->release_next;
            if(!*link)abort();*link=hold->release_next;hold->release_queued=0;
        }
        state->live=state->retired=NULL;
        _kandelo_drm_actor_release_locked(&hold->release_claim);
        _kandelo_drm_owned_publication_end();
        pthread_setcancelstate(prior,NULL);return KANDELO_WL_RETIRE_BOUNDARY_TRANSFERRED;
    }
    if(hold->proxy){
        _kandelo_drm_mutex_lock(&kandelo_wl_mutex);
        struct kandelo_wl_connection *record=hold->connection;
        int inherited=record->process_epoch!=_kandelo_drm_process_generation();
        if(!inherited)pthread_mutex_lock(&record->display->mutex);
        _kandelo_drm_owned_publication_begin();
        /* WHY: unref is callback-free for this valid retained proxy. Consume
         * that exact slot with the decrement, then keep its FILE/display edge
         * in a persistent nested capsule through last-disconnect/log callbacks. */
        KANDELO_WL_NATIVE_METADATA_BEGIN();
        wl_proxy_unref(hold->proxy);
        KANDELO_WL_NATIVE_METADATA_END();hold->proxy=NULL;
        hold->display_retirement.live=record;hold->connection=NULL;
        state->live=NULL;state->retired=hold;
        _kandelo_drm_owned_publication_end();
        if(!inherited)pthread_mutex_unlock(&record->display->mutex);
        _kandelo_drm_mutex_unlock(&kandelo_wl_mutex);
    }
    enum kandelo_wl_retire_result result=_kandelo_wl_display_release_pending(&hold->display_retirement);
    if(result==KANDELO_WL_RETIRE_COMPLETE||result==KANDELO_WL_RETIRE_BOUNDARY_TRANSFERRED){
        _kandelo_drm_owned_publication_begin();
        if(hold->release_queued){
            struct kandelo_wl_surface **link=&kandelo_wl_surface_releases;
            while(*link&&*link!=hold)link=&(*link)->release_next;
            if(!*link)abort();*link=hold->release_next;
        }
        state->live=state->retired=NULL;_kandelo_drm_actor_release_locked(&hold->release_claim);free(hold);
        _kandelo_drm_owned_publication_end();
    }else{
        _kandelo_drm_owned_publication_begin();_kandelo_drm_actor_release_locked(&hold->release_claim);
        _kandelo_drm_owned_publication_end();
    }
    pthread_setcancelstate(prior,NULL);return result;
}
enum kandelo_wl_retire_result _kandelo_wl_surface_release_pending(struct kandelo_wl_surface_retirement *state) {
    return kandelo_wl_surface_release_pending_impl(state,0);
}
void _kandelo_wl_surface_release(void *lease) {
    struct kandelo_wl_surface *hold=lease;if(!hold)return;
    int prior;pthread_setcancelstate(PTHREAD_CANCEL_DISABLE,&prior);
    int prepared=_kandelo_drm_actor_prepare();
    _kandelo_drm_owned_publication_begin();
    if(hold->release_queued)abort();hold->release_queued=1;
    hold->self_retirement.live=hold;hold->release_next=kandelo_wl_surface_releases;
    kandelo_wl_surface_releases=hold;
    _kandelo_drm_owned_publication_end();
    if(prepared)kandelo_wl_drain_releases();pthread_setcancelstate(prior,NULL);
}
static void kandelo_wl_drain_releases(void) {
    if(!_kandelo_drm_actor_prepare())return;
    uint64_t visit=_kandelo_owned_resource_nonce();if(!visit)return;
    size_t surfaces=0,connections=0;
    _kandelo_drm_owned_publication_begin();
    for(struct kandelo_wl_surface *p=kandelo_wl_surface_releases;p;p=p->release_next)surfaces++;
    for(struct kandelo_wl_connection *p=kandelo_wl_connection_releases;p;p=p->release_next)connections++;
    _kandelo_drm_owned_publication_end();
    while(surfaces--){
        struct kandelo_wl_surface *hold=NULL;
        _kandelo_drm_owned_publication_begin();
        for(struct kandelo_wl_surface *p=kandelo_wl_surface_releases;p;p=p->release_next){
            if(p->release_visit==visit||!_kandelo_drm_actor_try_claim_locked(&p->release_claim))continue;
            hold=p;p->release_visit=visit;break;
        }
        _kandelo_drm_owned_publication_end();if(!hold)break;
        (void)kandelo_wl_surface_release_pending_impl(&hold->self_retirement,1);
    }
    while(connections--){
        struct kandelo_wl_connection *record=NULL;
        _kandelo_drm_owned_publication_begin();
        for(struct kandelo_wl_connection *p=kandelo_wl_connection_releases;p;p=p->release_next){
            if(p->release_visit==visit||!_kandelo_drm_actor_try_claim_locked(&p->release_claim))continue;
            record=p;p->release_visit=visit;break;
        }
        _kandelo_drm_owned_publication_end();if(!record)break;
        (void)kandelo_wl_finish_connection(record,NULL);
    }
}
void _kandelo_wl_display_release_inherited(void *lease) {
    struct kandelo_wl_connection *record=lease;if(!record)return;
    if(record->process_epoch==_kandelo_drm_process_generation())abort();
    _kandelo_wl_display_release(record);
}
void _kandelo_wl_surface_release_inherited(void *lease) {
    struct kandelo_wl_surface *hold=lease;if(!hold)return;
    if(hold->proxy&&hold->connection->process_epoch==_kandelo_drm_process_generation())abort();
    _kandelo_wl_surface_release(hold);
}

void _kandelo_wl_proxy_discard_inherited(void *lease,void *native) {
    struct kandelo_wl_surface *hold=lease;struct wl_proxy *proxy=native;
    if(!proxy)return;
    if(hold&&_kandelo_wl_surface_transfer_boundary(hold))return;
    if(!hold||hold->connection->process_epoch==_kandelo_drm_process_generation()||
       proxy->display!=hold->connection->display)abort();
    /* Upstream's local destruction marks queued events discarded and keeps
     * protocol ID tombstones. No request is marshaled and no inherited display
     * mutex is acquired; the shim owns this entire private proxy/queue graph. */
    if(!(proxy->flags & WL_PROXY_FLAG_DESTROYED))proxy_destroy(proxy);
}
void _kandelo_wl_queue_discard_inherited(void *lease,void *native) {
    struct kandelo_wl_surface *hold=lease;struct wl_event_queue *queue=native;
    if(!queue)return;
    if(hold&&_kandelo_wl_surface_transfer_boundary(hold))return;
    if(!hold||hold->connection->process_epoch==_kandelo_drm_process_generation()||
       queue->display!=hold->connection->display)abort();
#ifdef KANDELO_WL_RAW_ENTRY_ENABLED
    kandelo_wl_private_queue_forget(queue);
#endif
    wl_event_queue_release(queue);free(queue->name);free(queue);
}
