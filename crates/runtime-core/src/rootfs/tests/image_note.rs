//! Which files a computer changed since it was made of its image.
use super::kifs_image::{memory, stage};
use super::*;
use crate::kifs_v3::{DEFAULT_VOLUME_BLOCKS, KifsVolume};

const COMPUTER: [u8; 32] = [9; 32];
/// The image has files from two instants, as one that a person exported.
const IMAGE: i64 = 2_000_000_000;

fn image() -> Vec<u8> {
    begin_image();
    set_now(0, 0);
    mkdir(b"/etc", 0o755, 0, 0).unwrap();
    mkdir(b"/etc/deep", 0o755, 0, 0).unwrap();
    for name in [&b"/etc/kept"[..], b"/etc/written", b"/etc/mode", b"/etc/linked", b"/etc/deep/kept"] {
        write_file_at(name, 0, b"image", 0o644, true, no_bytes()).unwrap();
    }
    set_now(IMAGE, 5);
    mkdir(b"/moved", 0o755, 0, 0).unwrap();
    mkdir(b"/moved/deep", 0o755, 0, 0).unwrap();
    write_file_at(b"/moved/deep/kept", 0, b"image", 0o644, true, no_bytes()).unwrap();
    stage()
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Unsaved,
    Saved,
    /// Its disk is from before a disk had a note.
    Old,
}

type Disk = (SharedJournalStorage, SharedJournalStorage);

fn start(image: &[u8], kind: Kind) -> Option<Disk> {
    check_image(image.len() as u64, image_host(image)).unwrap();
    let (volume, journal) = (memory(), memory());
    match kind {
        Kind::Unsaved => {
            mount_image_in_memory(Box::new(SharedJournalStorage(Arc::new(Mutex::new(image.to_vec()))))).unwrap();
            return None;
        }
        Kind::Saved => install_image(volume.clone(), journal.clone(), COMPUTER, image_host(image)).unwrap(),
        Kind::Old => {
            *volume.0.lock() = image.to_vec();
            let mut disk = KifsVolume::open(volume.clone(), crate::image_reader::IMAGE_IDENTITY).unwrap();
            crate::rootfs::kifs_install::adopt_as(&mut disk, COMPUTER, DEFAULT_VOLUME_BLOCKS, &[], None).unwrap();
            let binding = crate::kifs_v3::redo_journal::checkpoint_identity(&disk);
            crate::kifs_v3::redo_journal::RedoJournal::create(journal.clone(), binding).unwrap();
        }
    }
    let disk = (volume, journal);
    mount(&disk);
    Some(disk)
}

fn mount((volume, journal): &Disk) {
    mount_kifs_v3_journaled(Box::new(volume.clone()), Box::new(journal.clone()), COMPUTER, false).unwrap();
}

/// Every name that is not as the image had it, in order.
fn changed(created: Option<(i64, u32)>) -> Vec<String> {
    let mut names = Vec::new();
    let mut directories = vec![b"/".to_vec()];
    while let Some(directory) = directories.pop() {
        let until = unchanged_until(lstat(&directory).unwrap().st_ino, created).unwrap();
        let handle = opendir(&directory).unwrap();
        let mut name = [0; 256];
        while let Some((_, _, length)) = readdir(handle, &mut name).unwrap() {
            if matches!(&name[..length], b"." | b"..") {
                continue;
            }
            let mut path = directory.clone();
            if path.len() > 1 {
                path.push(b'/');
            }
            path.extend_from_slice(&name[..length]);
            let stat = lstat(&path).unwrap();
            if until.is_none_or(|until| (stat.st_ctime_sec, stat.st_ctime_nsec) > until) {
                names.push(String::from_utf8(path.clone()).unwrap());
            }
            if stat.st_mode & S_IFMT == S_IFDIR {
                directories.push(path);
            }
        }
        closedir(handle).unwrap();
    }
    names.sort();
    names
}

const CHANGED: [&str; 10] = [
    "/at",
    "/at/deep",
    "/at/deep/kept",
    "/etc",
    "/etc/linked",
    "/etc/mode",
    "/etc/new",
    "/etc/written",
    "/made",
    "/name",
];

fn change_files() {
    write_file_at(b"/etc/written", 0, b"mine!", 0o644, false, no_bytes()).unwrap();
    write_file_at(b"/etc/new", 0, b"mine", 0o644, true, no_bytes()).unwrap();
    chmod(b"/etc/mode", 0o600).unwrap();
    link(b"/etc/linked", b"/name").unwrap();
    // Its entries keep their change times.
    rename(b"/moved", b"/at").unwrap();
    // The new mode of a directory changes nothing in it.
    chmod(b"/etc", 0o700).unwrap();
    // A name that is gone is not reported, and neither is a file that moved
    // twice, more than once.
    mkdir(b"/first", 0o755, 0, 0).unwrap();
    rename(b"/first", b"/made").unwrap();
    write_file_at(b"/gone", 0, b"", 0o644, true, no_bytes()).unwrap();
    unlink(b"/gone").unwrap();
}

/// A clock that is behind the image must not hide a change.
#[test]
fn a_computer_knows_what_it_changed() {
    let _guard = TestGuard::acquire();
    let image = image();
    for clock in [IMAGE + 100, IMAGE, 7] {
        for kind in [Kind::Unsaved, Kind::Saved] {
            let context = format!("{kind:?}, clock {clock}");
            set_now(clock, 0);
            let disk = start(&image, kind);
            assert!(changed(None).is_empty(), "{context}: {:?}", changed(None));
            set_now(clock, 0);
            change_files();
            assert_eq!(changed(None), CHANGED, "{context}");
            let Some(disk) = disk else { continue };
            sync_persistence().unwrap();
            mount(&disk);
            assert_eq!(changed(None), CHANGED, "{context}, after a restart");
            let next = [8; 32];
            let (volume, journal) = (memory(), memory());
            rotate_kifs_v3_journal(Box::new(volume.clone()), Box::new(journal.clone()), next, |_| Ok(())).unwrap();
            assert_eq!(changed(None), CHANGED, "{context}, after a compaction");
            mount_kifs_v3_journaled(Box::new(volume), Box::new(journal), next, false).unwrap();
            assert_eq!(changed(None), CHANGED, "{context}, after both");
        }
    }
}

