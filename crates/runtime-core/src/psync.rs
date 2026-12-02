//! Process-shared synchronization state keyed by the mapped memory object.

use core::cell::RefCell;
use wasm_posix_shared::Errno;

mod pthread;
pub(crate) use pthread::{condition_ended, retire_process, retire_thread, writer_departed};

use crate::memory::PsyncKey;
use crate::prepared_map::{MapMemory, PreparedMap};
use crate::private_mapping::Source;
use crate::process::{HostIO, Process};
use crate::syscalls::{GuestTask, ParkOutcome};
use crate::wait_park::Parks;
use crate::wait_queue::MonotonicNs;

const MAX_OBJECTS: usize = 65_536;
const SEM_VALUE_MAX: u32 = i32::MAX as u32;

#[cfg(not(test))]
struct Global(core::cell::UnsafeCell<RefCell<PsyncTable>>);
// Production access and backing retirement both run inside a serialized
// kernel entry. No guest pointer or host handle is borrowed across entries.
#[cfg(not(test))]
unsafe impl Sync for Global {}
#[cfg(not(test))]
static PSYNC: Global = Global(core::cell::UnsafeCell::new(RefCell::new(PsyncTable::new())));
#[cfg(test)]
std::thread_local! {
    static PSYNC: RefCell<PsyncTable> = const { RefCell::new(PsyncTable::new()) };
}

fn with_table<R>(operation: impl FnOnce(&mut PsyncTable) -> R) -> R {
    #[cfg(test)]
    { PSYNC.with(|table| operation(&mut table.borrow_mut())) }
    #[cfg(not(test))]
    { operation(&mut unsafe { &*PSYNC.0.get() }.borrow_mut()) }
}

/// Held by the address space or each fragment of an anonymous mapping.
/// Pending mapping transactions clone the hold along with the metadata.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Lifetime(PsyncKey);

impl Lifetime {
    pub(crate) fn anonymous(object: u64) -> Self {
        Self(PsyncKey::Anonymous { object, offset: 0 })
    }

    pub(crate) fn private(space: u64) -> Self {
        Self(PsyncKey::Private { space, address: 0 })
    }

    pub(crate) fn anonymous_key(&self, offset: u64) -> PsyncKey {
        let PsyncKey::Anonymous { object, .. } = self.0 else {
            unreachable!("anonymous mapping needs an anonymous lifetime");
        };
        PsyncKey::Anonymous { object, offset }
    }
}

impl Drop for Lifetime {
    fn drop(&mut self) {
        retire(self.0);
    }
}

pub(crate) fn retire_file(dev: u64, ino: u64, generation: u64) {
    retire(PsyncKey::File { dev, ino, generation, offset: 0 });
}

pub(crate) fn retire_sysv(shmid: i32, generation: u64) {
    retire(PsyncKey::Sysv { shmid, generation, offset: 0 });
}

fn retire(first: PsyncKey) {
    #[cfg(not(test))]
    with_table(|table| table.retire(first));
    // Test-owned process and filesystem tables can drop during TLS teardown.
    #[cfg(test)]
    let _ = PSYNC.try_with(|table| table.borrow_mut().retire(first));
}

/// Stable head owned by a task record. A robust mutex retains the same
/// handle so backing retirement can unlink even outside task dispatch.
#[derive(Debug, Clone)]
pub(crate) struct HeldHead(crate::io_owner::IoRc<core::cell::Cell<Option<PsyncKey>>>);

impl HeldHead {
    pub(crate) fn try_new() -> Result<Self, Errno> {
        Ok(Self(crate::io_owner::IoRc::try_new(core::cell::Cell::new(None))?))
    }

    fn first(&self) -> Option<PsyncKey> { self.0.get() }

    fn set_first(&self, key: Option<PsyncKey>) { self.0.set(key); }
}

