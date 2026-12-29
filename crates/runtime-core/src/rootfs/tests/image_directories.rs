//! A directory of the `/` image is read when something first looks in it.
use super::kifs_image::describe;
use super::*;

/// The files and directories in memory.
fn in_memory() -> usize {
    ROOTFS.with(|state| state.inodes.iter().flatten().count())
}

fn unread() -> usize {
    ROOTFS.with(|state| {
        let unread = |inode: &&Inode| matches!(inode.kind, InodeKind::ImageDirectory { .. });
        state.inodes.iter().flatten().filter(unread).count()
    })
}

/// `/a` and `/b` hold ten files each. `/a/shared` and `/b/deep/alias` are one
/// file.
fn two_directories() -> Vec<u8> {
    let mut image = ImageBuilder::new();
    let a = image.mkdir(ImageBuilder::ROOT, b"a", 0o755);
    let b = image.mkdir(ImageBuilder::ROOT, b"b", 0o700);
    for directory in [a, b] {
        for index in 0..10u8 {
            image.file(directory, &[b'f', b'0' + index], 0o644, &[index]);
        }
    }
    let shared = image.file(a, b"shared", 0o640, b"shared bytes");
    let deep = image.mkdir(b, b"deep", 0o755);
    image.link(deep, b"alias", shared);
    image.symlink(b, b"to-a", b"../a");
    image.mkdir(ImageBuilder::ROOT, b"empty", 0o755);
    image.finish()
}

fn load(image: &[u8]) {
    load_image(image.len() as u64, image_host(image)).unwrap();
}

#[test]
fn a_path_brings_only_its_own_directories_into_memory() {
    let _guard = TestGuard::acquire();
    let image = two_directories();
    load(&image);
    // The kernel looked in `/`, which holds `a`, `b` and `empty`.
    assert_eq!((in_memory(), unread()), (4, 2));

    // What `stat` says of a directory that was not read is what it says later.
    let before = lstat(b"/b").unwrap();
    let described = describe(b"/b");
    assert_eq!(
        (before.st_mode, before.st_size, before.st_nlink),
        (S_IFDIR | 0o700, 12, 3)
    );
    assert_eq!((in_memory(), unread()), (4, 2));
    assert_eq!(lstat(b"/a/f3").unwrap().st_size, 1);
    assert_eq!((in_memory(), unread()), (15, 1));
    assert_eq!(lstat(b"/a/none").unwrap_err(), Errno::ENOENT);
    assert_eq!(lstat(b"/a/f3/x").unwrap_err(), Errno::ENOTDIR);

    let mut names = Vec::new();
    let handle = opendir(b"/b").unwrap();
    let mut name = [0; 255];
    while let Some((_, _, length)) = readdir(handle, &mut name).unwrap() {
        names.push(name[..length].to_vec());
    }
    closedir(handle).unwrap();
    assert_eq!(names.len(), 12);
    assert_eq!(describe(b"/b"), described);
}

#[test]
fn a_directory_read_that_fails_changes_nothing() {
    let _guard = TestGuard::acquire();
    let image = two_directories();
    load(&image);
    lstat(b"/a").unwrap();
    let used = metadata_budget_usage().0;

    // No memory: not for the first file, and then for one more each time.
    for room in (0..).step_by(300) {
        set_metadata_budget_bytes(used + room).unwrap();
        match lstat(b"/a/shared") {
            Err(error) => assert_eq!(error, Errno::ENOMEM),
            Ok(stat) => {
                assert!(room > 1_000, "{room}");
                assert_eq!(stat.st_nlink, 2);
                break;
            }
        }
        assert_eq!((in_memory(), unread()), (4, 2), "{room}");
    }
    set_metadata_budget_bytes(crate::metadata_budget::DEFAULT_ROOTFS_METADATA_BYTES).unwrap();

    // The failed reads left no trace of the file with two names either.
    assert_eq!(describe(b"/b/deep/alias"), describe(b"/a/shared"));
}

