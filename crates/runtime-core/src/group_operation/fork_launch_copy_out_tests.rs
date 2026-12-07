// Kernel copy-outs into a grouped parent right after fork. Included from
// `fork_launch.rs` tests: every copy-out site writes through `HostIO::
// proc_write_bytes`, and a copy-out host from a `ProcessTable` split borrow
// must break each copy-on-write page before the host writes it.

use crate::process::ChildWaitEvent;
use crate::syscalls::GuestTask;
use wasm_posix_shared::program_extensions::memory_group_v3 as G;

const COPY_ON_WRITE: u32 = 4;
const PAGE: u32 = 65536;

/// The kernel Worker's grouped process-byte imports, reduced to their
/// contract: translate through the image's page table and refuse a write to
/// a copy-on-write page, as the host does inside a kernel entry, where it
/// cannot break one itself.
struct Guest<'a, H> {
    host: &'a mut H,
    resource: u64,
    root: u32,
    pid: u32,
}

impl<H: HostIO> Guest<'_, H> {
    fn entry(&self, page: u64) -> u32 {
        self.host
            .group_memory_atomic_load(self.resource, self.root + G::ROOT_HEADER_BYTES + page as u32 * 4)
            .unwrap()
    }

    /// The physical spans of `[addr, addr + len)`, or `None` when a page
    /// lacks the rights (a write also refuses a copy-on-write page).
    fn spans(&self, addr: u64, len: usize, write: bool) -> Option<Vec<(u32, usize, usize)>> {
        let mut spans = Vec::new();
        let mut done = 0;
        while done < len {
            let at = addr + done as u64;
            let entry = self.entry(at / u64::from(PAGE));
            if entry & 1 == 0 || write && (entry & 2 == 0 || entry & COPY_ON_WRITE != 0) {
                return None;
            }
            let offset = (at % u64::from(PAGE)) as u32;
            let take = (PAGE - offset).min((len - done) as u32) as usize;
            spans.push(((entry & 0xffff0000) + offset, done, take));
            done += take;
        }
        Some(spans)
    }
}