impl PartialEq for HeldHead {
    fn eq(&self, other: &Self) -> bool { self.0.identity() == other.0.identity() }
}
impl Eq for HeldHead {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum WaitState {
    Semaphore,
    Mutex { head: Option<HeldHead> },
    Condition { mutex: PsyncKey, head: Option<HeldHead> },
    ConditionMutex { mutex: PsyncKey, head: Option<HeldHead>, wake: ConditionWake },
    PrivateCondition,
    Read,
    Write { key: PsyncKey },
    Barrier,
    Spin,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ConditionWake {
    Notified,
    Interrupted,
    TimedOut,
    Cancelled,
}

impl ConditionWake {
    fn completion(self) -> (i32, u32) {
        match self {
            Self::Notified | Self::Interrupted => (0, 0),
            Self::TimedOut => (-(Errno::ETIMEDOUT as i32), 0),
            Self::Cancelled => (-(Errno::EINTR as i32), wasm_posix_shared::wait_completion_wire::FLAG_CANCELLED),
        }
    }
}

pub struct Request {
    pub opcode: u32,
    pub address: usize,
    pub initial: u32,
    pub clock: u32,
    pub deadline: u64,
}

pub fn request(
    proc: &mut Process,
    host: &mut dyn HostIO,
    task: GuestTask,
    request: Request,
) -> Result<ParkOutcome, Errno> {
    use wasm_posix_shared::{
        clock::{CLOCK_MONOTONIC, CLOCK_REALTIME},
        program_extensions::psync_v1::*,
    };
    if !proc.psync_admitted {
        return Err(Errno::ENOSYS);
    }
    if !(SEM_INIT..=SEM_GETVALUE).contains(&request.opcode) {
        if pthread::supports(request.opcode) {
            return pthread::request(proc, host, task, request);
        }
        return Err(Errno::ENOSYS);
    }
    if request.address == 0 || request.address & 3 != 0 {
        return Err(Errno::EINVAL);
    }
    if host.proc_validate_range(task.pid as i32, request.address as u64, 4,
        wasm_posix_shared::ProcessMemoryAccess::Read) < 0
    {
        return Err(Errno::EFAULT);
    }
    if request.opcode == SEM_TIMEDWAIT && !matches!(request.clock, CLOCK_REALTIME | CLOCK_MONOTONIC) {
        return Err(Errno::EINVAL);
    }
    let key = proc.psync_key(
        unsafe { crate::ipc::global_ipc_table() },
        unsafe { crate::memory::global_shared_mapping_table() },
        request.address,
    )?;
    if request.opcode == SEM_INIT && matches!(key, PsyncKey::Private { .. }) {
        proc.memory.retain_psync_address_space()?;
    }
    let inode = matches!(key, PsyncKey::HostFile { .. })
        .then(|| proc.memory.psync_host_inode(request.address)).flatten();
    with_table(|table| crate::wait_park::with(|parks| {
        let initial = request.initial;
        match request.opcode {
            SEM_INIT => table.init(key, initial, inode, parks).map(|()| ParkOutcome::Done(0)),
            SEM_DESTROY => table.destroy(key, initial, inode, parks).map(|()| ParkOutcome::Done(0)),
            SEM_GETVALUE => table.getvalue(key, initial, inode, parks).map(ParkOutcome::Done),
            SEM_POST => {
                let now = if parks.has_deadline() { crate::wait_park::now_ns(host)? } else { i64::MIN };
                table.post(key, initial, inode, parks, now).map(|()| ParkOutcome::Done(0))
            }
            SEM_WAIT | SEM_TRYWAIT | SEM_TIMEDWAIT => {
                let wait = table.wait(key, initial, inode, parks, task.pid, task.tid,
                    request.opcode == SEM_TRYWAIT, || {
                    if request.opcode != SEM_TIMEDWAIT {
                        return Ok(None);
                    }
                    absolute_deadline(host, task, request.deadline, request.clock).map(Some)
                })?;
                Ok(match wait {
                    Wait::Acquired => ParkOutcome::Done(0),
                    Wait::Parked(generation) => ParkOutcome::Parked(generation),
                })
            }
            _ => unreachable!("validated psync operation"),
        }
    }))
}

fn absolute_deadline(
    host: &mut dyn HostIO,
    task: GuestTask,
    address: u64,
    clock: u32,
) -> Result<MonotonicNs, Errno> {
    let absolute = crate::syscalls::read_guest_timespec_ns(host, task, address)?;
    // As with FUTEX_WAIT_BITSET, compare against the clock the guest used.
    // Image-build guest clocks can differ from the kernel park clock.
    let remaining = absolute.saturating_sub(crate::syscalls::guest_clock_ns(host, clock)?);
    if remaining <= 0 {
        return Err(Errno::ETIMEDOUT);
    }
    Ok(crate::wait_park::now_ns(host)?.saturating_add(remaining))
}

impl MapMemory for PsyncKey {
    fn heap_bytes(&self) -> Result<usize, Errno> {
        Ok(0)
    }
}

enum State {
    Semaphore(u32),
    Mutex(pthread::Mutex),
    Condition(pthread::Condition),
    RwLock(pthread::RwLock),
    Barrier { count: u32, arrivals: u32, round: u64 },
    Spin(Option<u32>),
}

struct Object {
    state: State,
    token: u64,
    // The native inode must remain allocated across unmap and reopen.
    _host_inode: Option<Source>,
}

impl MapMemory for Object {
    fn heap_bytes(&self) -> Result<usize, Errno> {
        Ok(0)
    }
}

pub(crate) struct PsyncTable {
    objects: PreparedMap<PsyncKey, Object>,
    barrier_members: PreparedMap<u32, pthread::BarrierMember>,
    next_token: u64,
    object_limit: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Wait {
    Acquired,
    Parked(u64),
}

impl PsyncTable {
    pub(crate) const fn new() -> Self {
        Self { objects: PreparedMap::new(), barrier_members: PreparedMap::new(),
            next_token: 1, object_limit: MAX_OBJECTS }
    }

