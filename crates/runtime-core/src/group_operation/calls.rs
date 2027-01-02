//! The calls that work on the memory of a whole group: `mmap`, `munmap`,
//! `mprotect`, `mremap`, `brk`, the `ioctl` that maps or unmaps an owned
//! resource, `fork` and `clone`.
//!
//! Each is an operation of this driver, which holds the program's threads still
//! while it works. It goes as far as it can at once. If it then has to wait,
//! the call waits in the kernel like any other (`crate::wait_park`), and the
//! operation goes on when what it waits for is there: another operation, a
//! time, or a word in the group's memory, for which only the engine can wait.
use super::*;
use crate::guest_request::scalar_arguments;
use crate::wait_park::{self, Resume};
use crate::wait_queue::{MonotonicNs, WaitKind, WakeSource};
use kandelo_shared::abi::{extended_syscalls::SYS_CLONE, host_intercepted::SYS_FORK};
use kandelo_shared::dri_owned;

const NS_PER_MS: MonotonicNs = 1_000_000;

/// When the kernel looks at an operation again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Look {
    Now,
    At(MonotonicNs),
    /// Once the engine's wait with this number is over.
    Word(u64),
    /// Once this earlier operation on the same program is over.
    After(u64),
    /// Once the group's `MemoryGroups::room_changes` is another number.
    Room(u64),
    /// It is over, and made a thread that the host has yet to come for
    /// (`ProcessTable::create_group_thread`).
    Claim,
}

/// What a `fork` needs of the kernel around this crate.
pub trait Forks {
    /// Launch the child that is made. The wait of the call with operation
    /// `token` becomes that of the launch.
    fn launch(&mut self, caller: ReceiptRecord, token: u64, fork: ForkLaunch) -> Result<(), Errno>;
    /// Remove the child process, which never ran.
    fn remove(&mut self, child: u32);
}

/// What became of a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupCall {
    /// Its result, or its error.
    Done(i64, u32),
    /// It waits in the kernel, in the park with this generation.
    Waits(u64),
}

/// What became of a `clone`.
pub enum GroupThread {
    /// The thread, and what its Worker needs of the group's memory.
    Made((ThreadLaunch, crate::memory_group::ReplicaDescriptor)),
    /// The caller waits in the kernel, in the park with this generation.
    Waits(u64),
}

impl ProcessTable {
    /// Serve call `nr` of task `tid` of `pid`. `None` if it is not one that
    /// changes a group's memory.
    pub fn serve_group_call(
        &mut self, pid: u32, tid: u32, nr: u32, raw: &[i64; 6], forks: &mut dyn Forks, host: &mut dyn HostIO,
    ) -> Option<Result<GroupCall, Errno>> {
        let maps = [Syscall::Mmap, Syscall::Munmap, Syscall::Mprotect, Syscall::Mremap, Syscall::Brk];
        let maps = maps.iter().any(|&call| call as u32 == nr);
        let owned = nr == Syscall::Ioctl as u32 && raw[1] as u32 == dri_owned::REQUEST;
        if !maps && !owned {
            return None;
        }
        let receipt = self.memory_group_task(pid, tid).ok()??.record();
        let args = match scalar_arguments(nr, raw, 4) {
            Ok(args) => args.map(|arg| arg as u64),
            Err(error) => return Some(Err(error)),
        };
        let mut packet = [0; PAYLOAD_BYTES];
        if owned {
            // The kernel's ordinary handler says what is wrong with an
            // argument that cannot be read or written, and does all else.
            if host.proc_read_bytes(pid as i32, args[2], &mut packet) != 0
                || host.proc_write_bytes(pid as i32, args[2], &packet) != 0
            {
                return None;
            }
            let action = u32::from_le_bytes(packet[4..8].try_into().unwrap());
            if ![dri_owned::MMAP, dri_owned::MMAP_EXACT, dri_owned::UNMAP_EXACT].contains(&action) {
                return None;
            }
        }
        if nr == Syscall::Brk as u32 && args[0] == 0 {
            // A question changes nothing, so nobody has to stand still.
            return Some(self.group_memory_break(pid, tid).map(|at| GroupCall::Done(at as i64, 0)));
        }
        let kind = if owned { Kind::OwnedMapping } else { Kind::Mapping };
        Some(self.begin_group_call(receipt, Request { kind, syscall: nr, args }, packet, forks, host))
    }

