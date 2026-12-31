use super::*;
use wasm_posix_shared::flags::O_RDWR;

/// A host whose opens answer from a script and which records every call.
pub(super) struct ScriptedHost {
    opens: Vec<Result<i64, Errno>>,
    calls: Vec<Call>,
    /// `(handle, inode)` pairs; any other handle is inode 1.
    inodes: Vec<(i64, u64)>,
    mode: u32,
    /// The time of day in seconds.
    pub(super) now: i64,
}

#[derive(Debug, PartialEq)]
enum Call {
    Open(u32),
    Truncate(i64),
    Close(i64),
}

impl ScriptedHost {
    pub(super) fn new(opens: &[Result<i64, Errno>]) -> Self {
        ScriptedHost {
            opens: opens.to_vec(),
            calls: Vec::new(),
            inodes: Vec::new(),
            mode: S_IFREG | 0o644,
            now: 0,
        }
    }
}

impl HostIO for ScriptedHost {
    fn host_openat(&mut self, _: i64, _: &[u8], flags: u32, _: u32) -> Result<i64, Errno> {
        self.calls.push(Call::Open(flags));
        self.opens.remove(0)
    }
    fn host_close(&mut self, handle: i64) -> Result<(), Errno> {
        self.calls.push(Call::Close(handle));
        Ok(())
    }
    fn host_fstat(&mut self, handle: i64) -> Result<WasmStat, Errno> {
        let ino = self.inodes.iter().find(|(h, _)| *h == handle).map_or(1, |(_, ino)| *ino);
        Ok(WasmStat { st_mode: self.mode, st_ino: ino, ..zero_stat() })
    }
    fn host_ftruncate(&mut self, handle: i64, length: i64) -> Result<(), Errno> {
        assert_eq!(length, 0);
        self.calls.push(Call::Truncate(handle));
        Ok(())
    }
    fn host_unlinkat(&mut self, _: i64, name: &[u8], _: u32) -> Result<(), Errno> {
        if name == b"missing" { Err(Errno::ENOENT) } else { Ok(()) }
    }
    fn host_renameat(&mut self, _: i64, old: &[u8], _: i64, _: &[u8]) -> Result<(), Errno> {
        if old == b"missing" { Err(Errno::ENOENT) } else { Ok(()) }
    }
    fn host_read(&mut self, _: i64, _: &mut [u8]) -> Result<usize, Errno> { unimplemented!() }
    fn host_write(&mut self, _: i64, _: &[u8]) -> Result<usize, Errno> { unimplemented!() }
    fn host_readdir(&mut self, _: i64, _: &mut [u8]) -> Result<Option<(u64, u32, usize)>, Errno> { unimplemented!() }
    fn host_clock_gettime(&mut self, _: u32) -> Result<(i64, i64), Errno> { Ok((self.now, 0)) }
    fn host_fsync(&mut self, _: i64) -> Result<(), Errno> { unimplemented!() }
    fn host_fchmod(&mut self, _: i64, _: u32) -> Result<bool, Errno> { unimplemented!() }
    fn bind_framebuffer(&mut self, _: i32, _: usize, _: usize, _: u32, _: u32, _: u32, _: u32) { unimplemented!() }
    fn unbind_framebuffer(&mut self, _: i32) { unimplemented!() }
    fn fb_write(&mut self, _: i32, _: usize, _: &[u8]) { unimplemented!() }
    fn host_getrandom(&mut self, _: &mut [u8]) -> Result<usize, Errno> { unimplemented!() }
    fn host_net_connect(&mut self, _: i32, _: &[u8], _: u16, _: crate::socket::PeerCred) -> Result<(), Errno> { unimplemented!() }
    fn host_net_connect_status(&mut self, _: i32) -> Result<(), Errno> { unimplemented!() }
    fn host_net_send(&mut self, _: i32, _: &[u8]) -> Result<usize, Errno> { unimplemented!() }
    fn host_net_recv(&mut self, _: i32, _: &mut [u8]) -> Result<usize, Errno> { unimplemented!() }
    fn host_net_close(&mut self, _: i32, _: bool) -> Result<(), Errno> { unimplemented!() }
    fn host_getaddrinfo(&mut self, _: &[u8], _: &mut [u8]) -> Result<usize, Errno> { unimplemented!() }
}

const EXCLUSIVE: u32 = O_CREAT | O_EXCL;

fn open_file(host: &mut ScriptedHost, flags: u32, missing: bool) -> Result<(i64, bool), Errno> {
    open_in(host, 0, b"file", flags, 0o644, missing)
}

