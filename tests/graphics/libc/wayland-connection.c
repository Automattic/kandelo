/* Actual pinned upstream client, closure and socket machinery, with the same
 * lifetime bridge appended by the normal package recipe. Native source test;
 * no compositor/browser/guest execution is claimed here. */
#include <poll.h>
#include <signal.h>
#include <time.h>
static int kandelo_native_ppoll(struct pollfd *,nfds_t,const struct timespec *,const sigset_t *);
#define ppoll kandelo_native_ppoll
#define wl_display_connect _kandelo_upstream_display_connect
#define wl_display_connect_to_fd _kandelo_upstream_display_connect_to_fd
#define wl_display_disconnect _kandelo_upstream_display_disconnect
#include KANDELO_WAYLAND_CLIENT_SOURCE
#ifndef KANDELO_WAYLAND_LIFETIME_SOURCE
#define KANDELO_WAYLAND_LIFETIME_SOURCE "../../../libc/glue/wayland-client-lifetime.inc"
#endif
#include KANDELO_WAYLAND_LIFETIME_SOURCE
#ifdef KANDELO_WL_RAW_ENTRY_ENABLED
#include "wayland-private-queue.inc"
#include "wayland-client-retirement.inc"
#include "wayland-client-entry-retirement.inc"
#ifndef KANDELO_WAYLAND_CALLBACK_SOURCE
#define KANDELO_WAYLAND_CALLBACK_SOURCE "wayland-client-callback-retirement.inc"
#endif
#include KANDELO_WAYLAND_CALLBACK_SOURCE
#endif
#include <assert.h>
#include "../../../libc/glue/drm_owned.h"
#include <sys/wait.h>
#ifdef KANDELO_WAYLAND_NATIVE_EPOCH_DOUBLE
/* Explicit native control input, not a substitute for the separately tested
 * target libc thread-count detector. Only named multi-thread fork phases set
 * this flag; each child advances its own copied scalar before adapter use. */
static _Atomic uint64_t kandelo_native_fixture_epoch;
static _Atomic int kandelo_native_fixture_multithread;
uint64_t __kandelo_native_fork_epoch(void){return atomic_load(&kandelo_native_fixture_epoch);}
static void kandelo_fixture_native_epoch_child(void){
    if(atomic_load(&kandelo_native_fixture_multithread))atomic_fetch_add(&kandelo_native_fixture_epoch,1);
}
__attribute__((constructor)) static void kandelo_fixture_native_epoch_install(void){
    assert(!pthread_atfork(NULL,NULL,kandelo_fixture_native_epoch_child));
}
#endif

static pthread_mutex_t fixture_wait_mutex=PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t fixture_wait_cond=PTHREAD_COND_INITIALIZER;
static int fixture_wait_fd=-1,fixture_wait_entered;
struct fixture_dispatch {struct wl_display *display;struct wl_event_queue *queue;int result;};
static void *fixture_dispatch_thread(void *data) {
    struct fixture_dispatch *call=data;
    call->result=wl_display_dispatch_queue(call->display,call->queue);return NULL;
}

static int fork_lock_held,fork_lock_release;
static void *hold_inherited_locks(void *opaque){
    struct wl_display *display=opaque;
#ifdef KANDELO_WL_FORK_CONTROL_PTHREAD
    pthread_mutex_lock(&kandelo_wl_mutex);
#else
    _kandelo_drm_mutex_lock(&kandelo_wl_mutex);
#endif
    pthread_mutex_lock(&display->mutex);
    pthread_mutex_lock(&fixture_wait_mutex);fork_lock_held=1;pthread_cond_broadcast(&fixture_wait_cond);
    while(!fork_lock_release)pthread_cond_wait(&fixture_wait_cond,&fixture_wait_mutex);
    pthread_mutex_unlock(&fixture_wait_mutex);pthread_mutex_unlock(&display->mutex);
#ifdef KANDELO_WL_FORK_CONTROL_PTHREAD
    pthread_mutex_unlock(&kandelo_wl_mutex);
#else
    _kandelo_drm_mutex_unlock(&kandelo_wl_mutex);
#endif
    return NULL;
}
static void inherited_private_cleanup(struct wl_display *display,void *surface_hold,void *display_hold,int peer){
    /* A private queue's listener graph must be locally discarded with no
     * wire messages while the parent's upstream and shim locks remain held. */
    struct wl_event_queue *queue=wl_display_create_queue(display);assert(queue);
    struct wl_proxy *buffer=proxy_create(&display->proxy,&wl_buffer_interface,1);assert(buffer);wl_proxy_set_queue(buffer,queue);
    pthread_t holder;assert(!pthread_create(&holder,NULL,hold_inherited_locks,display));
    pthread_mutex_lock(&fixture_wait_mutex);while(!fork_lock_held)pthread_cond_wait(&fixture_wait_cond,&fixture_wait_mutex);pthread_mutex_unlock(&fixture_wait_mutex);
#ifdef KANDELO_WAYLAND_NATIVE_EPOCH_DOUBLE
    atomic_store(&kandelo_native_fixture_multithread,1);
#endif
    pid_t child=fork();assert(child>=0);
#ifdef KANDELO_WAYLAND_NATIVE_EPOCH_DOUBLE
    if(child)atomic_store(&kandelo_native_fixture_multithread,0);
#endif
    if(!child){
        alarm(5);
        assert(!_kandelo_wl_surface_alive(surface_hold));
#ifndef KANDELO_WL_FORK_CONTROL_PTHREAD
        _kandelo_wl_proxy_discard_inherited(surface_hold,buffer);
        _kandelo_wl_queue_discard_inherited(surface_hold,queue);
        _kandelo_wl_surface_release_inherited(surface_hold);_kandelo_wl_display_release_inherited(display_hold);
#endif
        _exit(0);
    }
    int status;assert(waitpid(child,&status,0)==child&&WIFEXITED(status)&&WEXITSTATUS(status)==0);
    pthread_mutex_lock(&fixture_wait_mutex);fork_lock_release=1;pthread_cond_broadcast(&fixture_wait_cond);pthread_mutex_unlock(&fixture_wait_mutex);
    assert(!pthread_join(holder,NULL));
    struct pollfd pfd={.fd=peer,.events=POLLIN};assert(poll(&pfd,1,0)==0);
    assert(_kandelo_wl_surface_alive(surface_hold));wl_proxy_destroy(buffer);wl_event_queue_destroy(queue);
}

