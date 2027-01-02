use super::*;
use kandelo_shared::mode::S_IFDIR;

const NOW: Time = (900, 5);

fn native(ino: u64, mode: u32) -> WasmStat {
    WasmStat {
        st_dev: 77,
        st_ino: ino,
        st_mode: mode,
        st_uid: 0,
        st_gid: 0,
        st_atime_sec: 10,
        st_mtime_sec: 20,
        st_ctime_sec: 30,
        ..super::super::zero_stat()
    }
}

fn mode(stat: WasmStat) -> u32 {
    present(stat).st_mode & PERMISSION_BITS
}

#[test]
fn what_no_guest_changed_is_what_the_host_reports() {
    let file = native(1, S_IFREG | 0o640);
    let seen = present(file);
    assert_eq!((seen.st_mode, seen.st_uid, seen.st_ctime_sec), (S_IFREG | 0o640, 0, 30));
    assert!(is_empty());
}

#[test]
fn devices_get_numbers_of_the_kernels_own() {
    let on = |dev| present(WasmStat { st_dev: dev, ..native(1, S_IFREG) }).st_dev;
    let first = on(0xffff_ffff_0000);
    assert_eq!(first, HOST_DEV_BASE);
    assert_eq!(on(5), HOST_DEV_BASE + 1);
    assert_eq!(on(0xffff_ffff_0000), first);

    // The same inode number on another device is another file.
    set_mode(&native(1, S_IFREG | 0o600), 0o755, true, NOW);
    assert_eq!(mode(WasmStat { st_dev: 5, ..native(1, S_IFREG | 0o600) }), 0o600);
}

#[test]
fn a_new_file_has_the_mode_and_owner_of_the_guest_that_made_it() {
    let file = native(1, S_IFREG | 0o600);
    // The host may give the number of a removed file to a new one.
    set_mode(&file, 0o4711, false, NOW);
    created(&file, S_IFREG | 0o751, 1000, 1001);
    let seen = present(file);
    assert_eq!((seen.st_mode, seen.st_uid, seen.st_gid), (S_IFREG | 0o751, 1000, 1001));
    assert_eq!(seen.st_ctime_sec, 30, "it changed when the host made it");
}

#[test]
fn a_new_owner_or_new_contents_clear_the_set_id_bits_of_a_file_only() {
    let file = native(1, S_IFREG | 0o600);
    let dev = present(file).st_dev;
    set_mode(&file, 0o6755, true, NOW);
    set_owner(&file, 1, 2, true, NOW);
    assert_eq!(mode(file), 0o755);
    set_mode(&file, 0o6600, true, NOW);
    content_changed(dev, 1);
    assert_eq!(mode(file), 0o600);

    let directory = native(2, S_IFDIR | 0o700);
    set_mode(&directory, 0o6770, true, NOW);
    set_owner(&directory, 1, 2, true, NOW);
    assert_eq!(mode(directory), 0o6770);

    // Bits the host's own file has can be cleared too, once a guest saw it.
    let host_made = native(3, S_IFREG | 0o4755);
    assert_eq!(mode(host_made), 0o4755);
    content_changed(dev, 3);
    assert_eq!(mode(host_made), 0o755);
    content_changed(dev, 99);
}

#[test]
fn a_status_change_the_host_did_not_record_has_the_kernels_time() {
    let file = native(1, S_IFREG | 0o600);
    set_mode(&file, 0o644, false, NOW);
    let seen = present(file);
    assert_eq!((seen.st_ctime_sec, seen.st_ctime_nsec), NOW);
    // Never before a later change on the host.
    let later = WasmStat { st_ctime_sec: 1000, ..file };
    assert_eq!(present(later).st_ctime_sec, 1000);

    set_mode(&native(2, S_IFREG | 0o600), 0o644, true, NOW);
    assert_eq!(present(native(2, S_IFREG | 0o600)).st_ctime_sec, 30);
}

#[test]
fn times_a_guest_set_hold_until_the_file_is_used_or_changed() {
    let access = (-5, 123_456_789);
    let modification = (7, 1);
    let times = |stat: WasmStat| {
        let seen = present(stat);
        (accessed(&seen), modified(&seen))
    };
    // The host kept whole milliseconds and moved the change time.
    let file = WasmStat { st_ctime_sec: 40, ..native(1, S_IFREG | 0o600) };
    set_times(&file, access, modification);
    assert_eq!(times(file), (access, modification));

    // A guest chmod moves the change time and changes no other time.
    let after_chmod = WasmStat { st_ctime_sec: 41, ..file };
    set_mode(&after_chmod, 0o644, true, NOW);
    assert_eq!(times(after_chmod), (access, modification));

    // Reading the file moves its access time alone.
    let after_read = WasmStat { st_atime_sec: 50, ..after_chmod };
    assert_eq!(times(after_read), ((50, 0), modification));

    // Writing it, by anybody, moves the change time.
    let after_write = WasmStat { st_mtime_sec: 60, st_ctime_sec: 60, ..after_read };
    assert_eq!(times(after_write), ((50, 0), (60, 0)));
    assert_eq!(times(after_chmod).1, (20, 0), "they do not come back");
}

#[test]
fn a_file_without_a_name_is_forgotten() {
    let file = native(1, S_IFREG | 0o600);
    set_owner(&file, 5, 6, true, NOW);
    forget_name(&file);
    assert_eq!(present(file).st_uid, 0);
    assert!(is_empty());
}

#[test]
fn an_open_file_without_a_name_keeps_what_guests_set_until_its_last_close() {
    let file = native(1, S_IFREG | 0o600);
    present_open(7, file);
    present_open(8, file);
    set_mode(&file, 0o751, true, NOW);
    forget_name(&file);
    assert_eq!(mode(file), 0o751);
    closed(7);
    set_mode(&file, 0o640, true, NOW);
    assert_eq!(mode(file), 0o640);
    closed(8);
    assert!(is_empty());

    // Closing a file that has a name changes nothing.
    present_open(7, file);
    set_mode(&file, 0o751, true, NOW);
    closed(7);
    assert_eq!(mode(file), 0o751);
}