#[test]
fn names_of_one_file_find_each_other_whenever_they_are_read() {
    let _guard = TestGuard::acquire();
    let image = two_directories();
    load(&image);
    let bytes = |path: &[u8]| {
        let mut bytes = [0; 16];
        let count = read_file_at(path, 0, &mut bytes, image_host(&image)).unwrap();
        bytes[..count].to_vec()
    };
    // Change the file and drop the name it was found by. The other name was
    // never read, and keeps it alive.
    write_file_at(b"/a/shared", 0, b"changed", 0o640, true, &mut no_bytes()).unwrap();
    let number = lstat(b"/a/shared").unwrap().st_ino;
    unlink(b"/a/shared").unwrap();
    let alias = lstat(b"/b/deep/alias").unwrap();
    assert_eq!((alias.st_ino, alias.st_nlink), (number, 1));
    assert_eq!(bytes(b"/b/deep/alias"), b"changed");
    unlink(b"/b/deep/alias").unwrap();
    assert_eq!(lstat(b"/b/deep/alias").unwrap_err(), Errno::ENOENT);

    // A file that takes its place in memory is not mistaken for it.
    let handle = open(b"/a/new", O_CREAT | O_WRONLY, 0o600, 0, 0).unwrap();
    release_handle(handle);
    ROOTFS.with(|state| assert!(state.image_tree.as_mut().unwrap().is_unlinked(number)));
}

#[test]
fn an_unread_directory_moves_and_is_never_taken_for_an_empty_one() {
    let _guard = TestGuard::acquire();
    let image = two_directories();
    load(&image);
    assert_eq!(rmdir(b"/b"), Err(Errno::ENOTEMPTY));
    assert_eq!(rename(b"/empty", b"/b"), Err(Errno::ENOTEMPTY));
    assert_eq!(unread(), 2);
    rename(b"/b", b"/a/moved").unwrap();
    assert_eq!(unread(), 1, "a move does not look inside");
    assert_eq!(lstat(b"/a/moved/deep").unwrap().st_nlink, 2);
    assert_eq!(
        (
            lstat(b"/").unwrap().st_nlink,
            lstat(b"/a").unwrap().st_nlink
        ),
        (4, 3)
    );
    rmdir(b"/empty").unwrap();
}

#[test]
fn files_of_a_directory_moved_into_var_log_count_there_once_read() {
    let _guard = TestGuard::acquire();
    let image = two_directories();
    load(&image);
    mkdir(b"/var", 0o755, 0, 0).unwrap();
    mkdir(b"/var/log", 0o755, 0, 0).unwrap();
    rename(b"/b", b"/var/log/b").unwrap();
    assert_eq!(unread(), 2, "a move does not look inside");
    lstat(b"/var/log/b/f1").unwrap();
    let marked = |path| {
        let index = walk_to_inode(path).unwrap();
        ROOTFS.with(|state| state.get(index).unwrap().in_var_log)
    };
    assert!(marked(b"/var/log/b/f1"));
    assert!(marked(b"/var/log/b/deep/alias"));
    assert!(!marked(b"/a/f1"));
}

#[test]
fn a_fifo_deep_in_the_image_is_found_by_its_path() {
    let _guard = TestGuard::acquire();
    insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
    for directory in [&b"/x"[..], b"/x/y", b"/x/y/z", b"/x/other", b"/w"] {
        mkdir(directory, 0o755, 0, 0).unwrap();
        release_handle(
            open(
                &[directory, b"/file"].concat(),
                O_CREAT | O_WRONLY,
                0o600,
                0,
                0,
            )
            .unwrap(),
        );
    }
    mknod_special(b"/x/y/z/fifo", 0o600, 0, 0, S_IFIFO).unwrap();
    let image = exported(&mut no_bytes());
    load(&image);
    assert!(
        unsafe { crate::fifo::global_fifo_table() }
            .lookup(b"/x/y/z/fifo")
            .is_some()
    );
    assert_eq!(unread(), 2, "/x/other and /w");
}

fn read_everything() {
    ROOTFS.with(RootfsState::read_every_directory).unwrap();
}

#[test]
fn a_partly_read_tree_is_exported_whole() {
    let _guard = TestGuard::acquire();
    let image = two_directories();
    load(&image);
    read_everything();
    let whole = exported(image_host(&image));
    load(&image);
    assert_eq!(exported(image_host(&image)), whole);
    // `/b/deep` is read, and the other name of the file in it is not.
    lstat(b"/b/deep/alias").unwrap();
    let before = (in_memory(), unread());
    assert_eq!(exported(image_host(&image)), whole);
    assert_eq!((in_memory(), unread()), before, "an export reads no directory");
}

