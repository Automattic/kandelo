//! Images built on a disk.
use super::kifs_image::{declare_sealed_archives, describe, export, load, memory};
use super::*;

/// Files made as the builders make them.
fn make_files() {
    mkdir(b"/dir", 0o1777, 7, 8).unwrap();
    mkdir(b"/dir/sub", 0o750, 0, 0).unwrap();
    let dense: Vec<u8> = (0..70_000u32).map(|byte| (byte % 251) as u8).collect();
    write_file_at(b"/dir/dense", 0, &dense, 0o4755, true, no_bytes()).unwrap();
    chown(b"/dir/dense", 3, 4, false).unwrap();
    write_file_at(b"/dir/empty", 0, b"", 0o600, true, no_bytes()).unwrap();
    write_file_at(b"/dir/sub/small", 0, b"small", 0o444, true, no_bytes()).unwrap();
    write_file_at(b"/dir/sub/small", 0, b"other", 0o440, true, no_bytes()).unwrap();
    write_file_at(b"/gone", 0, b"gone", 0o644, true, no_bytes()).unwrap();
    unlink(b"/gone").unwrap();
    link(b"/dir/dense", b"/dir/sub/alias").unwrap();
    symlink(b"../dir/dense", b"/link", 1, 2).unwrap();
    symlink(&[b'x'; 1300], b"/long-link", 0, 0).unwrap();
    rename(b"/dir/sub", b"/moved").unwrap();
    chmod(b"/moved", 0o711).unwrap();
    mknod_special(b"/fifo", 0o622, 0, 0, S_IFIFO).unwrap();
}

/// Files whose bytes are elsewhere, at an address and in archives.
fn make_deferred_files() {
    let lazy = |path: &[u8], archive, source: &[u8], uri: &[u8], digest: &[u8], payload: &[u8]| {
        insert_lazy_file(path, archive, source, 777, 0o4755, 5, 6, uri, digest, payload).unwrap();
    };
    let long = [b"https://example.invalid/", &[b'a'; 900][..]].concat();
    lazy(b"/moved/big", 0, b"", &long, &[7; 32], b"payload");
    declare_archive(3, 9999).unwrap();
    set_archive_source(3, b"https://example.invalid/tools.zip", &[8; 32]).unwrap();
    lazy(b"/moved/member", 3, b"bin/member", b"", b"", b"");
    link(b"/moved/member", b"/moved/member-link").unwrap();
    declare_archive(9, 1).unwrap();
}

