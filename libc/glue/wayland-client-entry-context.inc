/* Private stack dispatch token; actual native obligations live in rooted
 * heap continuations created only for cold constructors/logs/callbacks. */
struct kandelo_wl_raw_retirement;
struct kandelo_wl_raw_entry {
    struct kandelo_wl_raw_entry *previous;
    struct kandelo_wl_raw_retirement *diagnostic;
    void *display;
    int cancel_suspended,cancel_prior;
    uint64_t custody_nonce;
    unsigned callback_roots;
};
enum kandelo_wl_raw_result { KANDELO_RAW_NONE,KANDELO_RAW_PROXY,KANDELO_RAW_DISPLAY };
static _Thread_local struct kandelo_wl_raw_entry *kandelo_wl_raw_current_entry;
static void kandelo_wl_raw_entry_begin(struct kandelo_wl_raw_entry *,void *);
static int kandelo_wl_raw_entry_end(struct kandelo_wl_raw_entry *,void *,enum kandelo_wl_raw_result);
static void kandelo_wl_raw_entry_abandon(void *);
static int kandelo_wl_raw_drain(void);
static void kandelo_wl_private_queue_forget(void *);
static int kandelo_wl_callbacks_abandon_locked(struct kandelo_wl_raw_entry *);
static int kandelo_wl_callbacks_finish_entry(struct kandelo_wl_raw_entry *);
static int kandelo_wl_callbacks_drain(void);
static int kandelo_wl_callbacks_present_locked(void);
#define KANDELO_WL_RAW_ENTRY_ENABLED 1

#if defined(__APPLE__)
__attribute__((weak_import)) void _kandelo_egl_request_native_drain(void);
#else
__attribute__((weak)) void _kandelo_egl_request_native_drain(void);
#endif