    fn retire(&mut self, first: PsyncKey) {
        let end = match first {
            PsyncKey::File { dev, ino, generation, .. } =>
                PsyncKey::File { dev, ino, generation, offset: u64::MAX },
            PsyncKey::Anonymous { object, .. } =>
                PsyncKey::Anonymous { object, offset: u64::MAX },
            PsyncKey::Sysv { shmid, generation, .. } =>
                PsyncKey::Sysv { shmid, generation, offset: u64::MAX },
            PsyncKey::Private { space, .. } =>
                PsyncKey::Private { space, address: usize::MAX },
            PsyncKey::HostFile { .. } => unreachable!("host files have a machine lifetime"),
        };
        // Keys are aligned words. The maximum byte address/offset cannot
        // occur in the table and is the exclusive range end.
        while let Some(key) = self.objects.range(first..end).next().map(|(key, _)| *key) {
            if matches!(self.objects.get(&key).map(|object| &object.state), Some(State::Mutex(_))) {
                self.unlink_held(key);
            }
            let object = self.objects.remove(&key).expect("live synchronization object");
            if matches!(object.state, State::Barrier { .. }) {
                self.barrier_members.retain(|_, member| member.object != key);
            }
            crate::wait_park::with(|parks| {
                parks.psync_retire(object.token);
                if matches!(object.state, State::Mutex(_)) {
                    parks.psync_retire_mutex_references(key);
                }
            });
        }
    }

    fn insert(
        &mut self, key: PsyncKey, state: State, inode: Option<Source>,
    ) -> Result<u64, Errno> {
        if self.objects.len() >= self.object_limit {
            return Err(Errno::ENOMEM);
        }
        if matches!(key, PsyncKey::HostFile { .. }) && inode.is_none() {
            return Err(Errno::EINVAL);
        }
        let token = self.next_token;
        let next = token.checked_add(1).ok_or(Errno::ENOMEM)?;
        self.objects.try_insert_io(key, Object { state, token, _host_inode: inode })?;
        self.next_token = next;
        Ok(token)
    }