#[test]
fn a_file_another_writer_makes_first_is_opened_and_not_called_ours() {
    let mut host = ScriptedHost::new(&[Err(Errno::EEXIST), Ok(7)]);
    assert_eq!(open_file(&mut host, O_RDWR | O_CREAT, true), Ok((7, false)));
    assert_eq!(host.calls, [Call::Open(O_RDWR | EXCLUSIVE), Call::Open(O_RDWR | O_NONBLOCK)]);
}

#[test]
fn a_file_that_goes_away_before_the_open_is_created() {
    let mut host = ScriptedHost::new(&[Err(Errno::ENOENT), Ok(7)]);
    assert_eq!(open_file(&mut host, O_RDWR | O_CREAT, false), Ok((7, true)));
    assert_eq!(host.calls, [Call::Open(O_RDWR | O_NONBLOCK), Call::Open(O_RDWR | EXCLUSIVE)]);
}

#[test]
fn an_exclusive_create_does_not_open_what_exists() {
    let mut host = ScriptedHost::new(&[Err(Errno::EEXIST)]);
    assert_eq!(open_file(&mut host, O_RDWR | EXCLUSIVE, false), Err(Errno::EEXIST));
}

#[test]
fn a_name_that_never_settles_ends_the_open() {
    let races = [Err(Errno::EEXIST), Err(Errno::ENOENT)].repeat(OPEN_RACES);
    let mut host = ScriptedHost::new(&races);
    assert_eq!(open_file(&mut host, O_RDWR | O_CREAT, true), Err(Errno::ENOENT));
    assert_eq!(host.calls.len(), OPEN_RACES);
}

#[test]
fn the_host_does_not_truncate_by_itself() {
    let mut host = ScriptedHost::new(&[Ok(7)]);
    assert_eq!(open_file(&mut host, O_WRONLY | O_TRUNC, false), Ok((7, false)));
    assert_eq!(host.calls, [Call::Open(O_WRONLY | O_NONBLOCK), Call::Truncate(7)]);

    // What was just created is empty, and a FIFO or a device has no length.
    let mut host = ScriptedHost::new(&[Ok(7)]);
    open_file(&mut host, O_WRONLY | O_CREAT | O_TRUNC, true).unwrap();
    assert_eq!(host.calls, [Call::Open(O_WRONLY | EXCLUSIVE)]);
    let mut host = ScriptedHost::new(&[Ok(7)]);
    host.mode = wasm_posix_shared::mode::S_IFIFO;
    open_file(&mut host, O_WRONLY | O_TRUNC, false).unwrap();
    assert_eq!(host.calls, [Call::Open(O_WRONLY | O_NONBLOCK)]);
}

#[test]
fn a_pipe_or_socket_of_the_host_is_refused() {
    use wasm_posix_shared::mode::S_IFCHR;
    let mut host = ScriptedHost::new(&[]);
    for (kind, expected) in [
        (S_IFREG, Ok(())),
        (S_IFDIR, Ok(())),
        (S_IFCHR, Ok(())),
        (S_IFIFO, Err(Errno::ENXIO)),
        (S_IFSOCK, Err(Errno::ENXIO)),
    ] {
        let stat = WasmStat { st_mode: kind | 0o644, ..zero_stat() };
        assert_eq!(refuse_special(&mut host, b"/mnt/file", &stat), expected);
    }
}

#[test]
fn a_file_opened_for_reading_is_truncated_through_a_second_handle() {
    let mut host = ScriptedHost::new(&[Ok(7), Ok(8)]);
    assert_eq!(open_file(&mut host, O_RDONLY | O_TRUNC, false), Ok((7, false)));
    assert_eq!(
        host.calls,
        [Call::Open(O_RDONLY | O_NONBLOCK), Call::Open(O_WRONLY | O_NOFOLLOW | O_NONBLOCK), Call::Truncate(8), Call::Close(8)],
    );

    // The name was given to another file in between: leave that one alone.
    let mut host = ScriptedHost::new(&[Ok(7), Ok(8)]);
    host.inodes = [(8, 2)].to_vec();
    assert_eq!(open_file(&mut host, O_RDONLY | O_TRUNC, false), Err(Errno::EIO));
    assert_eq!(
        host.calls,
        [Call::Open(O_RDONLY | O_NONBLOCK), Call::Open(O_WRONLY | O_NOFOLLOW | O_NONBLOCK), Call::Close(8), Call::Close(7)],
    );
}

fn mount(mounts: &[(i64, u32, &str)]) {
    let records: Vec<_> =
        mounts.iter().map(|&(handle, flags, path)| crate::rootfs::mount_record_bytes(handle, flags, path)).collect();
    crate::rootfs::set_foreign_mount_roots(&records.concat());
}