    /// Serve `fork` for task `tid` of `pid`. Its wait, whose generation this
    /// returns, becomes that of the child's launch. `None` if the program is in
    /// no memory group.
    pub fn serve_group_fork(
        &mut self, pid: u32, tid: u32, forks: &mut dyn Forks, host: &mut dyn HostIO,
    ) -> Option<Result<u64, Errno>> {
        let receipt = self.memory_group_task(pid, tid).ok()??.record();
        let request = Request { kind: Kind::Fork, syscall: SYS_FORK, args: [0; 6] };
        Some((|| {
            let token = self.admit_group_operation(receipt, request, [0; PAYLOAD_BYTES], Look::Now)?;
            let generation = self.park_group_call(receipt, token)?;
            if let Some(step) = self.go_on_with_group_call(receipt, token, forks, host) {
                Self::answer_group_call(receipt.group, token, &step);
            }
            Ok(generation)
        })())
    }

    /// Serve `clone` for task `tid` of `pid`: make the thread it asks for, up to
    /// its Worker. If that has to wait, the wait ends with
    /// `FLAG_CONTINUED` once there is a thread, and the host asks again. `None`
    /// if the program is in no memory group.
    pub fn create_group_thread(
        &mut self, pid: u32, tid: u32, forks: &mut dyn Forks, host: &mut dyn HostIO,
    ) -> Option<Result<GroupThread, Errno>> {
        let receipt = self.memory_group_task(pid, tid).ok()??.record();
        let made = self.group_operations().entries.iter().find_map(|(key, operation)| {
            (operation.receipt == receipt && operation.look == Look::Claim).then_some((key.token, operation.thread))
        });
        if let Some((token, thread)) = made {
            self.end_group_operation(receipt, token);
            return Some(Ok(GroupThread::Made(thread.expect("a claim is for a thread"))));
        }
        let request = Request { kind: Kind::Clone, syscall: SYS_CLONE, args: [0; 6] };
        Some((|| {
            let token = self.admit_group_operation(receipt, request, [0; PAYLOAD_BYTES], Look::Now)?;
            let Some(step) = self.go_on_with_group_call(receipt, token, forks, host) else {
                return self.park_group_call(receipt, token).map(GroupThread::Waits);
            };
            match step.thread {
                Some(thread) => {
                    self.end_group_operation(receipt, token);
                    Ok(GroupThread::Made(thread))
                }
                None => Err(Errno::from_u32(step.errno).unwrap_or(Errno::EIO)),
            }
        })())
    }

    fn begin_group_call(
        &mut self, receipt: ReceiptRecord, request: Request, packet: [u8; PAYLOAD_BYTES], forks: &mut dyn Forks,
        host: &mut dyn HostIO,
    ) -> Result<GroupCall, Errno> {
        let token = self.admit_group_operation(receipt, request, packet, Look::Now)?;
        if let Some(step) = self.go_on_with_group_call(receipt, token, forks, host) {
            return Ok(GroupCall::Done(step.value, step.errno));
        }
        self.park_group_call(receipt, token).map(GroupCall::Waits)
    }

    /// Let the caller of operation `token` wait for it.
    fn park_group_call(&mut self, receipt: ReceiptRecord, token: u64) -> Result<u64, Errno> {
        let sources = alloc::vec![WakeSource::GroupCall { group: receipt.group, token }];
        wait_park::with(|parks| {
            parks.park(receipt.pid, receipt.tid, WaitKind::GroupCall, sources, None, Resume::GroupCall)
        })
        .inspect_err(|&error| {
            // Nobody hears of its end. It undoes what it did.
            let operation = self.group_call(receipt.group, token).expect("the operation is not over");
            operation.deliver = false;
            operation.look = Look::Now;
            Self::cancel_group_operation(operation, error);
        })
    }

    fn end_group_operation(&mut self, receipt: ReceiptRecord, token: u64) {
        self.acknowledge_group_operation(receipt, token)
            .unwrap_or_else(|error| panic!("operation {token} of {receipt:?} did not end: {error:?}"));
    }

