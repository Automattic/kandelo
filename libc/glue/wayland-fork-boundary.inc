/* Included after the native adapter's connection/surface records and mutex.
 * D-59 checks ONLY platform-owned metadata. The inherited display/proxy graph
 * can contain a pointer freed by a vanished thread; even reading through that
 * graph to decide whether it is safe would defeat this boundary. */
static int kandelo_wl_boundary_required_locked(const struct kandelo_wl_connection *record) {
    return record&&record->native_fork_epoch!=_kandelo_drm_native_fork_epoch();
}
static int kandelo_wl_boundary_mark_locked(struct kandelo_wl_connection *record) {
    if(record->boundary_reported)return 0;
    record->boundary_reported=1;return 1;
}
static void kandelo_wl_boundary_diagnose(int report) {
    if(report){
        static const char message[]="Kandelo Wayland: inherited native connection after multithreaded fork is unavailable until exec/exit; preserving parent resources (D-59)\n";
        /* A copied stdio or logging mutex may belong to a vanished thread.
         * Raw stderr write avoids calling application handlers or traversing
         * native state. Descriptor inheritance otherwise keeps normal policy. */
        (void)write(STDERR_FILENO,message,sizeof message-1);
    }
    errno=ECHILD;
}
int _kandelo_wl_display_boundary_required(void *lease) {
    struct kandelo_wl_connection *record=lease;
    _kandelo_drm_mutex_lock(&kandelo_wl_mutex);
    int required=kandelo_wl_boundary_required_locked(record);
    int report=required&&kandelo_wl_boundary_mark_locked(record);
    _kandelo_drm_mutex_unlock(&kandelo_wl_mutex);
    if(required)kandelo_wl_boundary_diagnose(report);
    return required;
}
int _kandelo_wl_surface_boundary_required(void *lease) {
    struct kandelo_wl_surface *hold=lease;
    _kandelo_drm_mutex_lock(&kandelo_wl_mutex);
    /* Once proxy release sealed NULL, its remaining nested display capsule
     * classifies its own connection. Do not reinterpret a completed C shell
     * as an inherited native leaf merely because it was born before fork. */
    struct kandelo_wl_connection *record=hold&&hold->proxy?hold->connection:NULL;
    int required=kandelo_wl_boundary_required_locked(record);
    int report=required&&kandelo_wl_boundary_mark_locked(record);
    _kandelo_drm_mutex_unlock(&kandelo_wl_mutex);
    if(required)kandelo_wl_boundary_diagnose(report);
    return required;
}
/* Callers hold kandelo_wl_mutex. Transfer the ACTUAL heap graph before changing a
 * caller edge; neither users nor native references are decremented. `alive`
 * stops new private admission, while the independent root outlives shells. */
static int kandelo_wl_transfer_connection_boundary_locked(struct kandelo_wl_connection *record,int *report) {
    if(!kandelo_wl_boundary_required_locked(record))return 0;
    *report=kandelo_wl_boundary_mark_locked(record);
    _kandelo_drm_owned_publication_begin();
    _kandelo_wl_boundary_transfer_locked(&record->boundary);record->alive=0;
    _kandelo_drm_owned_publication_end();return 1;
}
int _kandelo_wl_display_transfer_boundary(void *lease) {
    struct kandelo_wl_connection *record=lease;int report=0;
    _kandelo_drm_mutex_lock(&kandelo_wl_mutex);
    int transferred=kandelo_wl_transfer_connection_boundary_locked(record,&report);
    _kandelo_drm_mutex_unlock(&kandelo_wl_mutex);
    if(transferred)kandelo_wl_boundary_diagnose(report);
    return transferred;
}
int _kandelo_wl_surface_transfer_boundary(void *lease) {
    struct kandelo_wl_surface *hold=lease;int report=0,transferred=0;
    _kandelo_drm_mutex_lock(&kandelo_wl_mutex);
    if(hold&&hold->proxy&&kandelo_wl_boundary_required_locked(hold->connection)){
        struct kandelo_wl_connection *record=hold->connection;
        report=kandelo_wl_boundary_mark_locked(record);
        _kandelo_drm_owned_publication_begin();
        _kandelo_wl_boundary_transfer_locked(&record->boundary);
        _kandelo_wl_boundary_transfer_locked(&hold->boundary);record->alive=0;
        _kandelo_drm_owned_publication_end();transferred=1;
    }
    _kandelo_drm_mutex_unlock(&kandelo_wl_mutex);
    if(transferred)kandelo_wl_boundary_diagnose(report);
    return transferred;
}