macro_rules! forward {
    ($(fn $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {$(
        fn $name(&mut self, $($arg: $ty),*) -> $ret { self.host.$name($($arg),*) }
    )*};
}

macro_rules! forward_shared {
    ($(fn $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {$(
        fn $name(&self, $($arg: $ty),*) -> $ret { self.host.$name($($arg),*) }
    )*};
}

impl<H: HostIO> HostIO for Guest<'_, H> {
    forward! {
        fn host_close(h: i64) -> Result<(), Errno>;
        fn host_read(h: i64, b: &mut [u8]) -> Result<usize, Errno>;
        fn host_write(h: i64, b: &[u8]) -> Result<usize, Errno>;
        fn host_seek(h: i64, o: i64, w: u32) -> Result<i64, Errno>;
        fn host_fstat(h: i64) -> Result<wasm_posix_shared::WasmStat, Errno>;
        fn host_readdir(h: i64, b: &mut [u8]) -> Result<Option<(u64, u32, usize)>, Errno>;
        fn host_clock_gettime(c: u32) -> Result<(i64, i64), Errno>;
        fn host_ftruncate(h: i64, l: i64) -> Result<(), Errno>;
        fn host_fsync(h: i64) -> Result<(), Errno>;
        fn host_fchmod(h: i64, m: u32) -> Result<(), Errno>;
        fn host_fchown(h: i64, u: u32, g: u32) -> Result<(), Errno>;
        fn host_set_alarm(delay_ms: u64) -> Result<(), Errno>;
        fn host_set_posix_timer(t: i32, s: i32, v: i64, i: i64) -> Result<(), Errno>;
        fn host_net_connect(h: i32, a: &[u8], p: u16, c: crate::socket::PeerCred) -> Result<(), Errno>;
        fn host_net_connect_status(h: i32) -> Result<(), Errno>;
        fn host_net_send(h: i32, d: &[u8], f: u32) -> Result<usize, Errno>;
        fn host_net_close(h: i32) -> Result<(), Errno>;
        fn host_net_recv(h: i32, l: u32, f: u32, b: &mut [u8]) -> Result<usize, Errno>;
        fn host_net_listen(h: i32, p: u16, a: &[u8; 4]) -> Result<(), Errno>;
        fn host_getaddrinfo(n: &[u8], r: &mut [u8]) -> Result<usize, Errno>;
        fn bind_framebuffer(p: i32, a: usize, l: usize, w: u32, h: u32, s: u32, f: u32) -> ();
        fn unbind_framebuffer(p: i32) -> ();
        fn fb_write(p: i32, o: usize, b: &[u8]) -> ();
        fn group_memory_create(r: u64, i: u32, m: u32) -> Result<(), Errno>;
        fn group_memory_drop(r: u64) -> Result<(), Errno>;
        fn group_memory_grow(r: u64, n: u32) -> Result<u32, Errno>;
        fn group_memory_write(r: u64, a: u32, b: &[u8]) -> Result<(), Errno>;
        fn group_memory_fill(r: u64, a: u32, l: u32, v: u8) -> Result<(), Errno>;
        fn group_memory_copy(r: u64, d: u32, s: u32, l: u32) -> Result<(), Errno>;
        fn group_memory_atomic_store(r: u64, a: u32, v: u32) -> Result<(), Errno>;
        fn group_memory_atomic_compare_exchange(r: u64, a: u32, e: u32, v: u32) -> Result<u32, Errno>;
        fn group_memory_atomic_notify(r: u64, a: u32, n: u32) -> Result<u32, Errno>;
    }
    forward_shared! {
        fn group_memory_pages(r: u64) -> Result<u32, Errno>;
        fn group_memory_read(r: u64, a: u32, b: &mut [u8]) -> Result<(), Errno>;
        fn group_memory_atomic_load(r: u64, a: u32) -> Result<u32, Errno>;
        fn group_memory_next_nonzero(r: u64, a: u32, w: u32) -> Result<u64, Errno>;
    }

    fn host_getrandom(&mut self, buf: &mut [u8]) -> Result<usize, Errno> {
        buf.fill(0x42);
        Ok(buf.len())
    }

    fn proc_write_bytes(&mut self, pid: i32, addr: u64, src: &[u8]) -> i32 {
        let Some(spans) = (pid as u32 == self.pid).then(|| self.spans(addr, src.len(), true)).flatten() else {
            return -(Errno::EFAULT as i32);
        };
        for (physical, at, take) in spans {
            self.host.group_memory_write(self.resource, physical, &src[at..at + take]).unwrap();
        }
        0
    }

    fn proc_read_bytes(&mut self, pid: i32, addr: u64, dst: &mut [u8]) -> i32 {
        let Some(spans) = (pid as u32 == self.pid).then(|| self.spans(addr, dst.len(), false)).flatten() else {
            return -(Errno::EFAULT as i32);
        };
        for (physical, at, take) in spans {
            self.host.group_memory_read(self.resource, physical, &mut dst[at..at + take]).unwrap();
        }
        0
    }

    fn proc_validate_range(&mut self, pid: i32, addr: u64, len: usize,
        _access: wasm_posix_shared::ProcessMemoryAccess,
    ) -> i32 {
        // A copy-on-write page grants its rights; only the store breaks.
        match (pid as u32 == self.pid).then(|| self.spans(addr, len, false)).flatten() {
            Some(_) => 0,
            None => -(Errno::EFAULT as i32),
        }
    }
}

fn root_of<H: HostIO>(f: &mut Fixture<H>, record: ReceiptRecord) -> u32 {
    let (store, admission) = f.process.table.memory_groups().storage_owner(record).unwrap();
    store.descriptor(admission).unwrap().root
}

fn parent_root<H: HostIO>(f: &mut Fixture<H>) -> u32 {
    let parent = f.parent;
    root_of(f, parent)
}

fn child_root<H: HostIO>(f: &mut Fixture<H>) -> u32 {
    let child = f.child;
    root_of(f, child)
}

fn guest<H: HostIO>(f: &mut Fixture<H>) -> Guest<'_, H> {
    let root = parent_root(f);
    Guest { host: &mut f.host, resource: f.resource, root, pid: f.parent.pid }
}

fn pte<H: HostIO>(f: &Fixture<H>, root: u32, page: u32) -> u32 {
    f.host.group_memory_atomic_load(f.resource, root + G::ROOT_HEADER_BYTES + page * 4).unwrap()
}

/// `count` consecutive writable pages the parent and child still share.
fn aliased<H: HostIO>(f: &mut Fixture<H>, count: u32) -> u32 {
    let root = parent_root(f);
    let extent = f.host.group_memory_atomic_load(f.resource, root).unwrap();
    (0..extent.saturating_sub(count))
        .find(|first| (*first..first + count).all(|page| {
            pte(f, root, page) & (COPY_ON_WRITE | 3) == COPY_ON_WRITE | 3
        }))
        .expect("the forked parent keeps writable aliases")
}

/// Bytes at `address` in the parent's (or the child's) image, read through
/// its own table.
fn image_bytes<H: HostIO>(f: &mut Fixture<H>, child: bool, address: u32, len: usize) -> Vec<u8> {
    let root = if child { child_root(f) } else { parent_root(f) };
    let entry = pte(f, root, address / PAGE);
    let mut bytes = vec![0; len];
    f.host.group_memory_read(f.resource, (entry & 0xffff0000) + address % PAGE, &mut bytes).unwrap();
    bytes
}

/// After a routed copy-out over `pages`, the parent names a private frame
/// without the bit, the child keeps the shared frame, and the child's bytes
/// are what both saw at fork.
fn assert_broken<H: HostIO>(f: &mut Fixture<H>, pages: core::ops::Range<u32>, before: &[u32]) {
    let (parent, child) = (parent_root(f), child_root(f));
    for (page, old) in pages.zip(before) {
        let mine = pte(f, parent, page);
        assert_eq!(mine & (COPY_ON_WRITE | 3), 3, "page {page}");
        assert_ne!(mine >> 16, old >> 16, "page {page}");
        assert_eq!(pte(f, child, page), *old, "page {page}");
    }
}

fn entries<H: HostIO>(f: &mut Fixture<H>, pages: core::ops::Range<u32>) -> Vec<u32> {
    let root = parent_root(f);
    pages.map(|page| pte(f, root, page)).collect()
}

fn task<H>(f: &Fixture<H>) -> GuestTask {
    GuestTask { pid: f.parent.pid, tid: f.parent.tid, pointer_width: 4 }
}

#[test]
fn a_wait_status_copy_out_breaks_the_alias_it_lands_in() {
    let mut f = clone_fixture();
    let page = aliased(&mut f, 1);
    let address = page * PAGE + 64;
    let before = entries(&mut f, page..page + 1);
    let original = image_bytes(&mut f, true, address, 4);
    let wait = crate::wait_child::ChildWait::wait4(-1, u64::from(address), 0, 0).unwrap();
    let event = ChildWaitEvent {
        event_mask: wasm_posix_shared::wait::EVENT_EXITED,
        wait_status: 23 << 8,
        si_code: 1,
        si_status: 23,
        child_uid: 0,
        rusage: Default::default(),
    };
    let task = task(&f);
    // Unrouted, the host refuses the store into the shared frame.
    assert_eq!(wait.report(&mut guest(&mut f), task, 7, &event), Err(Errno::EFAULT));
    let pid = f.parent.pid;
    let root = parent_root(&mut f);
    let mut guest = Guest { host: &mut f.host, resource: f.resource, root, pid };
    let reported = f.process.table.with_copy_out(&mut guest, pid, |host| wait.report(host, task, 7, &event));
    assert_eq!(reported, Ok(7));
    assert_eq!(image_bytes(&mut f, false, address, 4), (23i32 << 8).to_le_bytes());
    assert_eq!(image_bytes(&mut f, true, address, 4), original);
    assert_broken(&mut f, page..page + 1, &before);
}

#[test]
fn an_epoll_copy_out_breaks_the_alias_it_lands_in() {
    use wasm_posix_shared::epoll::EPOLLIN;
    const EPOLL_CTL_ADD: i32 = 1;
    let mut f = clone_fixture();
    let page = aliased(&mut f, 1);
    let address = page * PAGE + 128;
    let before = entries(&mut f, page..page + 1);
    let (pid, task) = (f.parent.pid, task(&f));
    let root = parent_root(&mut f);
    let mut guest = Guest { host: &mut f.host, resource: f.resource, root, pid };
    let (proc, _, mut copy_out) = f.process.table.process_locks_and_copy_out(pid).unwrap();
    let mut host = copy_out.host(&mut guest, proc);
    let (read, write) = crate::syscalls::sys_pipe(proc).unwrap();
    assert_eq!(crate::syscalls::sys_write(proc, &mut *host, write, b"z"), Ok(1));
    let epoll = crate::syscalls::sys_epoll_create1(proc, 0).unwrap();
    crate::syscalls::sys_epoll_ctl(proc, epoll, EPOLL_CTL_ADD, read, EPOLLIN, 0x1234).unwrap();
    let outcome = crate::wait_epoll::Request::start(proc, &mut [], &mut *host, task, epoll,
        u64::from(address), 4, 0, 0, 0);
    assert_eq!(outcome, Ok(crate::syscalls::ParkOutcome::Done(1)));
    let record = image_bytes(&mut f, false, address, 16);
    assert_eq!(record[..4], EPOLLIN.to_le_bytes());
    assert_eq!(record[8..], 0x1234u64.to_le_bytes());
    assert_broken(&mut f, page..page + 1, &before);
}

#[test]
fn a_getrandom_copy_out_breaks_every_alias_it_spans() {
    let mut f = clone_fixture();
    let page = aliased(&mut f, 2);
    // Sixteen bytes across the boundary between two aliased pages.
    let address = (page + 1) * PAGE - 8;
    let before = entries(&mut f, page..page + 2);
    let (pid, tid) = (f.parent.pid, f.parent.tid);
    let root = parent_root(&mut f);
    let mut guest = Guest { host: &mut f.host, resource: f.resource, root, pid };
    let (proc, _, mut copy_out) = f.process.table.process_locks_and_copy_out(pid).unwrap();
    let mut host = copy_out.host(&mut guest, proc);
    let mut read = crate::entropy_read::EntropyRead::prepare(proc, &mut *host, tid,
        wasm_posix_shared::abi::extended_syscalls::SYS_GETRANDOM, -1, u64::from(address), 16)
        .unwrap()
        .unwrap();
    assert_eq!(read.step(proc, &mut *host, false), 16);
    assert_eq!(image_bytes(&mut f, false, address, 8), [0x42; 8]);
    assert_eq!(image_bytes(&mut f, false, (page + 1) * PAGE, 8), [0x42; 8]);
    assert_broken(&mut f, page..page + 2, &before);
}

#[test]
fn ipc_and_msghdr_copy_outs_break_the_aliases_they_land_in() {
    let mut f = clone_fixture();
    let page = aliased(&mut f, 2);
    let before = entries(&mut f, page..page + 2);
    let pid = f.parent.pid;
    let root = parent_root(&mut f);
    let mut guest = Guest { host: &mut f.host, resource: f.resource, root, pid };
    let semaphores = page * PAGE + 32;
    // A readv's prefix scattered over two iovecs, one per aliased page.
    let iovecs = [
        crate::msghdr::NativeIovec { base: u64::from(page * PAGE + 256), len: 3 },
        crate::msghdr::NativeIovec { base: u64::from((page + 1) * PAGE + 16), len: 4 },
    ];
    // Unrouted, the first store faults.
    assert_eq!(crate::ipc_wire::write_sem_values_to_guest(&mut guest, pid as i32,
        u64::from(semaphores), &[5, 6, 7]), Err(Errno::EFAULT));
    let copied = f.process.table.with_copy_out(&mut guest, pid, |host| {
        crate::ipc_wire::write_sem_values_to_guest(host, pid as i32, u64::from(semaphores), &[5, 6, 7])?;
        crate::msghdr::scatter(host, pid as i32, &iovecs, b"abcdefg")
    });
    assert_eq!(copied, Ok(7));
    assert_eq!(image_bytes(&mut f, false, semaphores, 6), [5, 0, 6, 0, 7, 0]);
    assert_eq!(image_bytes(&mut f, false, page * PAGE + 256, 3), b"abc");
    assert_eq!(image_bytes(&mut f, false, (page + 1) * PAGE + 16, 4), b"defg");
    assert_broken(&mut f, page..page + 2, &before);
}

/// The copy-out host breaks only the bound task's image: a write to another
/// pid reaches the host as it is.
#[test]
fn a_copy_out_host_leaves_other_processes_to_the_host() {
    let mut f = clone_fixture();
    let page = aliased(&mut f, 1);
    let before = entries(&mut f, page..page + 1);
    let pid = f.parent.pid;
    let root = parent_root(&mut f);
    let mut guest = Guest { host: &mut f.host, resource: f.resource, root, pid };
    let written = f.process.table.with_copy_out(&mut guest, f.child.pid, |host| {
        host.proc_write_bytes(pid as i32, u64::from(page * PAGE), &[1])
    });
    assert_eq!(written, -(Errno::EFAULT as i32));
    assert_eq!(entries(&mut f, page..page + 1), before);
}

/// A frame copies out through its own host unless its image can hold a
/// copy-on-write page. A pid with no grouped image (an ordinary process, or
/// a grouped pid after exec into an ungrouped image) and a grouped process
/// that has not forked take the plain host. A forked parent takes the
/// breaking host while it shares frames with its child.
#[test]
fn a_frame_breaks_copy_on_write_only_while_its_image_can_hold_an_alias() {
    let (mut process, mut host, parent, _, _) = unforked();
    let pid = parent.record().pid;
    let generation = process.table.get(pid).unwrap().exec_generation;
    assert!(!process.table.memory_groups().kernel_copy_out_may_break(pid, generation));
    {
        let (proc, _, mut copy_out) = process.table.process_locks_and_copy_out(pid).unwrap();
        assert!(!copy_out.host(&mut host, proc).breaks_copy_on_write());
    }

    let mut f = clone_fixture();
    let (pid, child) = (f.parent.pid, f.child.pid);
    let generation = f.process.table.get(pid).unwrap().exec_generation;
    let child_generation = f.process.table.get(child).unwrap().exec_generation;
    let groups = f.process.table.memory_groups();
    assert!(groups.kernel_copy_out_may_break(pid, generation));
    assert!(groups.kernel_copy_out_may_break(child, child_generation));
    assert!(!groups.kernel_copy_out_may_break(pid, generation + 1));
    assert!(!groups.kernel_copy_out_may_break(child + pid + 1, 0));
    let (proc, _, mut copy_out) = f.process.table.process_locks_and_copy_out(pid).unwrap();
    assert!(copy_out.host(&mut f.host, proc).breaks_copy_on_write());
}