    fn checked_value(value: u32) -> Result<u32, Errno> {
        if value > SEM_VALUE_MAX { return Err(Errno::EINVAL); }
        Ok(value)
    }

    pub(crate) fn init(
        &mut self,
        key: PsyncKey,
        value: u32,
        inode: Option<Source>,
        parks: &Parks,
    ) -> Result<(), Errno> {
        let value = Self::checked_value(value)?;
        if let Some(sem) = self.objects.get_mut(&key) {
            if sem.busy(key, parks, None) { return Err(Errno::EBUSY); }
            sem.state = State::Semaphore(value);
            return Ok(());
        }
        self.insert(key, State::Semaphore(value), inode)?;
        Ok(())
    }

    fn semaphore(
        &mut self,
        key: PsyncKey,
        initial: u32,
        inode: Option<Source>,
        parks: &Parks,
    ) -> Result<(&mut u32, u64), Errno> {
        if !self.objects.contains_key(&key) {
            if !matches!(key, PsyncKey::File { .. } | PsyncKey::HostFile { .. }) {
                return Err(Errno::EINVAL);
            }
            self.init(key, initial, inode, parks)?;
        }
        let object = self.objects.get_mut(&key).expect("admitted semaphore");
        match &mut object.state {
            State::Semaphore(value) => Ok((value, object.token)),
            _ => Err(Errno::EINVAL),
        }
    }

    pub(crate) fn destroy(
        &mut self,
        key: PsyncKey,
        initial: u32,
        inode: Option<Source>,
        parks: &Parks,
    ) -> Result<(), Errno> {
        let (_, token) = self.semaphore(key, initial, inode, parks)?;
        if parks.psync_has_waiters(token) { return Err(Errno::EBUSY); }
        self.objects.remove(&key);
        Ok(())
    }

    pub(crate) fn getvalue(
        &mut self,
        key: PsyncKey,
        initial: u32,
        inode: Option<Source>,
        parks: &Parks,
    ) -> Result<i32, Errno> {
        Ok(*self.semaphore(key, initial, inode, parks)?.0 as i32)
    }

    pub(crate) fn wait(
        &mut self,
        key: PsyncKey,
        initial: u32,
        inode: Option<Source>,
        parks: &mut Parks,
        pid: u32,
        tid: u32,
        nonblocking: bool,
        deadline: impl FnOnce() -> Result<Option<MonotonicNs>, Errno>,
    ) -> Result<Wait, Errno> {
        let (value, token) = self.semaphore(key, initial, inode, parks)?;
        if *value != 0 {
            *value -= 1;
            return Ok(Wait::Acquired);
        }
        if nonblocking {
            return Err(Errno::EAGAIN);
        }
        // POSIX ignores an invalid deadline when acquisition can succeed
        // immediately. Only inspect it once we know the task would block.
        let deadline = deadline()?;
        parks.park_psync(pid, tid, token, deadline, WaitState::Semaphore).map(Wait::Parked)
    }