    fn answer_group_call(group: u32, token: u64, step: &Step) {
        let value = if step.errno == 0 { step.value as i32 } else { -(step.errno as i32) };
        // The caller of a `fork` that worked waits for the launch by now.
        wait_park::with(|parks| parks.finish_group_call(group, token, value));
    }

    pub(super) fn group_call(&mut self, group: u32, token: u64) -> Option<&mut Operation> {
        self.group_operations().entries.get_mut(&Key { group, token })
    }

    /// Go on with a call's operation until it is over or has to wait. Returns
    /// its answer when it is over. One that made a thread stays, for whoever
    /// starts the thread to end it.
    fn go_on_with_group_call(
        &mut self, receipt: ReceiptRecord, token: u64, forks: &mut dyn Forks, host: &mut dyn HostIO,
    ) -> Option<Step> {
        let never = |error: Errno| -> ! { panic!("operation {token} of {receipt:?} failed: {error:?}") };
        let mut step = self.poll_group_operation(receipt, token, host).unwrap_or_else(|error| never(error));
        loop {
            let later = |host: &mut dyn HostIO, ms: u32| {
                // Without a clock it is always time.
                wait_park::now_ns(host).map_or(Look::Now, |now| Look::At(now + MonotonicNs::from(ms) * NS_PER_MS))
            };
            let look = match step.effect {
                Effect::Complete => {
                    if let Some(packet) = step.packet {
                        let address = self.group_call(receipt.group, token).map_or(0, |operation| operation.request.args[2]);
                        if host.proc_write_bytes(receipt.pid as i32, address, &packet) != 0 {
                            (step.value, step.errno) = (-1, Errno::EFAULT as u32);
                        }
                    }
                    if step.thread.is_some() {
                        self.group_call(receipt.group, token).expect("it is over just now").look = Look::Claim;
                    } else {
                        self.end_group_operation(receipt, token);
                    }
                    return Some(step);
                }
                Effect::ForkMake | Effect::ForkLaunch | Effect::ForkRemove => {
                    step = self.drive_group_fork(receipt, token, host, forks).unwrap_or_else(|error| never(error));
                    continue;
                }
                Effect::Yield if step.delay == 0 => Look::Now,
                Effect::Yield => later(host, step.delay),
                Effect::WaitOperation => Look::After(step.wait_token),
                Effect::WaitRoom => Look::Room(step.wait_token),
                Effect::WaitWord => {
                    let store = self.memory_groups().storage_owner(receipt).expect("it has an operation").0;
                    let resource = store.resource();
                    let (address, expected) = (step.wait_address, step.wait_expected);
                    match host.group_memory_wait(resource, address, expected, step.delay, step.wait_token) {
                        Ok(true) => Look::Word(step.wait_token),
                        changed => {
                            self.settle_group_memory_wait(receipt.group, step.wait_token);
                            if changed.is_ok() {
                                step = self.poll_group_operation(receipt, token, host).unwrap_or_else(|error| never(error));
                                continue;
                            }
                            later(host, 1)
                        }
                    }
                }
            };
            self.group_call(receipt.group, token).expect("it is not over").look = look;
            return None;
        }
    }

    fn settle_group_memory_wait(&mut self, group: u32, token: u64) {
        let groups = self.memory_groups();
        let id = groups.resolve_group(group).expect("a wait keeps its group");
        groups.storage_mut(id).and_then(|store| store.settle_wait(token)).expect("a wait ends once");
    }

    /// The engine's wait `token` on the memory `resource` of a group is over,
    /// however it ended.
    pub fn group_memory_woken(&mut self, resource: u64, token: u64) -> Result<(), Errno> {
        let group = self.memory_groups().group_of_resource(resource).ok_or(Errno::ENOENT)?;
        self.settle_group_memory_wait(group, token);
        if self.group_request_woken(group, token) {
            return Ok(());
        }
        let waiting = self.group_operations().entries.iter().find_map(|(key, operation)| {
            (key.group == group && operation.look == Look::Word(token)).then_some(*key)
        });
        if let Some(key) = waiting {
            self.group_call(key.group, key.token).expect("found just now").look = Look::Now;
        }
        Ok(())
    }