int main(void) {
    int pair[2];assert(socketpair(AF_UNIX,SOCK_STREAM,0,pair)==0);
    struct wl_display *display=wl_display_connect_to_fd(pair[0]);assert(display);
    uint64_t identity=0,next=0;
    assert(!_kandelo_wl_display_metadata((void *)1,&identity));
    assert(_kandelo_wl_display_metadata(display,&identity) && identity);
    void *hold=_kandelo_wl_display_acquire(display,identity);assert(hold);
    assert(!_kandelo_wl_display_acquire(display,identity+1));
    pthread_mutex_lock(&display->mutex);
    struct wl_proxy *surface=proxy_create(&display->proxy,&wl_surface_interface,1);assert(surface);
    pthread_mutex_unlock(&display->mutex);
    const void *source=NULL;uint64_t source_id=0;
    assert(!_kandelo_wl_surface_acquire((void *)1,&source,&source_id));
    void *surface_hold=_kandelo_wl_surface_acquire(surface,&source,&source_id);assert(surface_hold);
    assert(source==display && source_id==identity && surface->refcount==2);
    assert(_kandelo_wl_surface_alive(surface_hold));
    pthread_mutex_lock(&display->mutex);
    struct wl_proxy *buffer=proxy_create(&display->proxy,&wl_buffer_interface,1);assert(buffer);
    pthread_mutex_unlock(&display->mutex);
    assert(_kandelo_wl_surface_present(surface_hold,buffer,32,24));
    assert(wl_display_flush(display)>=0);
    uint32_t wire[32];ssize_t bytes=read(pair[1],wire,sizeof wire);
    assert(bytes==52 && wire[0]==surface->object.id && (wire[1]&0xffffu)==WL_SURFACE_ATTACH);
    assert(wire[2]==buffer->object.id && (wire[6]&0xffffu)==WL_SURFACE_DAMAGE && (wire[12]&0xffffu)==WL_SURFACE_COMMIT);
    wl_proxy_destroy(buffer);
    (void)_kandelo_drm_process_generation();
    inherited_private_cleanup(display,surface_hold,hold,pair[1]);
    // The real proxy survives public destruction until the native owner lets
    // go, but the destroyed bit revokes all new present/marshal authority.
    wl_proxy_destroy(surface);assert(surface->refcount==1);
    assert(!_kandelo_wl_surface_alive(surface_hold));
    assert(!_kandelo_wl_surface_present(surface_hold,NULL,32,24));
    assert(!_kandelo_wl_surface_acquire(surface,&source,&source_id));
    wl_display_disconnect(display);
    assert(!_kandelo_wl_display_metadata(display,&next));
    assert(!_kandelo_wl_display_alive(hold));
    assert(!_kandelo_wl_display_acquire(display,identity));
    assert(fcntl(pair[0],F_GETFD)>=0); // actual native capabilities still own it
    _kandelo_wl_surface_release(surface_hold);
    _kandelo_wl_display_release(hold);
    assert(fcntl(pair[0],F_GETFD)==-1 && errno==EBADF);close(pair[1]);
    // Recycled allocator addresses still receive a fresh connection identity.
    assert(socketpair(AF_UNIX,SOCK_STREAM,0,pair)==0);
    struct wl_display *replacement=wl_display_connect_to_fd(pair[0]);assert(replacement);
    assert(_kandelo_wl_display_metadata(replacement,&next) && next!=identity);
    assert(!_kandelo_wl_display_acquire(replacement,identity));
    // Disconnect first must also retain a still-live proxy. The reverse
    // teardown order cannot marshal onto the revoked transport or free a
    // proxy that the native window still owns.
    pthread_mutex_lock(&replacement->mutex);
    surface=proxy_create(&replacement->proxy,&wl_surface_interface,1);assert(surface);
    pthread_mutex_unlock(&replacement->mutex);
    surface_hold=_kandelo_wl_surface_acquire(surface,&source,&source_id);assert(surface_hold);
    wl_display_disconnect(replacement);
    assert(!_kandelo_wl_surface_alive(surface_hold));
    assert(!_kandelo_wl_surface_present(surface_hold,NULL,16,16));
    assert(fcntl(pair[0],F_GETFD)>=0);
    wl_proxy_destroy(surface);
    _kandelo_wl_surface_release(surface_hold);
    assert(fcntl(pair[0],F_GETFD)==-1 && errno==EBADF);close(pair[1]);
    // Front-ring backpressure dispatches a private queue. Public disconnect
    // must wake the actual upstream socket wait while a native hold retains
    // the physical connection until queue and reader teardown complete.
    assert(socketpair(AF_UNIX,SOCK_STREAM,0,pair)==0);
    display=wl_display_connect_to_fd(pair[0]);assert(display);
    assert(_kandelo_wl_display_metadata(display,&identity));
    hold=_kandelo_wl_display_acquire(display,identity);assert(hold);
    struct fixture_dispatch blocked={.display=display,.queue=wl_display_create_queue(display),.result=0};
    assert(blocked.queue);pthread_t reader;
    pthread_mutex_lock(&fixture_wait_mutex);fixture_wait_fd=pair[0];fixture_wait_entered=0;
    assert(!pthread_create(&reader,NULL,fixture_dispatch_thread,&blocked));
    while(!fixture_wait_entered)pthread_cond_wait(&fixture_wait_cond,&fixture_wait_mutex);
    pthread_mutex_unlock(&fixture_wait_mutex);
    wl_display_disconnect(display);
    assert(!pthread_join(reader,NULL) && blocked.result==-1);
    assert(fcntl(pair[0],F_GETFD)>=0);
    wl_event_queue_destroy(blocked.queue);_kandelo_wl_display_release(hold);
    assert(fcntl(pair[0],F_GETFD)==-1 && errno==EBADF);close(pair[1]);
    fixture_wait_fd=-1;
    // Identity exhaustion fails before publishing a connection, closes the
    // acquired transport, and never wraps into an older display identity.
    assert(socketpair(AF_UNIX,SOCK_STREAM,0,pair)==0);
    kandelo_wl_serial=UINT64_MAX;
    assert(!wl_display_connect_to_fd(pair[0]) && errno==ENOMEM);
    assert(fcntl(pair[0],F_GETFD)==-1 && errno==EBADF);close(pair[1]);
    puts("PASS actual Wayland connection/proxy retirement and identity");return 0;
}