/// The directory is writable for the host itself, so the kernel must refuse.
#[test]
fn nothing_changes_a_read_only_mount() {
    use wasm_posix_shared::statfs_flags::ST_RDONLY;
    mount(&[(0, 0, "/"), (9, ST_RDONLY, "/fixed"), (10, 0, "/fixed/open")]);
    // No host call is scripted: the kernel answers.
    let host = &mut ScriptedHost::new(&[]);
    let refused = Err(Errno::EROFS);
    assert_eq!(mkdir(host, b"/fixed/new", 0o755, 0, 0), refused);
    assert_eq!(rmdir(host, b"/fixed/old"), refused);
    assert_eq!(unlink(host, b"/fixed/old"), refused);
    assert_eq!(rename(host, b"/fixed/old", b"/fixed/new"), refused);
    assert_eq!(link(host, b"/fixed/old", b"/fixed/new"), refused);
    assert_eq!(symlink(host, b"old", b"/fixed/new"), refused);
    assert_eq!(chmod(host, b"/fixed/old", 0o600), refused);
    assert_eq!(chown(host, b"/fixed/old", 1, 1), refused);
    assert_eq!(lchown(host, b"/fixed", 1, 1), refused);
    assert_eq!(set_times(host, b"/fixed/old", (1, 0), (1, 0), 0), refused);
    for (flags, missing) in [
        (O_WRONLY, false),
        (O_RDWR, false),
        (O_RDONLY | O_TRUNC, false),
        (O_RDWR | O_CREAT, false),
        (O_RDONLY | O_CREAT, true),
        (O_WRONLY | EXCLUSIVE, true),
    ] {
        assert_eq!(open_or_create(host, b"/fixed/old", flags, 0o644, missing).map(|_| ()), refused, "{flags:#o}");
    }
    assert_eq!(open_or_create(host, b"/fixed/old", O_RDONLY | EXCLUSIVE, 0o644, false), Err(Errno::EEXIST));

    // A program may name a file it can create and only read it.
    let host = &mut ScriptedHost::new(&[Ok(7)]);
    assert_eq!(open_or_create(host, b"/fixed/old", O_RDONLY | O_CREAT, 0o644, false), Ok((7, false)));
    assert_eq!(host.calls, [Call::Open(O_RDONLY | O_NONBLOCK)]);
    // And one that has gone meanwhile is not made.
    let host = &mut ScriptedHost::new(&[Err(Errno::ENOENT)]);
    assert_eq!(open_or_create(host, b"/fixed/old", O_RDONLY | O_CREAT, 0o644, false), Err(Errno::ENOENT));

    assert_eq!(check_writable(b"/fixed/open/file"), Ok(()));
    assert_eq!(check_writable(b"/fixed-not"), Ok(()));
    assert_eq!(check_writable(b"/fixed"), refused);
    mount(&[(0, 0, "/")]);
}

/// What a program does to a host directory is seen like a change elsewhere.
#[test]
fn a_watch_sees_names_change_on_a_host_directory() {
    mount(&[(0, 0, "/"), (9, 0, "/shared")]);
    crate::fs_changes::watch(1, b"/shared").unwrap();
    let host = &mut ScriptedHost::new(&[]);
    unlink(host, b"/shared/gone").unwrap();
    rename(host, b"/shared/draft", b"/shared/final").unwrap();
    unlink(host, b"/elsewhere").unwrap();
    assert_eq!(unlink(host, b"/shared/missing"), Err(Errno::ENOENT));
    assert_eq!(rename(host, b"/shared/missing", b"/shared/other"), Err(Errno::ENOENT));

    let mut bytes = [0; 256];
    let used = crate::fs_changes::take(1, &mut bytes).unwrap();
    let mut records = &bytes[..used];
    let mut seen = Vec::new();
    while let Some((&kind, rest)) = records.split_first() {
        let (length, rest) = rest.split_first_chunk().unwrap();
        let (path, rest) = rest.split_at(u32::from_le_bytes(*length) as usize);
        seen.push((kind, path));
        records = rest;
    }
    assert_eq!(seen, [(REMOVED, &b"/shared/gone"[..]), (REMOVED, b"/shared/draft"), (CHANGED, b"/shared/final")]);
    crate::fs_changes::end(1);
}

#[test]
fn two_mounts_are_two_file_systems() {
    mount(&[(0, 0, "/"), (9, 0, "/other")]);
    // No host call is scripted: the kernel answers.
    let mut host = ScriptedHost::new(&[]);
    assert_eq!(rename(&mut host, b"/file", b"/other/file"), Err(Errno::EXDEV));
    assert_eq!(link(&mut host, b"/other/file", b"/file"), Err(Errno::EXDEV));
    // On one mount the host is asked.
    let mut host = ScriptedHost::new(&[]);
    assert_ne!(link(&mut host, b"/other/file", b"/other/alias"), Err(Errno::EXDEV));
}
