/* Actual client listener continuations. Native built-in listeners remain
 * native code under raw log capture; only application callbacks suspend it. */
#include <ffi.h>
struct kandelo_wl_callback_retirement {
    struct kandelo_wl_callback_retirement *next;
    struct kandelo_wl_raw_entry *entry;
    struct kandelo_drm_actor_claim actor;
    struct kandelo_wl_boundary_hold boundary;
    struct kandelo_wl_display_retirement connection;
    struct wl_closure *closure;
    struct wl_proxy *references[WL_CLOSURE_MAX_ARGS+1];
    uint32_t reference_slots,descriptor_slots;
    unsigned argument_count;
    uint64_t native_epoch,visit,entry_nonce;
    int delivered,abandoned;
};
static struct kandelo_wl_callback_retirement *kandelo_wl_callbacks,*kandelo_wl_callback_tail,*kandelo_wl_callback_pool;
static unsigned kandelo_wl_callback_pool_count;
static _Thread_local struct wl_closure *kandelo_wl_private_closure;
static void kandelo_wl_callback_unlink_locked(struct kandelo_wl_callback_retirement *);
static int kandelo_wl_callbacks_present_locked(void){return kandelo_wl_callbacks!=NULL;}
static void kandelo_wl_callback_cache_locked(struct kandelo_wl_callback_retirement *node){
    if(node->closure||node->connection.live||node->connection.retired)abort();
    if(kandelo_wl_raw_current_entry&&node->entry==kandelo_wl_raw_current_entry&&node->entry_nonce==kandelo_wl_raw_current_entry->custody_nonce){
        if(!kandelo_wl_raw_current_entry->callback_roots)abort();--kandelo_wl_raw_current_entry->callback_roots;
    }
    kandelo_wl_callback_unlink_locked(node);_kandelo_drm_actor_release_locked(&node->actor);
    if(kandelo_wl_callback_pool_count<8){memset(node,0,sizeof *node);node->next=kandelo_wl_callback_pool;kandelo_wl_callback_pool=node;++kandelo_wl_callback_pool_count;}
    else free(node);
}
static _Thread_local struct kandelo_wl_callback_retirement *kandelo_wl_current_callback,*kandelo_wl_current_tail;
static struct kandelo_wl_callback_retirement *kandelo_wl_callback_new(struct wl_closure *closure,struct wl_display *display){
    if(!kandelo_wl_raw_current_entry||!_kandelo_drm_actor_prepare())kandelo_wl_raw_bookkeeping_failed();
    /* One entry owner retains native display storage until its frame returns.
     * Fully retired per-event tails can then recycle immediately, so a large
     * event batch does not become an unbounded per-message ownership ledger. */
    if(!kandelo_wl_raw_current_entry->diagnostic){
        kandelo_wl_raw_current_entry->diagnostic=kandelo_wl_raw_new(kandelo_wl_raw_current_entry);
        if(!kandelo_wl_raw_current_entry->diagnostic)kandelo_wl_raw_bookkeeping_failed();
    }
    _kandelo_drm_owned_publication_begin();
    struct kandelo_wl_callback_retirement *node=kandelo_wl_callback_pool;
    if(node){kandelo_wl_callback_pool=node->next;--kandelo_wl_callback_pool_count;memset(node,0,sizeof *node);}
    else node=calloc(1,sizeof *node);
    if(node){
        node->entry=kandelo_wl_raw_current_entry;node->entry_nonce=kandelo_wl_raw_current_entry->custody_nonce;
        ++kandelo_wl_raw_current_entry->callback_roots;node->closure=closure;
        node->argument_count=(unsigned)closure->count;if(node->argument_count>WL_CLOSURE_MAX_ARGS)abort();
        const char *signature=closure->message->signature;
        for(unsigned i=0;i<node->argument_count;i++){
            struct argument_details argument;signature=get_next_argument(signature,&argument);
            if(argument.type==WL_ARG_OBJECT||argument.type==WL_ARG_NEW_ID){
                node->reference_slots|=1u<<i;node->references[i]=(void*)closure->args[i].o;
            }else if(argument.type==WL_ARG_FD)node->descriptor_slots|=1u<<i;
        }
        node->references[WL_CLOSURE_MAX_ARGS]=closure->proxy;
        node->native_epoch=_kandelo_drm_native_fork_epoch();node->boundary.owner=node;
        struct kandelo_wl_connection *record=kandelo_wl_find(display);
        if(!record||record->users==UINT_MAX||!_kandelo_drm_actor_try_claim_locked(&node->actor))abort();
        ++record->users;node->connection.live=record;
        if(kandelo_wl_callback_tail)kandelo_wl_callback_tail->next=node;else kandelo_wl_callbacks=node;
        kandelo_wl_callback_tail=node;
    }
    _kandelo_drm_owned_publication_end();if(!node)kandelo_wl_raw_bookkeeping_failed();return node;
}
static int kandelo_wl_callbacks_abandon_locked(struct kandelo_wl_raw_entry *entry){
    int work=0;
    for(struct kandelo_wl_callback_retirement *p=kandelo_wl_callbacks;p;p=p->next)
        if(p->entry==entry&&p->entry_nonce==entry->custody_nonce&&_kandelo_drm_actor_claim_current_locked(&p->actor)){p->abandoned=1;work=1;}
    return work;
}
static _Noreturn void kandelo_wl_callback_forbidden_return(void){
    static const char text[]="Kandelo Wayland: returning into inherited client callback frame after multithreaded fork is forbidden (D-59)\n";
    (void)write(STDERR_FILENO,text,sizeof text-1);_Exit(125);
}
void _kandelo_wl_client_ffi_call(ffi_cif *cif,void (*function)(void),void *result,void **arguments){
    struct kandelo_wl_callback_retirement *node=kandelo_wl_current_callback;
    if(!node){ffi_call(cif,function,result,arguments);return;}
    uint64_t epoch=node->native_epoch;
    /* A previous event tail in this batch masked its native FD close/free.
     * We are now outside the display mutex with this next closure rooted:
     * preserve the caller's mask for the actual user callback. */
    if(kandelo_wl_raw_current_entry&&kandelo_wl_raw_current_entry->cancel_suspended){
        struct kandelo_wl_raw_entry *outer=kandelo_wl_raw_current_entry;outer->cancel_suspended=0;
        pthread_setcancelstate(outer->cancel_prior,NULL);
        /* Enabling deferred cancellation is not itself a required cancel
         * point. Honor a queued request before committing FD delivery. */
        if(outer->cancel_prior==PTHREAD_CANCEL_ENABLE)pthread_testcancel();
    }
    void *entry=_kandelo_wl_raw_entry_suspend();
    struct kandelo_wl_log_scope *capture=_kandelo_wl_log_capture_suspend();kandelo_wl_current_callback=NULL;kandelo_wl_current_tail=NULL;
    /* WHY: FD authority transfers before user code. Normal upstream return
     * clears slots itself; ended-callback adoption clears delivered slots
     * before tail destruction and never closes a raw delivered number. */
    _kandelo_drm_owned_publication_begin();node->delivered=1;_kandelo_drm_owned_publication_end();
    if(epoch!=_kandelo_drm_native_fork_epoch())kandelo_wl_callback_forbidden_return();
    ffi_call(cif,function,result,arguments);
    if(epoch!=_kandelo_drm_native_fork_epoch())kandelo_wl_callback_forbidden_return();
    kandelo_wl_current_callback=node;kandelo_wl_current_tail=node;_kandelo_wl_log_capture_resume(capture);_kandelo_wl_raw_entry_resume(entry);
}
int _kandelo_wl_client_dispatcher_call(wl_dispatcher_func_t function,const void *implementation,void *target,uint32_t opcode,const struct wl_message *message,union wl_argument *arguments){
    struct kandelo_wl_callback_retirement *node=kandelo_wl_current_callback;
    if(!node)return function(implementation,target,opcode,message,arguments);
    uint64_t epoch=node->native_epoch;
    /* A previous event tail in this batch masked its native FD close/free.
     * We are now outside the display mutex with this next closure rooted:
     * preserve the caller's mask for the actual user callback. */
    if(kandelo_wl_raw_current_entry&&kandelo_wl_raw_current_entry->cancel_suspended){
        struct kandelo_wl_raw_entry *outer=kandelo_wl_raw_current_entry;outer->cancel_suspended=0;
        pthread_setcancelstate(outer->cancel_prior,NULL);
        /* Enabling deferred cancellation is not itself a required cancel
         * point. Honor a queued request before committing FD delivery. */
        if(outer->cancel_prior==PTHREAD_CANCEL_ENABLE)pthread_testcancel();
    }
    void *entry=_kandelo_wl_raw_entry_suspend();
    struct kandelo_wl_log_scope *capture=_kandelo_wl_log_capture_suspend();kandelo_wl_current_callback=NULL;kandelo_wl_current_tail=NULL;
    _kandelo_drm_owned_publication_begin();node->delivered=1;_kandelo_drm_owned_publication_end();
    if(epoch!=_kandelo_drm_native_fork_epoch())kandelo_wl_callback_forbidden_return();
    int result=function(implementation,target,opcode,message,arguments);
    if(epoch!=_kandelo_drm_native_fork_epoch())kandelo_wl_callback_forbidden_return();
    kandelo_wl_current_callback=node;kandelo_wl_current_tail=node;_kandelo_wl_log_capture_resume(capture);_kandelo_wl_raw_entry_resume(entry);return result;
}
static int kandelo_wl_callback_builtin(struct wl_object *target){
    /* display_handle_error logs before committing native protocol_error.
     * Deferring that log under its raw native entry lets it actually finish;
     * treating this native function as user code would expose the old gap. */
    return target->implementation==(void(**)(void))&display_listener||target->implementation==(void(**)(void))&sync_listener;
}
/* These two adapter booleans are compile constants at the exact pinned
 * call sites. All other list/count calls remain original calls after inline
 * folding; no queue scan or allocation is added to ordinary frame/draw work. */