/* Host-native device boundary for the three OS helpers used by the upstream
 * client/connection sources. The transport itself is a real socket pair. */
int wl_os_socket_cloexec(int domain,int type,int protocol) {
    int fd=socket(domain,type,protocol);if(fd>=0)fcntl(fd,F_SETFD,FD_CLOEXEC);return fd;
}
int wl_os_dupfd_cloexec(int fd,int minimum) {return fcntl(fd,F_DUPFD_CLOEXEC,minimum);}
ssize_t wl_os_recvmsg_cloexec(int fd,struct msghdr *message,int flags) {
    ssize_t result=recvmsg(fd,message,flags);
    if(result>=0)for(struct cmsghdr *header=CMSG_FIRSTHDR(message);header;header=CMSG_NXTHDR(message,header))
        if(header->cmsg_level==SOL_SOCKET && header->cmsg_type==SCM_RIGHTS) {
            size_t count=(header->cmsg_len-CMSG_LEN(0))/sizeof(int);int *descriptors=(int *)CMSG_DATA(header);
            for(size_t i=0;i<count;i++)fcntl(descriptors[i],F_SETFD,FD_CLOEXEC);
        }
    return result;
}

/* Native fixture adapter: this case does not test guest ppoll; the actual
 * Kandelo build compiles the upstream call against its real libc ppoll. */
static int kandelo_native_ppoll(struct pollfd *fds,nfds_t count,const struct timespec *timeout,const sigset_t *mask) {
    assert(mask==NULL);
    int milliseconds=-1;
    if(timeout) {
        int64_t duration=(int64_t)timeout->tv_sec*1000+(timeout->tv_nsec+999999)/1000000;
        milliseconds=duration>INT_MAX ? INT_MAX : (int)duration;
    }
    pthread_mutex_lock(&fixture_wait_mutex);
    if(count==1 && fds[0].fd==fixture_wait_fd) {
        fixture_wait_entered=1;pthread_cond_signal(&fixture_wait_cond);
    }
    pthread_mutex_unlock(&fixture_wait_mutex);
    return poll(fds,count,milliseconds);
}
