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
    fn host_read(&mut self, _: i64, _: &mut [u8]) -> Result<usize, Errno> { unimplemented!() }
    fn host_write(&mut self, _: i64, _: &[u8]) -> Result<usize, Errno> { unimplemented!() }
    fn host_readdir(&mut self, _: i64, _: &mut [u8]) -> Result<Option<(u64, u32, usize)>, Errno> { unimplemented!() }
    fn host_clock_gettime(&mut self, _: u32) -> Result<(i64, i64), Errno> { Ok((self.now, 0)) }
    fn host_fsync(&mut self, _: i64) -> Result<(), Errno> { unimplemented!() }
    fn host_fchmod(&mut self, _: i64, _: u32) -> Result<bool, Errno> { unimplemented!() }
    fn host_set_alarm(&mut self, _: u32) -> Result<(), Errno> { unimplemented!() }
    fn host_set_posix_timer(&mut self, _: i32, _: i32, _: i64, _: i64) -> Result<(), Errno> { unimplemented!() }
    fn bind_framebuffer(&mut self, _: i32, _: usize, _: usize, _: u32, _: u32, _: u32, _: u32) { unimplemented!() }
    fn unbind_framebuffer(&mut self, _: i32) { unimplemented!() }
    fn fb_write(&mut self, _: i32, _: usize, _: &[u8]) { unimplemented!() }
    fn host_getrandom(&mut self, _: &mut [u8]) -> Result<usize, Errno> { unimplemented!() }
    fn host_net_connect(&mut self, _: i32, _: &[u8], _: u16, _: crate::socket::PeerCred) -> Result<(), Errno> { unimplemented!() }
    fn host_net_connect_status(&mut self, _: i32) -> Result<(), Errno> { unimplemented!() }
    fn host_net_send(&mut self, _: i32, _: &[u8], _: u32) -> Result<usize, Errno> { unimplemented!() }
    fn host_net_recv(&mut self, _: i32, _: u32, _: u32, _: &mut [u8]) -> Result<usize, Errno> { unimplemented!() }
    fn host_net_close(&mut self, _: i32, _: bool) -> Result<(), Errno> { unimplemented!() }
    fn host_net_listen(&mut self, _: i32, _: u16, _: &[u8; 4]) -> Result<(), Errno> { unimplemented!() }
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
    assert_eq!(host.calls, [Call::Open(O_RDWR | EXCLUSIVE), Call::Open(O_RDWR)]);
}

#[test]
fn a_file_that_goes_away_before_the_open_is_created() {
    let mut host = ScriptedHost::new(&[Err(Errno::ENOENT), Ok(7)]);
    assert_eq!(open_file(&mut host, O_RDWR | O_CREAT, false), Ok((7, true)));
    assert_eq!(host.calls, [Call::Open(O_RDWR), Call::Open(O_RDWR | EXCLUSIVE)]);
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
    assert_eq!(host.calls, [Call::Open(O_WRONLY), Call::Truncate(7)]);

    // What was just created is empty, and a FIFO or a device has no length.
    let mut host = ScriptedHost::new(&[Ok(7)]);
    open_file(&mut host, O_WRONLY | O_CREAT | O_TRUNC, true).unwrap();
    assert_eq!(host.calls, [Call::Open(O_WRONLY | EXCLUSIVE)]);
    let mut host = ScriptedHost::new(&[Ok(7)]);
    host.mode = wasm_posix_shared::mode::S_IFIFO;
    open_file(&mut host, O_WRONLY | O_TRUNC, false).unwrap();
    assert_eq!(host.calls, [Call::Open(O_WRONLY)]);
}

#[test]
fn a_file_opened_for_reading_is_truncated_through_a_second_handle() {
    let mut host = ScriptedHost::new(&[Ok(7), Ok(8)]);
    assert_eq!(open_file(&mut host, O_RDONLY | O_TRUNC, false), Ok((7, false)));
    assert_eq!(
        host.calls,
        [Call::Open(O_RDONLY), Call::Open(O_WRONLY | O_NOFOLLOW), Call::Truncate(8), Call::Close(8)],
    );

    // The name was given to another file in between: leave that one alone.
    let mut host = ScriptedHost::new(&[Ok(7), Ok(8)]);
    host.inodes = [(8, 2)].to_vec();
    assert_eq!(open_file(&mut host, O_RDONLY | O_TRUNC, false), Err(Errno::EIO));
    assert_eq!(
        host.calls,
        [Call::Open(O_RDONLY), Call::Open(O_WRONLY | O_NOFOLLOW), Call::Close(8), Call::Close(7)],
    );
}

#[test]
fn two_mounts_are_two_file_systems() {
    let mut roots = 0i64.to_le_bytes().to_vec();
    roots.extend_from_slice(b"/\0");
    roots.extend_from_slice(&9i64.to_le_bytes());
    roots.extend_from_slice(b"/other\0");
    crate::rootfs::set_foreign_mount_roots(&roots);
    // No host call is scripted: the kernel answers.
    let mut host = ScriptedHost::new(&[]);
    assert_eq!(rename(&mut host, b"/file", b"/other/file"), Err(Errno::EXDEV));
    assert_eq!(link(&mut host, b"/other/file", b"/file"), Err(Errno::EXDEV));
    // On one mount the host is asked.
    let mut host = ScriptedHost::new(&[]);
    assert_ne!(link(&mut host, b"/other/file", b"/other/alias"), Err(Errno::EXDEV));
}