#[test]
fn changes_beside_unread_directories_are_exported() {
    let _guard = TestGuard::acquire();
    let mut image = ImageBuilder::new();
    image.archive(3, 8_000, b"used.zip", &[1; 32], b"");
    image.archive(4, 8_000, b"unused.zip", &[2; 32], b"");
    let mut directories = vec![];
    for name in [b"a", b"b", b"c"] {
        let directory = image.mkdir(ImageBuilder::ROOT, name, 0o755);
        let below = image.mkdir(directory, b"below", 0o700);
        image.file(below, b"file", 0o644, name);
        image.symlink(below, b"link", b"file");
        image.deferred(below, b"elsewhere", 0o644, 10, b"tool.wasm", &[2; 32]);
        image.member(below, b"member", 0o755, 42, 3, b"bin/member", &[3; 32]);
        directories.push((directory, below));
    }
    let gone = image.mkdir(ImageBuilder::ROOT, b"gone", 0o755);
    image.member(gone, b"last", 0o755, 42, 4, b"bin/last", &[3; 32]);
    let shared = image.file(directories[0].1, b"shared", 0o644, b"shared");
    image.link(directories[1].1, b"shared", shared);
    image.link(directories[2].1, b"shared", shared);
    let image = image.finish();

    let export = |look: fn()| {
        load(&image);
        ROOTFS.with(|state| state.export_timestamp_ms = Some(1_000));
        look();
        // `/a/below` goes elsewhere without a look at what is in it.
        rename(b"/a/below", b"/c/moved").unwrap();
        unlink(b"/b/below/shared").unwrap();
        unlink(b"/gone/last").unwrap();
        rmdir(b"/gone").unwrap();
        write_file_at(b"/b/below/file", 0, b"changed", 0o644, true, &mut no_bytes()).unwrap();
        release_handle(open(b"/a/new", O_CREAT | O_WRONLY, 0o600, 0, 0).unwrap());
        exported(image_host(&image))
    };
    let whole = export(read_everything);
    let partly = export(|| ());
    assert_eq!(unread(), 2, "/c/moved and /c/below");
    assert!(partly == whole);

    load(&partly);
    assert_eq!(lstat(b"/c/moved/shared").unwrap().st_nlink, 2);
    assert_eq!(lstat(b"/b/below/shared").unwrap_err(), Errno::ENOENT);
    assert_eq!(lstat(b"/gone").unwrap_err(), Errno::ENOENT);
    ROOTFS.with(|state| assert!(state.archives.keys().eq([&3])));
}

#[test]
fn download_sizes_are_known_for_files_nothing_looked_at() {
    let _guard = TestGuard::acquire();
    let mut image = ImageBuilder::new();
    image.archive(3, 8_000, b"archive.zip", &[1; 32], b"");
    let deep = image.mkdir(ImageBuilder::ROOT, b"deep", 0o755);
    image.deferred(deep, b"small", 0o644, 10, b"tool.wasm", &[2; 32]);
    image.deferred(deep, b"large", 0o644, 20, b"tool.wasm", &[2; 32]);
    image.member(deep, b"php", 0o755, 4_242, 3, b"usr/bin/php", &[3; 32]);
    let image = image.finish();
    load(&image);
    let limits = lazy_resource_limits().unwrap();
    let limits: Vec<_> = limits
        .iter()
        .map(|(uri, size)| (uri.to_vec(), *size))
        .collect();
    assert_eq!(
        limits,
        [
            (b"archive.zip".to_vec(), 8_000),
            (b"tool.wasm".to_vec(), 20)
        ]
    );
    assert_eq!(in_memory(), 2, "asking reads no directory");
    lstat(b"/deep/small").unwrap();
    let again = lazy_resource_limits().unwrap();
    assert!(
        again
            .iter()
            .map(|(uri, size)| (uri.to_vec(), *size))
            .eq(limits)
    );
}

fn drop_unchanged() {
    ROOTFS
        .with(super::super::kifs_image::drop_unchanged)
        .unwrap();
}

#[test]
fn a_walk_and_an_export_visit_more_files_than_fit() {
    let _guard = TestGuard::acquire();
    let mut image = ImageBuilder::new();
    for directory in 0..64u8 {
        let directory = image.mkdir(ImageBuilder::ROOT, &[b'd', b'0' + directory], 0o755);
        for file in 0..64u8 {
            image.file(directory, &[b'f', b'0' + file], 0o644, b"");
        }
    }
    let image = image.finish();
    load(&image);
    read_everything();
    let from_memory = exported(image_host(&image));
    load(&image);
    let used = metadata_budget_usage().0;
    let (_, limit) = metadata_budget_usage();
    set_metadata_budget_bytes(used + 1024 * 1024).unwrap();
    let visit = |make_room: fn()| {
        (0..64u8).try_for_each(|directory| {
            make_room();
            lstat(&[b'/', b'd', b'0' + directory, b'/', b'f', b'0']).map(|_| ())
        })
    };
    let whole = exported(image_host(&image));
    let twice = visit(make_room).and_then(|()| visit(make_room));
    let without = visit(|| {});
    set_metadata_budget_bytes(limit).unwrap();
    assert_eq!((twice, without), (Ok(()), Err(Errno::ENOMEM)));
    assert!(whole == from_memory);
}