fn options(time: Option<u64>, capacity: u64) {
    let metadata = alloc::format!(r#"{{"version":1,"kernelAbi":{}}}"#, wasm_posix_shared::ABI_VERSION);
    set_image_options(capacity, time, metadata.as_bytes()).unwrap();
}

/// An empty image on a disk.
fn begin() {
    reset();
    set_now(1_700_000_000, 0);
    build_image(Box::new(memory()), 0o755, 0, 0).unwrap();
}

fn inventory() -> Vec<u8> {
    let mut bytes = vec![0; serialize_lazy_entries(None).unwrap()];
    serialize_lazy_entries(Some(&mut bytes)).unwrap();
    bytes
}

/// Two builds of the same files give the same bytes, and a computer that starts
/// from them has the files.
#[test]
fn an_image_has_the_files_that_were_made() {
    let _guard = TestGuard::acquire();
    for (time, capacity) in [(Some(1_234), 64 << 20), (None, 64 << 20), (Some(0), 4096)] {
        let build = || {
            begin();
            make_files();
            make_deferred_files();
            declare_sealed_archives();
            unlink(b"/docs").unwrap();
            options(time, capacity);
            let free = check_export_headroom(&crate::image_policy::Headroom {
                minimum_free_bytes: 1, minimum_free_inodes: 1,
            }).unwrap().free_bytes;
            (free, inventory(), export(None))
        };
        let first = build();
        let paths = [&b"/dir"[..], b"/dir/dense", b"/dir/empty", b"/moved", b"/moved/small", b"/moved/big",
            b"/moved/member", b"/link", b"/long-link", b"/fifo"];
        let made = paths.map(describe);
        assert!(build() == first, "time {time:?}, capacity {capacity}");
        load(&first.2).unwrap();
        if time.is_none() {
            assert_eq!(paths.map(describe), made);
        }
        assert_eq!(lstat(b"/dir/dense").unwrap().st_nlink, 2);
        assert_eq!(lstat(b"/gone").unwrap_err(), Errno::ENOENT);
        let mut bytes = vec![0; 70_000];
        assert_eq!(read_file_at(b"/moved/alias", 0, &mut bytes, no_bytes()), Ok(70_000));
        assert!(bytes.iter().enumerate().all(|(at, byte)| *byte == (at % 251) as u8));
        look_into(&first.2).unwrap();
        // Archive 9 has no files.
        assert_eq!(archive_payloads().unwrap().len(), 3);
    }
}

#[test]
fn an_image_built_from_another_has_its_files_and_the_changes() {
    let _guard = TestGuard::acquire();
    begin();
    make_files();
    make_deferred_files();
    declare_sealed_archives();
    options(Some(5), 64 << 20);
    let unchanged = [&b"/moved/member"[..], b"/link", b"/dir/empty", b"/fifo"];
    let base = export(None);
    look_into(&base).unwrap();
    let before = unchanged.map(describe);
    let base = SharedJournalStorage(Arc::new(Mutex::new(base)));
    let (disk, bytes_before) = (memory(), base.0.lock().clone());
    build_from_image(Box::new(disk.clone()), Box::new(base.clone())).unwrap();
    assert_eq!(image_capacity_bytes(), Some(64 << 20));
    assert_eq!(archive_payloads().unwrap().len(), 3);
    write_file_at(b"/dir/dense", 100, b"changed", 0o755, false, no_bytes()).unwrap();
    write_file_at(b"/new", 0, &[5; 5000], 0o644, true, no_bytes()).unwrap();
    // A file from elsewhere is replaced, in the same inode and in a new one.
    write_file_at(b"/moved/big", 0, b"here", 0o755, true, no_bytes()).unwrap();
    assert!(!lazy_info(b"/moved/big").unwrap().0);
    unlink(b"/tools").unwrap();
    write_file_at(b"/tools", 0, b"tools", 0o755, true, no_bytes()).unwrap();
    unlink(b"/long-link").unwrap();
    assert_eq!(lazy_member_source(b"/moved/member"), Ok((3, b"bin/member".to_vec())));
    declare_archive(20, 5).unwrap();
    insert_lazy_file(b"/later", 20, b"later", 5, 0o644, 0, 0, b"", b"", b"").unwrap();
    set_export_timestamp(None).unwrap();
    let paths = [&b"/dir/dense"[..], b"/new", b"/moved/big", b"/tools", b"/later"];
    let (changed, deferred, image) = (paths.map(describe), inventory(), export(None));
    assert!(*base.0.lock() == bytes_before);
    assert!(disk.0.lock().len() < bytes_before.len(), "only the changes are on the disk");

    // Nothing but the image is needed to look into it.
    assert_eq!(look_into(&image), load(&image));
    look_into(&image).unwrap();
    assert!(inventory() == deferred);
    assert_eq!(paths.map(describe), changed);
    assert_eq!(unchanged.map(describe), before);
    assert_eq!(lstat(b"/long-link").unwrap_err(), Errno::ENOENT);
    for (path, at, expected) in [
        (&b"/dir/dense"[..], 100, &b"changed"[..]),
        (b"/moved/big", 0, b"here"),
        (b"/tools", 0, b"tools"),
        (b"/new", 4995, &[5; 5]),
    ] {
        let mut bytes = vec![0; expected.len()];
        assert_eq!(read_file_at(path, at, &mut bytes, no_bytes()), Ok(expected.len()));
        assert_eq!(bytes, expected);
    }
}

#[test]
fn what_is_said_about_a_deferred_file_can_change() {
    let _guard = TestGuard::acquire();
    begin();
    insert_lazy_file(b"/lazy", 0, b"", 5, 0o644, 0, 0, b"first", b"", b"").unwrap();
    set_deferred_source(b"/lazy", b"second", &[9; 32]).unwrap();
    set_deferred_payload(b"/lazy", b"more").unwrap();
    assert_eq!(deferred_source(b"/lazy"), Ok((b"second".to_vec(), [9; 32])));
    assert_eq!(set_deferred_source(b"/none", b"x", &[9; 32]), Err(Errno::ENOENT));
    let taken = insert_lazy_file(b"/lazy", 0, b"", 5, 0o644, 0, 0, b"x", b"", b"");
    assert_eq!(taken, Err(Errno::EEXIST));
}

#[test]
fn a_hole_in_a_file_stays_a_hole() {
    let _guard = TestGuard::acquire();
    begin();
    write_file_at(b"/sparse", 9000, b"end", 0o644, false, no_bytes()).unwrap();
    load(&export(None)).unwrap();
    assert_eq!(lstat(b"/sparse").unwrap().st_blocks, 8);
}

/// The list of files stays on the disk, and so do the contents.
#[test]
fn building_on_a_disk_takes_no_memory_for_each_file() {
    let _guard = TestGuard::acquire();
    begin();
    for number in 0..5000 {
        let name = alloc::format!("/file-with-a-long-name-{number}");
        write_file_at(name.as_bytes(), 0, &[1; 3000], 0o644, true, no_bytes()).unwrap();
    }
    assert!(metadata_budget_usage().0 < 16 * 1024, "{:?}", metadata_budget_usage());
    assert!(io_budget_usage().0 < 4 << 20, "{:?}", io_budget_usage());
}
