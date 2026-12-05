//! State transitions of the kernel-backed pthread objects.

use super::{HeldHead, PsyncKey};
use wasm_posix_shared::Errno;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Acquisition {
    Acquired(i32),
    Blocked,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MutexKind {
    Normal,
    Recursive,
    ErrorCheck,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Consistency {
    Consistent,
    OwnerDead,
    NotRecoverable,
}

#[derive(Debug)]
pub(super) struct Condition {
    clock: u32,
    sequence: u64,
}

impl Condition {
    fn new(clock: u32) -> Self {
        Self { clock, sequence: 0 }
    }

    fn notify(&mut self) {
        self.sequence = self.sequence.wrapping_add(1);
    }

    fn clock(&self, requested: u32) -> u32 {
        if requested == COND_USE_ATTRIBUTE_CLOCK {
            self.clock
        } else {
            requested
        }
    }

    fn wait_with_private_mutex(
        &self,
        parks: &mut Parks,
        task: GuestTask,
        token: u64,
        expected: u64,
        deadline: Option<MonotonicNs>,
    ) -> Result<ParkOutcome, Errno> {
        if self.sequence != expected {
            return done(0);
        }
        parks
            .park_psync(
                task.pid,
                task.tid,
                token,
                deadline,
                WaitState::PrivateCondition,
            )
            .map(ParkOutcome::Parked)
    }
}

#[derive(Debug)]
pub(super) struct Mutex {
    pub(super) kind: MutexKind,
    pub(super) robust: bool,
    pub(super) owner: Option<u32>,
    /// Number of acquisitions including the first.
    pub(super) depth: u32,
    consistency: Consistency,
    pub(super) held_head: Option<HeldHead>,
    pub(super) held_prev: Option<PsyncKey>,
    pub(super) held_next: Option<PsyncKey>,
}

impl Mutex {
    pub(super) fn new(kind: MutexKind, robust: bool) -> Self {
        Self {
            kind,
            robust,
            owner: None,
            depth: 0,
            consistency: Consistency::Consistent,
            held_head: None,
            held_prev: None,
            held_next: None,
        }
    }

    pub(super) fn acquire(&mut self, tid: u32, try_only: bool) -> Result<Acquisition, Errno> {
        if self.consistency == Consistency::NotRecoverable {
            return Err(Errno::ENOTRECOVERABLE);
        }
        if let Some(owner) = self.owner {
            if owner == tid {
                match self.kind {
                    MutexKind::Recursive => {
                        // Musl's recursion field counts acquisitions after the
                        // first and is a signed int.
                        if self.depth > i32::MAX as u32 {
                            return Err(Errno::EAGAIN);
                        }
                        self.depth += 1;
                        return Ok(Acquisition::Acquired(0));
                    }
                    MutexKind::ErrorCheck if !try_only => return Err(Errno::EDEADLK),
                    _ => {}
                }
            }
            return Ok(Acquisition::Blocked);
        }

        self.owner = Some(tid);
        self.depth = 1;
        let result = match self.consistency {
            Consistency::OwnerDead => -(Errno::EOWNERDEAD as i32),
            _ => 0,
        };
        Ok(Acquisition::Acquired(result))
    }

    /// True when this unlock ended ownership and can transfer the mutex.
    pub(super) fn release(&mut self, tid: u32) -> Result<bool, Errno> {
        if self.owner != Some(tid) {
            return Err(Errno::EPERM);
        }
        self.depth -= 1;
        if self.depth != 0 {
            return Ok(false);
        }
        self.owner = None;
        if self.consistency == Consistency::OwnerDead {
            self.consistency = Consistency::NotRecoverable;
        }
        Ok(true)
    }

    pub(super) fn consistent(&mut self, tid: u32) -> Result<(), Errno> {
        if self.consistency != Consistency::OwnerDead {
            return Err(Errno::EINVAL);
        }
        if self.owner != Some(tid) {
            return Err(Errno::EPERM);
        }
        self.consistency = Consistency::Consistent;
        Ok(())
    }

    pub(super) fn owner_died(&mut self, tid: u32) {
        assert!(self.robust && self.owner == Some(tid));
        self.owner = None;
        self.depth = 0;
        self.consistency = Consistency::OwnerDead;
    }
}

#[derive(Debug)]
struct ReaderCount(u32);

impl MapMemory for ReaderCount {
    fn heap_bytes(&self) -> Result<usize, Errno> {
        Ok(0)
    }
}

#[derive(Debug, Default)]
pub(super) struct RwLock {
    pub(super) writer: Option<u32>,
    pub(super) readers: u32,
    reader_owners: crate::PreparedMap<u32, ReaderCount>,
}

impl RwLock {
    pub(super) fn read(&mut self, tid: u32, writer_waiting: bool) -> Result<Acquisition, Errno> {
        if self.writer.is_some() || (writer_waiting && !self.reader_owners.contains_key(&tid)) {
            return Ok(Acquisition::Blocked);
        }
        if self.readers == i32::MAX as u32 - 1 {
            return Err(Errno::EAGAIN);
        }
        if let Some(count) = self.reader_owners.get_mut(&tid) {
            count.0 += 1;
        } else {
            self.reader_owners
                .try_insert_io(tid, ReaderCount(1))
                .map_err(|_| Errno::EAGAIN)?;
        }
        self.readers += 1;
        Ok(Acquisition::Acquired(0))
    }

    pub(super) fn write(&mut self, tid: u32) -> Acquisition {
        if self.writer.is_some() || self.readers != 0 {
            return Acquisition::Blocked;
        }
        self.writer = Some(tid);
        Acquisition::Acquired(0)
    }

    pub(super) fn release(&mut self, tid: u32) -> Result<(), Errno> {
        if let Some(writer) = self.writer {
            if writer != tid {
                return Err(Errno::EPERM);
            }
            self.writer = None;
        } else {
            let count = self.reader_owners.get_mut(&tid).ok_or(Errno::EPERM)?;
            count.0 -= 1;
            if count.0 == 0 {
                self.reader_owners.remove(&tid);
            }
            self.readers -= 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_death_keeps_ownership_until_consistent_or_unrecoverable() {
        let mut mutex = Mutex::new(MutexKind::ErrorCheck, true);
        assert_eq!(mutex.acquire(20, false), Ok(Acquisition::Acquired(0)));
        assert_eq!(mutex.acquire(20, false), Err(Errno::EDEADLK));
        assert_eq!(mutex.acquire(20, true), Ok(Acquisition::Blocked));
        assert_eq!(mutex.release(30), Err(Errno::EPERM));
        mutex.owner_died(20);
        assert_eq!(
            mutex.acquire(30, false),
            Ok(Acquisition::Acquired(-(Errno::EOWNERDEAD as i32)))
        );
        assert_eq!(mutex.acquire(40, false), Ok(Acquisition::Blocked));
        assert_eq!(mutex.consistent(40), Err(Errno::EPERM));
        assert_eq!(mutex.consistent(30), Ok(()));
        assert_eq!(mutex.release(30), Ok(true));
        assert_eq!(mutex.acquire(40, false), Ok(Acquisition::Acquired(0)));
        mutex.owner_died(40);
        assert_eq!(
            mutex.acquire(20, false),
            Ok(Acquisition::Acquired(-(Errno::EOWNERDEAD as i32)))
        );
        assert_eq!(mutex.release(20), Ok(true));
        assert_eq!(mutex.acquire(30, false), Err(Errno::ENOTRECOVERABLE));
    }

    #[test]
    fn recursive_mutex_releases_after_the_last_unlock() {
        let mut mutex = Mutex::new(MutexKind::Recursive, false);
        assert_eq!(mutex.acquire(20, false), Ok(Acquisition::Acquired(0)));
        assert_eq!(mutex.acquire(20, false), Ok(Acquisition::Acquired(0)));
        assert_eq!(mutex.acquire(30, false), Ok(Acquisition::Blocked));
        assert_eq!(mutex.release(20), Ok(false));
        assert_eq!(mutex.release(20), Ok(true));
        assert_eq!(mutex.acquire(30, false), Ok(Acquisition::Acquired(0)));
    }

    fn anonymous(offset: u64) -> PsyncKey {
        PsyncKey::Anonymous { object: 1, offset }
    }

    fn robust_mutex(table: &mut PsyncTable, key: PsyncKey) -> u64 {
        table
            .insert(key, State::Mutex(Mutex::new(MutexKind::Normal, true)), None)
            .unwrap()
    }

    #[test]
    fn owner_death_unlinks_multiple_mutexes_and_hands_off_to_oldest_waiter() {
        let mut table = PsyncTable::new();
        let mut parks = Parks::new();
        let owner = HeldHead::try_new().unwrap();
        let first = HeldHead::try_new().unwrap();
        let second = HeldHead::try_new().unwrap();
        let a = anonymous(0);
        let b = anonymous(64);
        let c = anonymous(128);
        let token_a = robust_mutex(&mut table, a);
        robust_mutex(&mut table, b);
        robust_mutex(&mut table, c);
        for key in [a, b, c] {
            assert_eq!(
                table.acquire_mutex(key, 10, Some(owner.clone()), false),
                Ok(Acquisition::Acquired(0))
            );
        }
        assert_eq!(owner.first(), Some(c));
        table.unlock_mutex(b, 10, &mut parks, 0).unwrap();
        assert_eq!(table.mutex(c).held_next, Some(a));
        assert_eq!(table.mutex(a).held_prev, Some(c));
        parks
            .park_psync(
                2,
                20,
                token_a,
                None,
                WaitState::Mutex {
                    head: Some(first.clone()),
                },
            )
            .unwrap();
        parks
            .park_psync(
                3,
                30,
                token_a,
                None,
                WaitState::Mutex {
                    head: Some(second.clone()),
                },
            )
            .unwrap();

        table.retire_task(&mut parks, 10, Some(&owner), 0);
        assert_eq!(owner.first(), None);
        assert_eq!(first.first(), Some(a));
        assert_eq!(second.first(), None);
        assert_eq!(table.mutex(a).owner, Some(20));
        assert_eq!(table.mutex(c).consistency, Consistency::OwnerDead);
        let completed = parks.take_completions();
        assert_eq!(completed.len(), 1);
        assert_eq!(
            (completed[0].pid, completed[0].tid, completed[0].value),
            (2, 20, -(Errno::EOWNERDEAD as i32))
        );

        table.mutex(a).consistent(20).unwrap();
        table.unlock_mutex(a, 20, &mut parks, 0).unwrap();
        assert_eq!(first.first(), None);
        assert_eq!(second.first(), Some(a));
        assert_eq!(parks.take_completions()[0].tid, 30);
    }

    #[test]
    fn owner_can_destroy_a_robust_mutex_without_waiters() {
        let mut table = PsyncTable::new();
        let parks = Parks::new();
        let key = anonymous(0);
        robust_mutex(&mut table, key);
        let head = HeldHead::try_new().unwrap();
        table
            .acquire_mutex(key, 10, Some(head.clone()), false)
            .unwrap();
        let fresh = || State::Mutex(Mutex::new(MutexKind::Normal, true));
        assert_eq!(
            table.pthread_destroy(key, fresh(), None, &parks, 20),
            Err(Errno::EBUSY)
        );
        table
            .pthread_destroy(key, fresh(), None, &parks, 10)
            .unwrap();
        assert_eq!(head.first(), None);
        assert!(!table.objects.contains_key(&key));
    }

    #[test]
    fn condition_cancellation_requeues_behind_mutex_waiters_and_retains_channel() {
        let mut table = PsyncTable::new();
        let mut parks = Parks::new();
        let mutex = anonymous(0);
        let mutex_token = table
            .insert(
                mutex,
                State::Mutex(Mutex::new(MutexKind::ErrorCheck, false)),
                None,
            )
            .unwrap();
        let cond_token = table
            .insert(
                anonymous(64),
                State::Condition(Condition::new(CLOCK_MONOTONIC)),
                None,
            )
            .unwrap();
        table.acquire_mutex(mutex, 10, None, false).unwrap();
        let condition_channel = parks
            .park_psync(
                3,
                30,
                cond_token,
                Some(10),
                WaitState::Condition { mutex, head: None },
            )
            .unwrap();
        let mutex_channel = parks
            .park_psync(2, 20, mutex_token, None, WaitState::Mutex { head: None })
            .unwrap();
        let id = parks.psync_task_waiter(3, 30).unwrap();
        let cancelled = wasm_posix_shared::wait_completion_wire::FLAG_CANCELLED;
        assert!(table.finish_condition(&mut parks, id, ConditionWake::Cancelled, 0));
        assert!(parks.expire(20).is_empty());
        assert!(parks.take_completions().is_empty());

        table.unlock_mutex(mutex, 10, &mut parks, 20).unwrap();
        let completed = parks.take_completions();
        assert_eq!(
            (completed[0].generation, completed[0].tid),
            (mutex_channel, 20)
        );
        assert_eq!(table.mutex(mutex).owner, Some(20));
        table.unlock_mutex(mutex, 20, &mut parks, 20).unwrap();
        let completed = parks.take_completions();
        assert_eq!(
            (
                completed[0].generation,
                completed[0].tid,
                completed[0].flags
            ),
            (condition_channel, 30, cancelled)
        );
        assert_eq!(completed[0].value, -(Errno::EINTR as i32));
        assert_eq!(table.mutex(mutex).owner, Some(30));
    }

    #[test]
    fn cancellation_after_notification_leaves_the_notification_deliverable() {
        let mut table = PsyncTable::new();
        let mut parks = Parks::new();
        let mutex = anonymous(0);
        table
            .insert(
                mutex,
                State::Mutex(Mutex::new(MutexKind::Normal, false)),
                None,
            )
            .unwrap();
        let cond = table
            .insert(
                anonymous(64),
                State::Condition(Condition::new(CLOCK_MONOTONIC)),
                None,
            )
            .unwrap();
        table.acquire_mutex(mutex, 10, None, false).unwrap();
        parks
            .park_psync(
                2,
                20,
                cond,
                None,
                WaitState::Condition { mutex, head: None },
            )
            .unwrap();
        let id = parks.psync_task_waiter(2, 20).unwrap();
        assert!(table.finish_condition(&mut parks, id, ConditionWake::Notified, 0));
        assert!(table.finish_condition(&mut parks, id, ConditionWake::Cancelled, 0));
        assert!(parks.take_completions().is_empty());
        table.unlock_mutex(mutex, 10, &mut parks, 0).unwrap();
        let completed = parks.take_completions();
        assert_eq!(
            (completed[0].tid, completed[0].value, completed[0].flags),
            (20, 0, 0)
        );
        assert_eq!(table.mutex(mutex).owner, Some(20));
    }

    #[test]
    fn private_mutex_wait_observes_a_notification_between_snapshot_and_park() {
        let mut parks = Parks::new();
        let mut condition = Condition::new(CLOCK_MONOTONIC);
        let task = GuestTask::wasm32(1, 10);
        let token = 3;
        let expected = condition.sequence;
        condition.notify();
        assert!(matches!(
            condition.wait_with_private_mutex(&mut parks, task, token, expected, None),
            Ok(ParkOutcome::Done(0))
        ));
        assert!(!parks.psync_has_waiters(token));

        assert!(matches!(
            condition.wait_with_private_mutex(&mut parks, task, token, condition.sequence, Some(5)),
            Ok(ParkOutcome::Parked(_))
        ));
        assert!(matches!(
            parks.psync_next(token, 4, |_| true),
            Some((_, 10, WaitState::PrivateCondition))
        ));
        parks.expire(5);
        let completion = &parks.take_completions()[0];
        assert_eq!(
            (completion.tid, completion.value),
            (10, -(Errno::ETIMEDOUT as i32))
        );
    }

    #[test]
    fn barrier_completes_an_interrupted_arrival_in_its_original_round() {
        let mut table = PsyncTable::new();
        let mut parks = Parks::new();
        let barrier = anonymous(0);
        table
            .insert(
                barrier,
                State::Barrier {
                    count: 2,
                    arrivals: 0,
                    round: 0,
                },
                None,
            )
            .unwrap();
        let a = GuestTask::wasm32(1, 10);
        let b = GuestTask::wasm32(2, 20);
        assert!(matches!(
            table.wait_barrier(barrier, &mut parks, a),
            Ok(ParkOutcome::Parked(_))
        ));
        let id = parks.psync_task_waiter(1, 10).unwrap();
        parks.psync_fail(id, -(Errno::EINTR as i32));
        assert_eq!(parks.take_completions()[0].value, -(Errno::EINTR as i32));

        assert!(matches!(
            table.wait_barrier(barrier, &mut parks, b),
            Ok(ParkOutcome::Done(1))
        ));
        assert!(matches!(
            table.wait_barrier(barrier, &mut parks, a),
            Ok(ParkOutcome::Done(0))
        ));
        assert!(matches!(
            table.wait_barrier(barrier, &mut parks, a),
            Ok(ParkOutcome::Parked(_))
        ));
        assert!(matches!(
            table.wait_barrier(barrier, &mut parks, b),
            Ok(ParkOutcome::Done(1))
        ));
        assert_eq!(parks.take_completions()[0].tid, 10);
    }

    #[test]
    fn fresh_file_mutex_has_its_initial_attributes_after_table_reset() {
        let mut table = PsyncTable::new();
        let key = PsyncKey::File {
            dev: 1,
            ino: 2,
            generation: 3,
            offset: 64,
        };
        table
            .pthread_object(
                key,
                State::Mutex(Mutex::new(MutexKind::ErrorCheck, true)),
                None,
            )
            .unwrap();
        let head = HeldHead::try_new().unwrap();
        table
            .acquire_mutex(key, 10, Some(head.clone()), false)
            .unwrap();

        let mut restarted = PsyncTable::new();
        restarted
            .pthread_object(
                key,
                State::Mutex(Mutex::new(MutexKind::ErrorCheck, true)),
                None,
            )
            .unwrap();
        let mutex = restarted.mutex(key);
        assert_eq!(mutex.kind, MutexKind::ErrorCheck);
        assert!(mutex.robust);
        assert_eq!(mutex.owner, None);
        assert_eq!(mutex.consistency, Consistency::Consistent);
    }

    #[test]
    fn waiting_writer_prevents_new_readers() {
        let mut lock = RwLock::default();
        assert_eq!(lock.read(20, false), Ok(Acquisition::Acquired(0)));
        assert_eq!(lock.read(30, false), Ok(Acquisition::Acquired(0)));
        assert_eq!(lock.write(40), Acquisition::Blocked);
        assert_eq!(lock.read(40, true), Ok(Acquisition::Blocked));
        assert_eq!(lock.read(20, true), Ok(Acquisition::Acquired(0)));
        lock.release(20).unwrap();
        lock.release(20).unwrap();
        lock.release(30).unwrap();
        assert_eq!(lock.write(40), Acquisition::Acquired(0));
        assert_eq!(lock.read(20, false), Ok(Acquisition::Blocked));
        assert_eq!(lock.release(20), Err(Errno::EPERM));
        lock.release(40).unwrap();
        assert_eq!(lock.read(20, false), Ok(Acquisition::Acquired(0)));
    }
}

use super::{ConditionWake, Object, PsyncTable, Request, State, WaitState, with_table};
use crate::prepared_map::MapMemory;
use crate::private_mapping::Source;
use crate::process::{HostIO, Process};
use crate::syscalls::{GuestTask, ParkOutcome};
use crate::wait_park::Parks;
use crate::wait_queue::{MonotonicNs, WaiterId};
use wasm_posix_shared::clock::{CLOCK_MONOTONIC, CLOCK_REALTIME};
use wasm_posix_shared::program_extensions::psync_v1::*;

pub(super) fn supports(opcode: u32) -> bool {
    matches!(opcode, MUTEX_INIT..=MUTEX_CONSISTENT | COND_INIT..=COND_WAIT_PRIVATE
        | RWLOCK_INIT..=RWLOCK_UNLOCK | BARRIER_INIT..=BARRIER_WAIT | SPIN_INIT..=SPIN_UNLOCK)
}

#[derive(Clone, Copy)]
struct Location {
    key: PsyncKey,
    address: usize,
}

impl Location {
    fn resolve(
        proc: &Process,
        host: &mut dyn HostIO,
        pid: u32,
        address: usize,
    ) -> Result<Self, Errno> {
        if address == 0 || address & 3 != 0 {
            return Err(Errno::EINVAL);
        }
        if host.proc_validate_range(
            pid as i32,
            address as u64,
            4,
            wasm_posix_shared::ProcessMemoryAccess::Read,
        ) < 0
        {
            return Err(Errno::EFAULT);
        }
        let key = proc.psync_key(
            unsafe { crate::ipc::global_ipc_table() },
            unsafe { crate::memory::global_shared_mapping_table() },
            address,
        )?;
        Ok(Self { key, address })
    }

    fn inode(self, proc: &Process) -> Option<Source> {
        if matches!(self.key, PsyncKey::HostFile { .. }) {
            proc.memory.psync_host_inode(self.address)
        } else {
            None
        }
    }
}

fn mutex_from_attributes(attributes: u32) -> Result<Mutex, Errno> {
    let kind = match attributes & !MUTEX_ATTR_ROBUST {
        MUTEX_TYPE_NORMAL => MutexKind::Normal,
        MUTEX_TYPE_RECURSIVE => MutexKind::Recursive,
        MUTEX_TYPE_ERRORCHECK => MutexKind::ErrorCheck,
        _ => return Err(Errno::EINVAL),
    };
    Ok(Mutex::new(kind, attributes & MUTEX_ATTR_ROBUST != 0))
}

fn validate_clock(clock: u32) -> Result<(), Errno> {
    if matches!(clock, CLOCK_MONOTONIC | CLOCK_REALTIME) {
        Ok(())
    } else {
        Err(Errno::EINVAL)
    }
}

fn now_if_timed(parked: &mut Parks, host: &mut dyn HostIO) -> Result<MonotonicNs, Errno> {
    if parked.has_deadline() {
        crate::wait_park::now_ns(host)
    } else {
        Ok(i64::MIN)
    }
}

fn timeout_at(
    host: &mut dyn HostIO,
    task: GuestTask,
    clock: u32,
    address: u64,
) -> Result<Option<MonotonicNs>, Errno> {
    if address == 0 {
        return Ok(None);
    }
    super::absolute_deadline(host, task, address, clock).map(Some)
}

fn done(value: i32) -> Result<ParkOutcome, Errno> {
    Ok(ParkOutcome::Done(value))
}

#[derive(Clone, Copy)]
pub(super) struct BarrierMember {
    pub(super) object: PsyncKey,
    round: u64,
}

impl MapMemory for BarrierMember {
    fn heap_bytes(&self) -> Result<usize, Errno> {
        Ok(0)
    }
}

impl PsyncTable {
    fn pthread_object(
        &mut self,
        key: PsyncKey,
        fresh: State,
        inode: Option<Source>,
    ) -> Result<&mut Object, Errno> {
        if !self.objects.contains_key(&key) {
            if !matches!(key, PsyncKey::File { .. } | PsyncKey::HostFile { .. }) {
                return Err(Errno::EINVAL);
            }
            self.insert(key, fresh, inode)?;
            return Ok(self.objects.get_mut(&key).expect("admitted psync object"));
        }

        let object = self.objects.get_mut(&key).expect("live psync object");
        if core::mem::discriminant(&object.state) != core::mem::discriminant(&fresh) {
            return Err(Errno::EINVAL);
        }
        Ok(object)
    }

    fn pthread_init(
        &mut self,
        key: PsyncKey,
        state: State,
        inode: Option<Source>,
        parks: &Parks,
    ) -> Result<(), Errno> {
        if let Some(object) = self.objects.get_mut(&key) {
            if object.busy(key, parks, None) {
                return Err(Errno::EBUSY);
            }
            object.state = state;
        } else {
            self.insert(key, state, inode)?;
        }
        Ok(())
    }

    fn pthread_destroy(
        &mut self,
        key: PsyncKey,
        fresh: State,
        inode: Option<Source>,
        parks: &Parks,
        tid: u32,
    ) -> Result<(), Errno> {
        let object = self.pthread_object(key, fresh, inode)?;
        if object.busy(key, parks, Some(tid)) {
            return Err(Errno::EBUSY);
        }
        if matches!(&object.state, State::Mutex(_)) {
            self.unlink_held(key);
        }
        self.objects.remove(&key);
        Ok(())
    }

    fn condition(&mut self, key: PsyncKey) -> &mut Condition {
        let object = self.objects.get_mut(&key).expect("live condition");
        let State::Condition(condition) = &mut object.state else {
            unreachable!("typed condition");
        };
        condition
    }

    fn mutex(&mut self, key: PsyncKey) -> &mut Mutex {
        let object = self.objects.get_mut(&key).expect("live mutex");
        let State::Mutex(mutex) = &mut object.state else {
            unreachable!("typed mutex")
        };
        mutex
    }

    /// Held links and the task head have already been admitted. Acquiring or
    /// releasing a robust mutex never allocates list storage.
    fn link_held(&mut self, key: PsyncKey, head: HeldHead) {
        let next = head.first();
        let mutex = self.mutex(key);
        debug_assert!(mutex.held_head.is_none());
        mutex.held_head = Some(head.clone());
        mutex.held_prev = None;
        mutex.held_next = next;
        if let Some(next) = next {
            self.mutex(next).held_prev = Some(key);
        }
        head.set_first(Some(key));
    }

    pub(super) fn unlink_held(&mut self, key: PsyncKey) {
        let mutex = self.mutex(key);
        let Some(head) = mutex.held_head.take() else {
            return;
        };
        let previous = mutex.held_prev.take();
        let next = mutex.held_next.take();
        if let Some(previous) = previous {
            self.mutex(previous).held_next = next;
        } else {
            head.set_first(next);
        }
        if let Some(next) = next {
            self.mutex(next).held_prev = previous;
        }
    }

    fn acquire_mutex(
        &mut self,
        key: PsyncKey,
        tid: u32,
        head: Option<HeldHead>,
        try_only: bool,
    ) -> Result<Acquisition, Errno> {
        let mutex = self.mutex(key);
        let link = mutex.robust && mutex.owner.is_none();
        if link && head.is_none() {
            return Err(Errno::EINVAL);
        }
        let result = mutex.acquire(tid, try_only)?;
        if link && matches!(result, Acquisition::Acquired(_)) {
            self.link_held(key, head.expect("admitted robust head"));
        }
        Ok(result)
    }

    fn wake_mutex(&mut self, key: PsyncKey, parks: &mut Parks, now: MonotonicNs) {
        let Some(object) = self.objects.get(&key) else {
            return;
        };
        let token = object.token;
        if self.mutex(key).owner.is_some() {
            return;
        }
        while let Some((id, tid, state)) = parks.psync_next(token, now, |_| true) {
            let (head, result, flags) = match state {
                WaitState::Mutex { head } => (head, 0, 0),
                WaitState::ConditionMutex { head, wake, .. } => {
                    let (result, flags) = wake.completion();
                    (head, result, flags)
                }
                _ => unreachable!("mutex token has only mutex waiters"),
            };
            match self.acquire_mutex(key, tid, head, false) {
                Ok(Acquisition::Acquired(status)) => {
                    parks.psync_finish(
                        id,
                        token,
                        if flags != 0 || status == 0 {
                            result
                        } else {
                            status
                        },
                        flags,
                    );
                    break;
                }
                Err(error) => parks.psync_finish(id, token, -(error as i32), 0),
                Ok(Acquisition::Blocked) => unreachable!("only an unowned mutex is handed off"),
            }
        }
    }

    fn unlock_mutex(
        &mut self,
        key: PsyncKey,
        tid: u32,
        parks: &mut Parks,
        now: MonotonicNs,
    ) -> Result<(), Errno> {
        if self.mutex(key).release(tid)? {
            self.unlink_held(key);
            self.wake_mutex(key, parks, now);
        }
        Ok(())
    }

    fn finish_condition(
        &mut self,
        parks: &mut Parks,
        id: WaiterId,
        wake: ConditionWake,
        now: MonotonicNs,
    ) -> bool {
        let Some(state) = parks.psync_cond_state(id) else {
            return false;
        };
        let (mutex, head) = match state {
            WaitState::Condition { mutex, head } => (mutex, head),
            WaitState::ConditionMutex {
                wake: ConditionWake::Notified,
                ..
            } => {
                // A condition notification already won the race. Return it
                // after reacquisition and leave cancellation pending.
                return true;
            }
            WaitState::ConditionMutex { mutex, head, .. } => (mutex, head),
            _ => unreachable!(),
        };
        let Some(object) = self.objects.get(&mutex) else {
            parks.psync_fail(id, -(Errno::EINVAL as i32));
            return true;
        };
        let token = object.token;
        parks.psync_requeue(
            id,
            token,
            WaitState::ConditionMutex {
                mutex,
                head: head.clone(),
                wake,
            },
        );
        // Recursive mutexes may retain ownership across the condition's
        // implicit unlock. Restore the released recursion in place.
        let tid = parks.psync_parked_tid(id).expect("retargeted park");
        if self.mutex(mutex).owner == Some(tid) {
            let status = match self.acquire_mutex(mutex, tid, head, false) {
                Ok(Acquisition::Acquired(status)) => status,
                Err(error) => -(error as i32),
                Ok(Acquisition::Blocked) => unreachable!("recursive mutex relock"),
            };
            let (result, flags) = wake.completion();
            parks.psync_finish(id, token, if status == 0 { result } else { status }, flags);
        } else {
            self.wake_mutex(mutex, parks, now);
        }
        true
    }

    fn wake_rw(&mut self, key: PsyncKey, parks: &mut Parks, now: MonotonicNs) {
        let object = self.objects.get_mut(&key).expect("live rwlock");
        let State::RwLock(rw) = &mut object.state else {
            unreachable!("typed rwlock")
        };
        if rw.writer.is_some() {
            return;
        }
        if let Some((id, tid, _)) = parks.psync_next(object.token, now, |wait| {
            matches!(wait, WaitState::Write { .. })
        }) {
            if rw.write(tid) == Acquisition::Acquired(0) {
                parks.psync_finish(id, object.token, 0, 0);
            }
            return;
        }
        while let Some((id, tid, _)) =
            parks.psync_next(object.token, now, |wait| *wait == WaitState::Read)
        {
            let value = match rw.read(tid, false) {
                Ok(Acquisition::Acquired(0)) => 0,
                Err(error) => -(error as i32),
                _ => unreachable!("readers share an unowned rwlock"),
            };
            parks.psync_finish(id, object.token, value, 0);
        }
    }

    fn wait_barrier(
        &mut self,
        key: PsyncKey,
        park: &mut Parks,
        task: GuestTask,
    ) -> Result<ParkOutcome, Errno> {
        let object = self.objects.get_mut(&key).expect("live barrier");
        let State::Barrier {
            count,
            arrivals,
            round,
        } = &mut object.state
        else {
            unreachable!("typed barrier")
        };
        if let Some(member) = self.barrier_members.get(&task.tid) {
            if member.object != key {
                return Err(Errno::EINVAL);
            }
            if member.round != *round {
                self.barrier_members.remove(&task.tid);
                return done(0);
            }
            return park
                .park_psync(task.pid, task.tid, object.token, None, WaitState::Barrier)
                .map(ParkOutcome::Parked);
        }
        if *arrivals + 1 == *count {
            *arrivals = 0;
            *round = round.checked_add(1).expect("barrier round exhausted");
            while let Some((id, tid, _)) = park.psync_next(object.token, i64::MIN, |_| true) {
                self.barrier_members.remove(&tid);
                park.psync_finish(id, object.token, 0, 0);
            }
            return done(BARRIER_SERIAL as i32);
        }
        self.barrier_members.try_insert_io(
            task.tid,
            BarrierMember {
                object: key,
                round: *round,
            },
        )?;
        match park.park_psync(task.pid, task.tid, object.token, None, WaitState::Barrier) {
            Ok(generation) => {
                *arrivals += 1;
                Ok(ParkOutcome::Parked(generation))
            }
            Err(error) => {
                self.barrier_members.remove(&task.tid);
                Err(error)
            }
        }
    }

    fn retire_task(
        &mut self,
        parks: &mut Parks,
        tid: u32,
        head: Option<&HeldHead>,
        now: MonotonicNs,
    ) {
        if let Some(member) = self.barrier_members.remove(&tid) {
            if let Some(Object {
                state: State::Barrier {
                    arrivals, round, ..
                },
                ..
            }) = self.objects.get_mut(&member.object)
            {
                if member.round == *round {
                    *arrivals -= 1;
                }
            }
        }
        if let Some(head) = head {
            while let Some(key) = head.first() {
                self.unlink_held(key);
                self.mutex(key).owner_died(tid);
                self.wake_mutex(key, parks, now);
            }
        }
    }
}

impl Object {
    pub(super) fn busy(&self, key: PsyncKey, parks: &Parks, destroying_tid: Option<u32>) -> bool {
        if parks.psync_has_waiters(self.token) {
            return true;
        }
        match &self.state {
            State::Mutex(mutex) => {
                // Musl permits the owner to destroy its robust mutex. Keep
                // that behavior if no parked or requeued waiter relies on it.
                let owner_may_destroy =
                    mutex.robust && destroying_tid.is_some() && mutex.owner == destroying_tid;
                (mutex.owner.is_some() && !owner_may_destroy) || parks.psync_cond_refers_to(key)
            }
            State::RwLock(rw) => rw.writer.is_some() || rw.readers != 0,
            State::Barrier { arrivals, .. } => *arrivals != 0,
            State::Spin(owner) => owner.is_some(),
            _ => false,
        }
    }
}

pub(crate) fn writer_departed(parks: &mut Parks, key: PsyncKey, now: MonotonicNs) {
    with_table(|table| {
        if matches!(
            table.objects.get(&key).map(|object| &object.state),
            Some(State::RwLock(_))
        ) {
            table.wake_rw(key, parks, now);
        }
    });
}

pub(crate) fn condition_ended(
    parks: &mut Parks,
    id: WaiterId,
    wake: ConditionWake,
    now: MonotonicNs,
) -> bool {
    with_table(|table| table.finish_condition(parks, id, wake, now))
}

pub(crate) fn retire_thread(task: &Process, tid: u32, now: MonotonicNs) {
    if task.psync_admitted {
        with_table(|table| {
            crate::wait_park::with(|parks| table.retire_task(parks, tid, task.psync_head(tid), now))
        });
    }
}

pub(crate) fn retire_process(task: &Process, now: MonotonicNs) {
    if task.psync_admitted {
        with_table(|table| {
            crate::wait_park::with(|parks| {
                for (tid, head) in task.psync_task_heads() {
                    table.retire_task(parks, tid, head, now);
                }
            })
        });
    }
}

fn read_condition_packet<const N: usize>(
    host: &mut dyn HostIO,
    task: GuestTask,
    address: u64,
) -> Result<[u8; N], Errno> {
    let mut packet = [0; N];
    if address == 0 || host.proc_read_bytes(task.pid as i32, address, &mut packet) < 0 {
        return Err(Errno::EFAULT);
    }
    Ok(packet)
}

fn condition_field(packet: &[u8], offset: u32) -> u64 {
    let offset = offset as usize;
    u64::from_le_bytes(
        packet[offset..offset + 8]
            .try_into()
            .expect("psync wire field"),
    )
}

fn condition_pointer(task: GuestTask, address: u64) -> Result<usize, Errno> {
    if task.pointer_width == 4 && address > u32::MAX as u64 {
        return Err(Errno::EFAULT);
    }
    usize::try_from(address).map_err(|_| Errno::EFAULT)
}

struct CondWait {
    mutex: Location,
    attributes: u32,
    deadline: u64,
}

fn read_cond_wait(
    proc: &Process,
    host: &mut dyn HostIO,
    task: GuestTask,
    address: u64,
) -> Result<CondWait, Errno> {
    let packet = read_condition_packet::<{ COND_WAIT_BYTES as usize }>(host, task, address)?;
    let mutex_address = condition_pointer(task, condition_field(&packet, COND_WAIT_MUTEX_OFFSET))?;
    let mutex = Location::resolve(proc, host, task.pid, mutex_address)?;
    let attributes = u32::try_from(condition_field(&packet, COND_WAIT_MUTEX_ATTR_OFFSET))
        .map_err(|_| Errno::EINVAL)?;
    let deadline =
        condition_pointer(task, condition_field(&packet, COND_WAIT_DEADLINE_OFFSET))? as u64;
    Ok(CondWait {
        mutex,
        attributes,
        deadline,
    })
}

pub(super) fn request(
    proc: &mut Process,
    host: &mut dyn HostIO,
    task: GuestTask,
    request: Request,
) -> Result<ParkOutcome, Errno> {
    let opcode = request.opcode;
    let location = Location::resolve(proc, host, task.pid, request.address)?;
    let key = location.key;
    let initial = matches!(
        opcode,
        MUTEX_INIT | COND_INIT | RWLOCK_INIT | BARRIER_INIT | SPIN_INIT
    );
    if initial && matches!(key, PsyncKey::Private { .. }) {
        proc.memory.retain_psync_address_space()?;
    }
    let fresh = match opcode {
        MUTEX_INIT..=MUTEX_CONSISTENT => State::Mutex(mutex_from_attributes(request.initial)?),
        COND_INIT..=COND_WAIT_PRIVATE => {
            validate_clock(request.initial)?;
            State::Condition(Condition::new(request.initial))
        }
        RWLOCK_INIT..=RWLOCK_UNLOCK => State::RwLock(RwLock::default()),
        BARRIER_INIT..=BARRIER_WAIT => {
            if request.initial == 0 || request.initial > i32::MAX as u32 {
                return Err(Errno::EINVAL);
            }
            State::Barrier {
                count: request.initial,
                arrivals: 0,
                round: 0,
            }
        }
        SPIN_INIT..=SPIN_UNLOCK => State::Spin(None),
        _ => return Err(Errno::ENOSYS),
    };
    let clock = request.clock;
    if matches!(opcode, MUTEX_LOCK | RWLOCK_RDLOCK | RWLOCK_WRLOCK)
        || (matches!(opcode, COND_WAIT | COND_WAIT_PRIVATE) && clock != COND_USE_ATTRIBUTE_CLOCK)
    {
        validate_clock(clock)?;
    }
    let cond = (opcode == COND_WAIT)
        .then(|| read_cond_wait(proc, host, task, request.deadline))
        .transpose()?;
    let inode = location.inode(proc);
    with_table(|table| {
        crate::wait_park::with(|parks| {
            if initial {
                table.pthread_init(key, fresh, inode, parks)?;
                return done(0);
            }
            if matches!(
                opcode,
                MUTEX_DESTROY | COND_DESTROY | RWLOCK_DESTROY | BARRIER_DESTROY | SPIN_DESTROY
            ) {
                table.pthread_destroy(key, fresh, inode, parks, task.tid)?;
                return done(0);
            }
            let token = table.pthread_object(key, fresh, inode)?.token;
            match opcode {
                MUTEX_LOCK | MUTEX_TRYLOCK => {
                    let try_only = opcode == MUTEX_TRYLOCK;
                    let head = table
                        .mutex(key)
                        .robust
                        .then(|| proc.psync_head(task.tid).cloned())
                        .flatten();
                    match table.acquire_mutex(key, task.tid, head.clone(), try_only)? {
                        Acquisition::Acquired(value) => done(value),
                        Acquisition::Blocked if try_only => Err(Errno::EBUSY),
                        Acquisition::Blocked => parks
                            .park_psync(
                                task.pid,
                                task.tid,
                                token,
                                timeout_at(host, task, clock, request.deadline)?,
                                WaitState::Mutex { head },
                            )
                            .map(ParkOutcome::Parked),
                    }
                }
                MUTEX_UNLOCK => {
                    let now = now_if_timed(parks, host)?;
                    table.unlock_mutex(key, task.tid, parks, now)?;
                    done(0)
                }
                MUTEX_CONSISTENT => {
                    table.mutex(key).consistent(task.tid)?;
                    done(0)
                }
                COND_WAIT => {
                    let cond = cond.expect("captured condition request");
                    let mutex_key = cond.mutex.key;
                    let fresh_mutex = mutex_from_attributes(cond.attributes)?;
                    table.pthread_object(
                        mutex_key,
                        State::Mutex(fresh_mutex),
                        cond.mutex.inode(proc),
                    )?;
                    let clock = table.condition(key).clock(clock);
                    let mutex = table.mutex(mutex_key);
                    if mutex.owner != Some(task.tid) {
                        return Err(Errno::EPERM);
                    }
                    if parks
                        .psync_next(token, i64::MIN, |wait| {
                            matches!(wait,
                    WaitState::Condition { mutex, .. } if *mutex != mutex_key)
                        })
                        .is_some()
                    {
                        return Err(Errno::EINVAL);
                    }
                    let (deadline, expired) = match timeout_at(host, task, clock, cond.deadline) {
                        Ok(deadline) => (deadline, false),
                        Err(Errno::ETIMEDOUT) => (None, true),
                        Err(error) => return Err(error),
                    };
                    let head = mutex
                        .robust
                        .then(|| proc.psync_head(task.tid).cloned())
                        .flatten();
                    let now = now_if_timed(parks, host)?;
                    let generation = parks.park_psync(
                        task.pid,
                        task.tid,
                        token,
                        deadline,
                        WaitState::Condition {
                            mutex: mutex_key,
                            head,
                        },
                    )?;
                    table
                        .unlock_mutex(mutex_key, task.tid, parks, now)
                        .expect("condition caller owns its admitted mutex");
                    if expired {
                        let id = parks
                            .psync_task_waiter(task.pid, task.tid)
                            .expect("just-admitted condition");
                        table.finish_condition(parks, id, ConditionWake::TimedOut, now);
                    }
                    Ok(ParkOutcome::Parked(generation))
                }
                COND_SEQUENCE => {
                    let sequence: [u8; COND_SEQUENCE_BYTES as usize] =
                        table.condition(key).sequence.to_le_bytes();
                    if request.deadline == 0 {
                        return Err(Errno::EFAULT);
                    }
                    let written = host.proc_write_bytes(task.pid as i32, request.deadline, &sequence);
                    if written < 0 {
                        return Err(crate::copy_out::copy_out_error(written));
                    }
                    done(0)
                }
                COND_WAIT_PRIVATE => {
                    let packet = read_condition_packet::<{ COND_WAIT_PRIVATE_BYTES as usize }>(
                        host,
                        task,
                        request.deadline,
                    )?;
                    let expected = condition_field(&packet, COND_WAIT_PRIVATE_SEQUENCE_OFFSET);
                    let deadline_address = condition_pointer(
                        task,
                        condition_field(&packet, COND_WAIT_PRIVATE_DEADLINE_OFFSET),
                    )? as u64;
                    let condition = table.condition(key);
                    let deadline =
                        timeout_at(host, task, condition.clock(clock), deadline_address)?;
                    condition.wait_with_private_mutex(parks, task, token, expected, deadline)
                }
                COND_SIGNAL | COND_BROADCAST => {
                    let now = now_if_timed(parks, host)?;
                    table.condition(key).notify();
                    while let Some((id, _, wait)) = parks.psync_next(token, now, |_| true) {
                        match wait {
                            WaitState::PrivateCondition => parks.psync_finish(id, token, 0, 0),
                            _ => {
                                table.finish_condition(parks, id, ConditionWake::Notified, now);
                            }
                        }
                        if opcode == COND_SIGNAL {
                            break;
                        }
                    }
                    done(0)
                }
                RWLOCK_RDLOCK | RWLOCK_TRYRDLOCK | RWLOCK_WRLOCK | RWLOCK_TRYWRLOCK => {
                    let write = matches!(opcode, RWLOCK_WRLOCK | RWLOCK_TRYWRLOCK);
                    let try_only = matches!(opcode, RWLOCK_TRYRDLOCK | RWLOCK_TRYWRLOCK);
                    let now = now_if_timed(parks, host)?;
                    let writer_waiting = parks
                        .psync_next(token, now, |wait| matches!(wait, WaitState::Write { .. }))
                        .is_some();
                    let object = table.objects.get_mut(&key).expect("live rwlock");
                    let State::RwLock(rw) = &mut object.state else {
                        unreachable!("typed rwlock")
                    };
                    let result = if write {
                        rw.write(task.tid)
                    } else {
                        rw.read(task.tid, writer_waiting)?
                    };
                    match result {
                        Acquisition::Acquired(value) => done(value),
                        Acquisition::Blocked if try_only => Err(Errno::EBUSY),
                        Acquisition::Blocked => parks
                            .park_psync(
                                task.pid,
                                task.tid,
                                token,
                                timeout_at(host, task, clock, request.deadline)?,
                                if write {
                                    WaitState::Write { key }
                                } else {
                                    WaitState::Read
                                },
                            )
                            .map(ParkOutcome::Parked),
                    }
                }
                RWLOCK_UNLOCK => {
                    let now = now_if_timed(parks, host)?;
                    let object = table.objects.get_mut(&key).expect("live rwlock");
                    let State::RwLock(rw) = &mut object.state else {
                        unreachable!("typed rwlock")
                    };
                    rw.release(task.tid)?;
                    table.wake_rw(key, parks, now);
                    done(0)
                }
                BARRIER_WAIT => table.wait_barrier(key, parks, task),
                SPIN_LOCK | SPIN_TRYLOCK | SPIN_UNLOCK => {
                    let object = table.objects.get_mut(&key).expect("live spin lock");
                    let State::Spin(owner) = &mut object.state else {
                        unreachable!("typed spin lock")
                    };
                    if opcode == SPIN_UNLOCK {
                        if *owner != Some(task.tid) {
                            return Err(Errno::EPERM);
                        }
                        *owner = parks
                            .psync_next(token, i64::MIN, |_| true)
                            .map(|(id, tid, _)| {
                                parks.psync_finish(id, token, 0, 0);
                                tid
                            });
                        done(0)
                    } else if owner.is_none() {
                        *owner = Some(task.tid);
                        done(0)
                    } else if opcode == SPIN_TRYLOCK {
                        Err(Errno::EBUSY)
                    } else {
                        parks
                            .park_psync(task.pid, task.tid, token, None, WaitState::Spin)
                            .map(ParkOutcome::Parked)
                    }
                }
                _ => unreachable!("validated pthread operation"),
            }
        })
    })
}