static __attribute__((always_inline)) inline void kandelo_wl_raw_list_remove(struct wl_list *link,int dispatch_event){
    if(dispatch_event){
        struct wl_closure *closure=wl_container_of(link,closure,link);
        if(kandelo_wl_current_tail||kandelo_wl_private_closure)abort();
        /* Pinned dispatch_event always removes its first queued event while
         * holding display->mutex: that element's prev is exactly the native
         * queue head. Never apply this derivation to generic list operations. */
        struct wl_event_queue *queue=wl_container_of(link->prev,queue,event_list);
        if(kandelo_wl_private_queue_current(queue,closure->proxy->display))kandelo_wl_private_closure=closure;
        else kandelo_wl_current_tail=kandelo_wl_callback_new(closure,closure->proxy->display);
    }
    wl_list_remove(link);
}
static __attribute__((always_inline)) inline int kandelo_wl_raw_arg_count(const char *signature,int retire_tail){
    if(retire_tail&&kandelo_wl_current_tail){
        struct kandelo_wl_callback_retirement *node=kandelo_wl_current_tail;
        _kandelo_drm_owned_publication_begin();
        if(!node->closure||!_kandelo_drm_actor_claim_current_locked(&node->actor))abort();
        /* WHY: validate_closure_objects normalizes destroyed arguments toNULL,
         * and a language dispatcher can edit its argument array. Neither
         * change transfers the original <=21 native retained references.
         * Restore aliases only for the actual upstream unref tail, after the
         * callback has observed/modified the ordinary native arguments. */
        for(unsigned i=0;i<node->argument_count;i++)
            if(node->reference_slots&(1u<<i))node->closure->args[i].o=(void*)node->references[i];
        node->closure->proxy=node->references[WL_CLOSURE_MAX_ARGS];
        _kandelo_drm_owned_publication_end();
    }
    return arg_count_for_signature(signature);
}
static void kandelo_wl_raw_closure_invoke(struct wl_closure *closure,uint32_t flags,struct wl_object *target,uint32_t opcode,void *data){
    if(closure==kandelo_wl_private_closure||!(flags&WL_CLOSURE_INVOKE_CLIENT)||kandelo_wl_callback_builtin(target)){
        wl_closure_invoke(closure,flags,target,opcode,data);return;
    }
    struct kandelo_wl_callback_retirement *node=kandelo_wl_current_tail,*prior=kandelo_wl_current_callback;
    if(!node||node->closure!=closure)abort();kandelo_wl_current_callback=node;
    wl_closure_invoke(closure,flags,target,opcode,data);kandelo_wl_current_callback=prior;
}
static void kandelo_wl_raw_closure_dispatch(struct wl_closure *closure,wl_dispatcher_func_t dispatcher,struct wl_object *target,uint32_t opcode){
    if(closure==kandelo_wl_private_closure){wl_closure_dispatch(closure,dispatcher,target,opcode);return;}
    struct kandelo_wl_callback_retirement *node=kandelo_wl_current_tail,*prior=kandelo_wl_current_callback;
    if(!node||node->closure!=closure)abort();kandelo_wl_current_callback=node;
    wl_closure_dispatch(closure,dispatcher,target,opcode);kandelo_wl_current_callback=prior;
}
static void kandelo_wl_raw_closure_destroy(struct wl_closure *closure){
    struct kandelo_wl_callback_retirement *node=kandelo_wl_current_tail;
    if(!node){
        wl_closure_destroy(closure);if(kandelo_wl_private_closure==closure)kandelo_wl_private_closure=NULL;return;
    }
    _kandelo_drm_owned_publication_begin();
    if(node->closure!=closure||!_kandelo_drm_actor_claim_current_locked(&node->actor))abort();
    _kandelo_drm_owned_publication_end();
    /* WHY: only a real undelivered FD close is a deferred cancellation
     * point here. Plain allocator free plus slot seal is not one, so FD-free
     * and already-delivered native tails need no cancellation mask or test. */
    int closes_descriptor=0;
    for(unsigned i=0;i<node->argument_count;i++)
        if((node->descriptor_slots&(1u<<i))&&closure->args[i].h>=0){closes_descriptor=1;break;}
    if(closes_descriptor&&kandelo_wl_raw_current_entry&&!kandelo_wl_raw_current_entry->cancel_suspended){
        pthread_setcancelstate(PTHREAD_CANCEL_DISABLE,&kandelo_wl_raw_current_entry->cancel_prior);
        kandelo_wl_raw_current_entry->cancel_suspended=1;
    }
    wl_closure_destroy(closure);
    _kandelo_drm_owned_publication_begin();node->closure=NULL;node->reference_slots=node->descriptor_slots=0;node->argument_count=0;
    memset(node->references,0,sizeof node->references);kandelo_wl_current_tail=NULL;
    if(kandelo_wl_raw_current_entry&&node->entry==kandelo_wl_raw_current_entry&&node->entry_nonce==kandelo_wl_raw_current_entry->custody_nonce){
        struct kandelo_wl_raw_retirement *owner=kandelo_wl_raw_current_entry->diagnostic;
        struct kandelo_wl_connection *record=node->connection.live;
        if(!owner||owner->connection.live!=record||!record||record->users<2||node->connection.retired)abort();
        /* The independent entry edge provably prevents final disconnect here.
         * Consume only this exact completed tail edge under pub; native final
         * release happens after entry unlock, or through full cold adoption. */
        --record->users;node->connection.live=NULL;kandelo_wl_callback_cache_locked(node);
    }
    _kandelo_drm_owned_publication_end();
}
static void kandelo_wl_callback_unlink_locked(struct kandelo_wl_callback_retirement *node){
    struct kandelo_wl_callback_retirement **link=&kandelo_wl_callbacks;
    while(*link&&*link!=node)link=&(*link)->next;
    if(!*link)abort();*link=node->next;
    if(kandelo_wl_callback_tail==node){
        kandelo_wl_callback_tail=kandelo_wl_callbacks;
        while(kandelo_wl_callback_tail&&kandelo_wl_callback_tail->next)kandelo_wl_callback_tail=kandelo_wl_callback_tail->next;
    }
    kandelo_wl_raw_work_refresh_locked();
}
static int kandelo_wl_callback_boundary(struct kandelo_wl_callback_retirement *node){
    if(node->native_epoch==_kandelo_drm_native_fork_epoch())return 0;
    if(node->connection.live)_kandelo_wl_display_transfer_boundary(node->connection.live);
    if(node->connection.retired)_kandelo_wl_display_transfer_boundary(node->connection.retired);
    _kandelo_drm_owned_publication_begin();_kandelo_wl_boundary_transfer_locked(&node->boundary);
    kandelo_wl_callback_unlink_locked(node);_kandelo_drm_actor_release_locked(&node->actor);
    _kandelo_drm_owned_publication_end();return 1;
}
static int kandelo_wl_callback_finish(struct kandelo_wl_callback_retirement *node){
    if(kandelo_wl_callback_boundary(node))return 1;
    if(node->closure){
        struct kandelo_wl_connection *record=node->connection.live;if(!record)abort();
        pthread_mutex_lock(&record->display->mutex);
        if(node->delivered){
            _kandelo_drm_owned_publication_begin();
            const char *signature=node->closure->message->signature;
            for(int i=0;i<node->closure->count;i++){
                struct argument_details argument;signature=get_next_argument(signature,&argument);
                if(argument.type==WL_ARG_FD)node->closure->args[i].h=-1;
            }
            _kandelo_drm_owned_publication_end();
        }
        /* Actual static upstream tail retires its retained proxy/object refs
         * and closure storage, while the independent connection edge keeps
         * display storage valid through unlock and any final disconnect log. */
        if(kandelo_wl_current_tail)abort();kandelo_wl_current_tail=node;
        destroy_queued_closure(node->closure);pthread_mutex_unlock(&record->display->mutex);
    }
    enum kandelo_wl_retire_result result=_kandelo_wl_display_release_pending(&node->connection);
    if(result==KANDELO_WL_RETIRE_PENDING){
        _kandelo_drm_owned_publication_begin();_kandelo_drm_actor_release_locked(&node->actor);_kandelo_drm_owned_publication_end();return 0;
    }
    if(kandelo_wl_callback_boundary(node))return 1;
    _kandelo_drm_owned_publication_begin();
    kandelo_wl_callback_cache_locked(node);
    _kandelo_drm_owned_publication_end();return 1;
}
static int kandelo_wl_callbacks_finish_entry(struct kandelo_wl_raw_entry *entry){
    for(;;){
        _kandelo_drm_owned_publication_begin();struct kandelo_wl_callback_retirement *node=NULL;
        for(struct kandelo_wl_callback_retirement *p=kandelo_wl_callbacks;p;p=p->next)
            if(p->entry==entry&&p->entry_nonce==entry->custody_nonce&&_kandelo_drm_actor_claim_current_locked(&p->actor)){node=p;break;}
        _kandelo_drm_owned_publication_end();if(!node)return 1;
        if(node->closure)abort();if(!kandelo_wl_callback_finish(node))return 0;
    }
}
static int kandelo_wl_callbacks_drain(void){
    uint64_t visit=_kandelo_owned_resource_nonce();if(!visit)return 0;
    size_t budget=0;_kandelo_drm_owned_publication_begin();
    for(struct kandelo_wl_callback_retirement *p=kandelo_wl_callbacks;p;p=p->next)budget++;
    _kandelo_drm_owned_publication_end();
    while(budget--){
        _kandelo_drm_owned_publication_begin();struct kandelo_wl_callback_retirement *node=NULL;
        for(struct kandelo_wl_callback_retirement *p=kandelo_wl_callbacks;p;p=p->next)
            if(p->visit!=visit&&_kandelo_drm_actor_try_claim_locked(&p->actor)){p->visit=visit;node=p;break;}
        _kandelo_drm_owned_publication_end();if(!node)break;
        (void)kandelo_wl_callback_finish(node);
    }
    int live=0;_kandelo_drm_owned_publication_begin();
    for(struct kandelo_wl_callback_retirement *p=kandelo_wl_callbacks;p;p=p->next)
        if(p->abandoned&&_kandelo_drm_actor_claim_live_locked(&p->actor)){live=1;break;}
    _kandelo_drm_owned_publication_end();return live;
}