#[test]
fn new_times_from_a_program_do_not_hide_a_change() {
    let _guard = TestGuard::acquire();
    let image = image();
    start(&image, Kind::Unsaved);
    utimensat(b"/etc/kept", 1, 0, 2, 0, 3, 0).unwrap();
    let stat = lstat(b"/etc/kept").unwrap();
    assert_eq!((stat.st_atime_sec, stat.st_mtime_sec), (1, 2));
    assert_eq!((stat.st_ctime_sec, stat.st_ctime_nsec), (IMAGE, 6));
    assert_eq!(changed(None), ["/etc/kept"]);
}

/// Only the change time has to be after the image. `make` compares the others.
#[test]
fn a_clock_behind_the_image_still_moves_the_other_times() {
    let _guard = TestGuard::acquire();
    let image = image();
    for kind in [Kind::Unsaved, Kind::Saved] {
        start(&image, kind);
        let modified = |path: &[u8]| {
            let stat = lstat(path).unwrap();
            assert!((stat.st_ctime_sec, stat.st_ctime_nsec) > (IMAGE, 5), "{kind:?}");
            stat.st_mtime_sec
        };
        set_now(100, 0);
        write_file_at(b"/etc/written", 0, b"one", 0o644, false, no_bytes()).unwrap();
        assert_eq!(modified(b"/etc/written"), 100);
        set_now(200, 0);
        write_file_at(b"/etc/written", 0, b"two", 0o644, false, no_bytes()).unwrap();
        write_file_at(b"/etc/new", 0, b"new", 0o644, true, no_bytes()).unwrap();
        assert_eq!([b"/etc/written" as &[u8], b"/etc/new", b"/etc"].map(modified), [200; 3]);
        set_now(300, 0);
        let handle = open(b"/etc/written", O_RDWR, 0, 0, 0).unwrap();
        truncate_handle(handle, 1, no_bytes()).unwrap();
        release_handle(handle);
        unlink(b"/etc/new").unwrap();
        assert_eq!([b"/etc/written" as &[u8], b"/etc"].map(modified), [300; 2]);
    }
}

/// Without a note, the page says when the computer was made.
#[test]
fn a_disk_from_before_the_note_lists_no_less() {
    let _guard = TestGuard::acquire();
    let image = image();
    let created = Some((IMAGE + 50, 0));
    let disk = start(&image, Kind::Old).unwrap();
    assert!(changed(created).is_empty());
    // Files later than any image of ours.
    assert_eq!(changed(None), ["/moved", "/moved/deep", "/moved/deep/kept"]);
    set_now(IMAGE + 100, 0);
    change_files();
    // The time of a directory that moved no longer tells that it did.
    write_file_at(b"/at/deep/new", 0, b"", 0o644, true, no_bytes()).unwrap();
    let mut expected = CHANGED.to_vec();
    expected.push("/at/deep/new");
    expected.sort();
    assert_eq!(changed(created), expected);
    // Nothing tells a new mode from a new name, so everything in it counts.
    chmod(b"/etc/deep", 0o700).unwrap();
    expected.extend(["/etc/deep", "/etc/deep/kept"]);
    expected.sort();
    assert_eq!(changed(created), expected);
    sync_persistence().unwrap();
    mount(&disk);
    assert_eq!(changed(created), expected);
}

/// The note and the marks are about this computer. The next one starts anew.
#[test]
fn an_image_of_a_computer_has_a_note_of_its_own() {
    let _guard = TestGuard::acquire();
    let image = image();
    for kind in [Kind::Unsaved, Kind::Saved] {
        start(&image, kind);
        set_now(IMAGE + 100, 0);
        change_files();
        let copy = stage_copy();
        for kind in [Kind::Unsaved, Kind::Saved] {
            start(&copy, kind);
            assert!(changed(None).is_empty(), "{kind:?}");
            write_file_at(b"/at/deep/kept", 0, b"again", 0o644, false, no_bytes()).unwrap();
            assert_eq!(changed(None), ["/at/deep/kept"], "{kind:?}");
        }
    }
}

fn stage_copy() -> Vec<u8> {
    let copy = memory();
    export_volume(copy.clone(), None).unwrap();
    let copy = copy.0.lock().clone();
    copy
}

/// A mount needs directories that nobody made.
#[test]
fn directories_for_mounts_are_no_changes() {
    let _guard = TestGuard::acquire();
    let image = image();
    for kind in [Kind::Unsaved, Kind::Saved] {
        start(&image, kind);
        set_now(IMAGE + 100, 0);
        set_foreign_prefixes(b"/home/me/shared\0/etc/deep/other\0");
        assert_eq!(lstat(b"/home/me").unwrap().st_mode & S_IFMT, S_IFDIR);
        assert!(changed(None).is_empty(), "{kind:?}: {:?}", changed(None));
        // The clock is as before.
        mkdir(b"/home/mine", 0o755, 0, 0).unwrap();
        assert_eq!(lstat(b"/home/mine").unwrap().st_ctime_sec, IMAGE + 100);
        assert_eq!(changed(None), ["/home", "/home/mine"], "{kind:?}");
        set_foreign_prefixes(b"");
    }
}