#[test]
fn a_directory_leaves_memory_only_while_it_is_as_the_image_has_it() {
    let _guard = TestGuard::acquire();
    let image = two_directories();
    let visit = || {
        lstat(b"/a/f0").unwrap();
        lstat(b"/b/deep/alias").unwrap();
    };
    load(&image);
    visit();
    let described = [
        &b"/a"[..],
        b"/a/f3",
        b"/a/shared",
        b"/b/to-a",
        b"/b/deep/alias",
    ]
    .map(describe);
    assert_eq!(unread(), 0);
    drop_unchanged();
    // The file with two names stays.
    assert_eq!((in_memory(), unread()), (5, 2));
    assert_eq!(
        [
            &b"/a"[..],
            b"/a/f3",
            b"/a/shared",
            b"/b/to-a",
            b"/b/deep/alias"
        ]
        .map(describe),
        described
    );
    assert_eq!(
        lstat(b"/a/shared").unwrap().st_ino,
        lstat(b"/b/deep/alias").unwrap().st_ino
    );

    let keeps = |change: &dyn Fn(), check: &dyn Fn()| {
        load(&image);
        visit();
        change();
        drop_unchanged();
        assert_eq!(unread(), 1, "only /b leaves");
        check();
    };
    keeps(&|| chmod(b"/a/f1", 0o600).unwrap(), &|| {
        assert_eq!(lstat(b"/a/f1").unwrap().st_mode & 0o777, 0o600);
    });
    keeps(&|| unlink(b"/a/f1").unwrap(), &|| {
        assert_eq!(lstat(b"/a/f1").unwrap_err(), Errno::ENOENT);
    });
    keeps(&|| rename(b"/a/f1", b"/a/g1").unwrap(), &|| {
        assert_eq!(lstat(b"/a/f1").unwrap_err(), Errno::ENOENT);
        assert_eq!(lstat(b"/a/g1").unwrap().st_size, 1);
    });
    // Another file by the same name.
    keeps(&|| rename(b"/a/f1", b"/a/f2").unwrap(), &|| {
        assert_eq!(lstat(b"/a/f2").unwrap().st_size, 1);
        assert_eq!(lstat(b"/a/f1").unwrap_err(), Errno::ENOENT);
    });
    keeps(&|| mkdir(b"/a/new", 0o755, 0, 0).unwrap(), &|| {
        assert_eq!(lstat(b"/a/new").unwrap().st_nlink, 2);
    });
    let handle = core::cell::Cell::new(0);
    keeps(
        &|| handle.set(open(b"/a/f1", O_RDONLY, 0, 0, 0).unwrap()),
        &|| {
            assert_eq!(
                fstat(handle.get()).unwrap().st_ino,
                lstat(b"/a/f1").unwrap().st_ino
            );
            release_handle(handle.get());
            drop_unchanged();
            assert_eq!(unread(), 2, "nothing uses /a any more");
        },
    );
    keeps(&|| handle.set(retain_directory(b"/a").unwrap().0), &|| {
        release_handle(handle.get());
        drop_unchanged();
        assert_eq!(unread(), 2);
    });
}

#[test]
fn a_changed_directory_keeps_its_attributes_when_its_names_leave() {
    let _guard = TestGuard::acquire();
    load(&two_directories());
    lstat(b"/b/deep/alias").unwrap();
    chmod(b"/b", 0o711).unwrap();
    rename(b"/b", b"/moved").unwrap();
    chmod(b"/a/shared", 0o600).unwrap();
    drop_unchanged();
    assert_eq!(
        unread(),
        2,
        "/a and /moved, with a changed file of two names"
    );
    assert_eq!(lstat(b"/moved").unwrap().st_mode & 0o777, 0o711);
    assert_eq!(lstat(b"/moved/deep/alias").unwrap().st_mode & 0o777, 0o600);
    assert_eq!(lstat(b"/a/shared").unwrap().st_mode & 0o777, 0o600);
}