    pub(crate) fn post(
        &mut self,
        key: PsyncKey,
        initial: u32,
        inode: Option<Source>,
        parks: &mut Parks,
        now: MonotonicNs,
    ) -> Result<(), Errno> {
        let (value, token) = self.semaphore(key, initial, inode, parks)?;
        if !parks.psync_handoff(token, now) {
            if *value == SEM_VALUE_MAX { return Err(Errno::EOVERFLOW); }
            *value += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: PsyncKey = PsyncKey::Anonymous { object: 3, offset: 8 };

    #[test]
    fn fifo_handoff_keeps_the_permit_out_of_the_count() {
        let mut parks = Parks::new();
        let mut table = PsyncTable::new();
        table.init(KEY, 0, None, &parks).unwrap();
        let first = table.wait(KEY, 0, None, &mut parks, 4, 7, false, || Ok(None)).unwrap();
        assert!(matches!(first, Wait::Parked(_)));
        assert!(matches!(table.wait(KEY, 0, None, &mut parks, 3, 2, false, || Ok(None)), Ok(Wait::Parked(_))));
        table.post(KEY, 0, None, &mut parks, 1).unwrap();
        assert_eq!(parks.take_completions()[0].tid, 7);
        assert_eq!(table.wait(KEY, 0, None, &mut parks, 9, 8, true, || panic!("would not park")), Err(Errno::EAGAIN));
        table.post(KEY, 0, None, &mut parks, 2).unwrap();
        assert_eq!(parks.take_completions()[0].tid, 2);
        assert_eq!(table.getvalue(KEY, 0, None, &parks), Ok(0));
    }

    #[test]
    fn cancelled_and_expired_waits_do_not_consume_a_permit() {
        let mut parks = Parks::new();
        let mut table = PsyncTable::new();
        table.init(KEY, 0, None, &parks).unwrap();
        table.wait(KEY, 0, None, &mut parks, 4, 7, false, || Ok(None)).unwrap();
        table.wait(KEY, 0, None, &mut parks, 3, 2, false, || Ok(Some(10))).unwrap();
        assert_eq!(table.destroy(KEY, 0, None, &parks), Err(Errno::EBUSY));
        assert!(parks.cancel_task(4, 7));
        table.post(KEY, 0, None, &mut parks, 10).unwrap();
        assert_eq!(table.getvalue(KEY, 0, None, &parks), Ok(1));
        parks.expire(10);
        let decisions = parks.take_completions();
        assert_eq!((decisions[0].tid, decisions[0].value), (7, -(Errno::EINTR as i32)));
        assert_eq!((decisions[1].tid, decisions[1].value), (2, -(Errno::ETIMEDOUT as i32)));
        assert_eq!(table.wait(KEY, 0, None, &mut parks, 3, 2, false, || panic!("immediate acquisition")), Ok(Wait::Acquired));
    }

    #[test]
    fn only_file_objects_restart_from_the_reported_initial_value() {
        let parks = Parks::new();
        let mut table = PsyncTable::new();
        let file = PsyncKey::File { dev: 1, ino: 1, generation: 0, offset: 8 };
        assert_eq!(table.getvalue(KEY, 4, None, &parks), Err(Errno::EINVAL));
        assert_eq!(table.getvalue(file, 4, None, &parks), Ok(4));
        assert_eq!(table.getvalue(file, 9, None, &parks), Ok(4));
        assert_eq!(PsyncTable::new().getvalue(file, 4, None, &parks), Ok(4));
    }

    #[test]
    fn allocation_failure_does_not_publish_an_entry_or_consume_its_token() {
        let parks = Parks::new();
        let mut table = PsyncTable::new();
        {
            let _limit = crate::io_buffer::test_budget(crate::io_buffer::IO_MEMORY.usage().0);
            assert_eq!(table.init(KEY, 1, None, &parks), Err(Errno::ENOMEM));
        }
        assert_eq!(table.next_token, 1);
        assert_eq!(table.getvalue(KEY, 0, None, &parks), Err(Errno::EINVAL));
        table.init(KEY, SEM_VALUE_MAX, None, &parks).unwrap();
        assert_eq!(table.post(KEY, 0, None, &mut Parks::new(), 0), Err(Errno::EOVERFLOW));
    }

    #[test]
    fn admission_bound_releases_capacity_on_destroy() {
        let parks = Parks::new();
        let mut table = PsyncTable { object_limit: 1, ..PsyncTable::new() };
        let other = PsyncKey::Anonymous { object: 4, offset: 8 };
        table.init(KEY, 1, None, &parks).unwrap();
        assert_eq!(table.init(other, 1, None, &parks), Err(Errno::ENOMEM));
        table.init(KEY, 2, None, &parks).unwrap();
        table.destroy(KEY, 0, None, &parks).unwrap();
        table.init(other, 1, None, &parks).unwrap();
    }

    fn register(key: PsyncKey) {
        with_table(|table| table.init(key, 1, None, &Parks::new())).unwrap();
    }

    fn live(key: PsyncKey) -> bool {
        with_table(|table| table.objects.contains_key(&key))
    }

    #[test]
    fn anonymous_entries_follow_the_last_fragment_and_mapper() {
        use crate::memory::MemoryManager;
        use wasm_posix_shared::mmap::{MAP_ANONYMOUS, MAP_SHARED, PROT_READ, PROT_WRITE};
        let mut parent = MemoryManager::new();
        let mut child = MemoryManager::new();
        let prot = PROT_READ | PROT_WRITE;
        let flags = MAP_ANONYMOUS | MAP_SHARED;
        let page = 65536;
        let base = parent.mmap_anonymous(0, 3 * page, prot, flags);
        assert_ne!(base, 0);
        let first = parent.psync_mapping_key(base);
        let last = parent.psync_mapping_key(base + 2 * page);
        register(first);
        register(last);
        assert_eq!(child.mmap_anonymous(0, 3 * page, prot, flags), base);
        child.inherit_mapping_backings(parent.mappings());
        parent.munmap(base + page, page).unwrap();
        child.retire_psync();
        assert!(live(first) && live(last));
        parent.munmap(base, page).unwrap();
        assert!(live(first) && live(last));
        parent.munmap(base + 2 * page, page).unwrap();
        assert!(!live(first) && !live(last));
    }

    #[test]
    fn private_entries_follow_the_address_space_borrowed_by_vfork() {
        let mut parent = crate::memory::MemoryManager::new();
        let mut child = crate::memory::MemoryManager::new();
        parent.retain_psync_address_space().unwrap();
        child.inherit_address_space_identity(&parent);
        let key = parent.psync_mapping_key(4096);
        assert_eq!(child.psync_mapping_key(4096), key);
        register(key);
        let old_image = core::mem::replace(&mut child, crate::memory::MemoryManager::new());
        assert_ne!(child.psync_mapping_key(4096), key);
        drop(old_image);
        assert!(live(key));
        parent.retire_psync();
        assert!(!live(key));
    }

    #[test]
    fn sysv_entries_survive_rmid_until_last_detach() {
        const IPC_PRIVATE: i32 = 0;
        const IPC_RMID: i32 = 0;
        let mut ipc = crate::ipc::IpcTable::new();
        let shmid = ipc.shmget(IPC_PRIVATE, 4096, 0o600, 2, 0, 0).unwrap();
        let generation = ipc.shm_generation(shmid).unwrap();
        let key = PsyncKey::Sysv { shmid, generation, offset: 4 };
        ipc.shmat(shmid, 2, 0, 0, 0).unwrap();
        ipc.shmat(shmid, 3, 0, 0, 0).unwrap();
        register(key);
        ipc.shmctl(shmid, IPC_RMID, 2, 0, 0).unwrap();
        ipc.shmdt(shmid, 2).unwrap();
        assert!(live(key));
        ipc.shmdt(shmid, 3).unwrap();
        assert!(!live(key));
    }

    #[test]
    fn memfd_entries_end_with_the_last_pin_and_keep_the_next_generation_distinct() {
        use crate::descriptor_backing::{memfd_inode, release_memfd, with_memfds, MemFdBacking, SharedBackingTable};
        let (index, generation) = with_memfds(|table| {
            let index = table.try_alloc(MemFdBacking::new()).unwrap();
            table.pin(index).unwrap();
            (index, table.generation(index).unwrap())
        });
        let key = PsyncKey::File { dev: 0, ino: memfd_inode(index), generation, offset: 4 };
        register(key);
        assert!(release_memfd(index, SharedBackingTable::release));
        assert!(live(key));
        assert!(release_memfd(index, SharedBackingTable::unpin));
        assert!(!live(key));
        with_memfds(|table| {
            let reused = table.try_alloc(MemFdBacking::new()).unwrap();
            assert_eq!(reused, index);
            assert_ne!(table.generation(reused), Some(generation));
        });
        assert!(release_memfd(index, SharedBackingTable::release));
    }
}