    /// When a waiting call, or an answer that waits for room, has to be looked
    /// at next. The past means now.
    pub fn next_group_call(&mut self) -> Option<MonotonicNs> {
        // Asked at every turn of the host, and nearly always there is none.
        let answer = self.next_group_request();
        if self.group_operations().entries.first_key().is_none() {
            return answer;
        }
        self.group_operations_ref().entries.values().filter_map(|operation| match operation.look {
            Look::Now => Some(MonotonicNs::MIN),
            Look::At(at) => Some(at),
            Look::Room(changes) => (changes != self.group_room_changes(operation.receipt)).then_some(MonotonicNs::MIN),
            Look::Word(_) | Look::After(_) | Look::Claim => None,
        }).chain(answer).min()
    }

    /// The host learns now when a waiting call has to be looked at next, and
    /// comes back by then.
    pub fn tell_next_group_call(&mut self) {
        let next = self.next_group_call();
        self.group_operations().told = next;
    }

    /// Whether a waiting call has to be looked at before the host comes back.
    /// Any kernel entry can lead to that. The host must hear of it: the call may
    /// hold all threads of its program still, and then none of them makes a call
    /// that would bring the host back.
    pub fn group_call_is_sooner(&mut self) -> bool {
        let Some(next) = self.next_group_call() else { return false };
        self.group_operations().told.is_none_or(|told| next < told)
    }

    /// The same, for the step that then has the host collect completions. The
    /// host asks for the next deadline once it has collected all, so it counts
    /// as told. Else that step would send it to collect again and again, and it
    /// would never get to ask.
    pub fn take_sooner_group_call(&mut self) -> bool {
        let sooner = self.group_call_is_sooner();
        if sooner {
            self.tell_next_group_call();
        }
        sooner
    }

    /// Go on with every waiting call for which it is time at `now`, and answer
    /// those that are over.
    pub fn settle_group_calls(&mut self, now: MonotonicNs, forks: &mut dyn Forks, host: &mut dyn HostIO) {
        // One that is over lets the next go on, but none gets two turns.
        let mut after = Key { group: 0, token: 0 };
        while let Some((key, receipt)) = self.group_operations_ref().entries.iter().find_map(|(key, operation)| {
            let due = match operation.look {
                Look::Now => true,
                Look::At(at) => at <= now,
                Look::Room(changes) => changes != self.group_room_changes(operation.receipt),
                Look::Word(_) | Look::After(_) | Look::Claim => false,
            };
            (due && *key > after).then_some((*key, operation.receipt))
        }) {
            after = key;
            let Some(step) = self.go_on_with_group_call(receipt, key.token, forks, host) else { continue };
            if step.thread.is_none() {
                Self::answer_group_call(key.group, key.token, &step);
            } else if !wait_park::with(|parks| parks.continue_group_call(key.group, key.token)) {
                // Its program has ended, and takes the thread along.
                self.end_group_operation(receipt, key.token);
            }
        }
    }

    /// Program `generation` of `pid` is gone. What it asked for still ends, and
    /// then lets go of its pages.
    pub fn end_group_calls_of(
        &mut self, pid: u32, generation: u64, now: MonotonicNs, forks: &mut dyn Forks, host: &mut dyn HostIO,
    ) {
        while let Some((token, receipt)) = self.group_operations().entries.iter().find_map(|(key, operation)| {
            let of_it = operation.receipt.pid == pid && operation.receipt.generation == generation;
            (of_it && operation.look == Look::Claim).then_some((key.token, operation.receipt))
        }) {
            self.end_group_operation(receipt, token);
        }
        // The dead need no room, and nobody else would tell them.
        self.group_operations().entries.for_each_mut(|operation| {
            let of_it = operation.receipt.pid == pid && operation.receipt.generation == generation;
            if of_it && matches!(operation.look, Look::Room(_)) {
                operation.look = Look::Now;
            }
        });
        self.settle_group_calls(now, forks, host);
    }

    /// Operation `token` is over. One that waited for it goes on.
    pub(super) fn after_group_operation(&mut self, group: u32, token: u64) {
        self.group_operations().entries.for_each_mut(|operation| {
            if operation.receipt.group == group && operation.look == Look::After(token) {
                operation.look = Look::Now;
            }
        });
    }
}
