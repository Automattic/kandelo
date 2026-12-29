use core::cell::UnsafeCell;

use crate::lock::OfdId;
use wasm_posix_shared::Errno;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MasterHolder {
    /// The process that became master, which embedders show as the owner of
    /// the display. 0 once it has ended while another one holds its file.
    pub pid: u32,
    pub ofd_id: OfdId,
}

struct GlobalMaster(UnsafeCell<Option<MasterHolder>>);

unsafe impl Sync for GlobalMaster {}

static MASTER: GlobalMaster = GlobalMaster(UnsafeCell::new(None));

fn with_master<R>(f: impl FnOnce(&mut Option<MasterHolder>) -> R) -> R {
    f(unsafe { &mut *MASTER.0.get() })
}

/// Return whether a new file became master. Another alias of the same file
/// succeeds without replacing its presentation owner with the caller's PID.
pub fn try_set_master(pid: u32, ofd_id: OfdId) -> Result<bool, Errno> {
    let changed = with_master(|master| {
        if let Some(holder) = *master {
            return if holder.ofd_id == ofd_id { Ok(false) } else { Err(Errno::EBUSY) };
        }
        if ofd_id.0 == 0 { return Err(Errno::EINVAL); }
        *master = Some(MasterHolder { pid, ofd_id });
        Ok(true)
    })?;
    if changed { super::note_display_status(); }
    Ok(changed)
}

pub fn drop_master(ofd_id: OfdId) -> Option<MasterHolder> {
    let dropped = with_master(|master| match *master {
        // Plane state (the cursor included) is device state on Linux:
        // dropping master leaves it for the next master.
        Some(holder) if holder.ofd_id == ofd_id => master.take(),
        _ => None,
    });
    if dropped.is_some() { super::note_display_status(); }
    dropped
}

/// Process `pid` ended. The file it became master with stays master as long
/// as another process holds it, but nobody shows `pid` as the owner anymore.
pub fn process_ended(pid: u32) {
    let shown = with_master(|master| master.as_mut()
        .filter(|holder| holder.pid == pid).map(|holder| holder.pid = 0).is_some());
    if shown { super::note_display_status(); }
}

pub fn current() -> Option<MasterHolder> {
    with_master(|m| *m)
}

#[cfg(test)]
pub fn lock_for_test() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_master(|m| *m = None);
    // Device plane state outlives a master; each test starts without one.
    super::kms::clear_cursor_plane_for_test();
    g
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_file_becomes_master() {
        let _guard = lock_for_test();
        assert_eq!(try_set_master(1, OfdId(5)), Ok(true));
        let grant = current().unwrap();
        assert_eq!(grant.pid, 1);
        assert_eq!(grant.ofd_id, OfdId(5));
    }

    #[test]
    fn inherited_file_keeps_its_master_and_presentation_owner() {
        let _guard = lock_for_test();
        try_set_master(1, OfdId(5)).unwrap();
        assert_eq!(try_set_master(2, OfdId(5)), Ok(false));
        assert_eq!(current().unwrap().pid, 1);
    }

    #[test]
    fn distinct_file_is_busy_even_for_the_same_process_or_reused_slot() {
        let _guard = lock_for_test();
        try_set_master(1, OfdId(5)).unwrap();
        assert_eq!(try_set_master(2, OfdId(6)), Err(Errno::EBUSY));
        assert_eq!(try_set_master(1, OfdId(6)), Err(Errno::EBUSY));
    }

    #[test]
    fn only_the_exact_master_file_can_release_authority() {
        let _guard = lock_for_test();
        try_set_master(1, OfdId(5)).unwrap();
        assert!(drop_master(OfdId(6)).is_none());
        assert!(current().is_some());
        assert!(drop_master(OfdId(5)).is_some());
        assert!(current().is_none());
    }
    #[test]
    fn the_shown_owner_ends_with_its_process_and_the_grant_with_its_file() {
        use wasm_posix_shared::device_notice_wire::KIND_DISPLAY_STATUS;
        let _guard = lock_for_test();
        // How often the host heard of a change since the last look.
        let notices = || crate::device_notice::take(usize::MAX).iter()
            .filter(|notice| (notice.kind, notice.id) == (KIND_DISPLAY_STATUS, crate::dri::kms::CRTC_ID)).count();
        try_set_master(1, OfdId(5)).unwrap();
        assert_eq!(notices(), 1);
        try_set_master(2, OfdId(5)).unwrap();
        process_ended(2);
        assert!(drop_master(OfdId(6)).is_none());
        assert_eq!((notices(), current().unwrap().pid), (0, 1), "nothing changed");
        process_ended(1);
        assert_eq!((notices(), current()), (1, Some(MasterHolder { pid: 0, ofd_id: OfdId(5) })));
        drop_master(OfdId(5)).unwrap();
        assert_eq!(notices(), 1);
        try_set_master(2, OfdId(5)).unwrap();
        assert_eq!((notices(), current().unwrap().pid), (1, 2));
    }

}
