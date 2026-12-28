//! Calls that change the memory of a whole group: `mmap`, `munmap`, `mprotect`,
//! `mremap`, `brk`, and the `ioctl` that maps or unmaps an owned resource.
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
use wasm_posix_shared::dri_owned;

const NS_PER_MS: MonotonicNs = 1_000_000;

/// When the kernel looks at an operation again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Look {
    /// The host asks for each step (`kernel_group_operation`).
    Host,
    Now,
    At(MonotonicNs),
    /// Once the engine's wait with this number is over.
    Word(u64),
    /// Once this earlier operation on the same program is over.
    After(u64),
}

/// What became of a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupCall {
    /// Its result, or its error.
    Done(i64, u32),
    /// It waits in the kernel, in the park with this generation.
    Waits(u64),
}

impl ProcessTable {
    /// Serve call `nr` of task `tid` of `pid`. `None` if it is not one that
    /// changes a group's memory.
    pub fn serve_group_call(
        &mut self, pid: u32, tid: u32, nr: u32, raw: &[i64; 6], host: &mut dyn HostIO,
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
        let mut packet = [0; W::PAYLOAD_BYTES];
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
        let kind = if owned { kind::OWNED_MAPPING } else { kind::MAPPING };
        Some(self.begin_group_call(receipt, Request { kind, syscall: nr, args }, packet, host))
    }

    fn begin_group_call(
        &mut self, receipt: ReceiptRecord, request: Request, packet: [u8; W::PAYLOAD_BYTES], host: &mut dyn HostIO,
    ) -> Result<GroupCall, Errno> {
        let token = self.admit_group_operation(receipt, request, packet, Look::Now)?;
        if let Some(answer) = self.go_on_with_group_call(receipt, token, host) {
            return Ok(GroupCall::Done(answer.value, answer.errno));
        }
        let parked = wait_park::with(|parks| {
            let source = WakeSource::GroupCall { group: receipt.group, token };
            let sources = alloc::vec![source];
            parks.park(receipt.pid, receipt.tid, WaitKind::GroupCall, sources, None, Resume::GroupCall)
        });
        if let Err(error) = &parked {
            // Nobody hears of its end. It undoes what it did.
            let operation = self.group_call(receipt.group, token).expect("the operation was admitted just now");
            operation.failure = Some(*error);
            operation.deliver = false;
            operation.phase = Self::group_operation_cancellation_phase(operation);
            operation.look = Look::Now;
        }
        parked.map(GroupCall::Waits)
    }

    pub(super) fn group_call(&mut self, group: u32, token: u64) -> Option<&mut Operation> {
        self.group_operations().entries.get_mut(&Key { group, token })
    }

    /// Go on with a call's operation until it is over or has to wait. Returns
    /// its answer when it is over.
    fn go_on_with_group_call(&mut self, receipt: ReceiptRecord, token: u64, host: &mut dyn HostIO) -> Option<Reply> {
        loop {
            let mut reply = self
                .poll_group_operation(receipt, token, None, host)
                .unwrap_or_else(|error| panic!("operation {token} of {receipt:?} failed: {error:?}"));
            let later = |host: &mut dyn HostIO, ms: u32| {
                // Without a clock it is always time.
                wait_park::now_ns(host).map_or(Look::Now, |now| Look::At(now + MonotonicNs::from(ms) * NS_PER_MS))
            };
            let look = match reply.effect {
                effect::COMPLETE => {
                    let address = self.group_call(receipt.group, token).map_or(0, |operation| operation.request.args[2]);
                    if reply.flags & (flags::OWNED_PACKET | flags::DELIVER) == flags::OWNED_PACKET | flags::DELIVER
                        && host.proc_write_bytes(receipt.pid as i32, address, &reply.payload) != 0
                    {
                        (reply.value, reply.errno) = (-1, Errno::EFAULT as u32);
                    }
                    self.acknowledge_group_operation(receipt, token)
                        .unwrap_or_else(|error| panic!("operation {token} of {receipt:?} did not end: {error:?}"));
                    return Some(reply);
                }
                effect::YIELD if reply.delay == 0 => Look::Now,
                effect::YIELD => later(host, reply.delay),
                effect::WAIT_OPERATION => match self.group_call(receipt.group, reply.wait_token).map(|other| other.look) {
                    Some(Look::Host) | None => later(host, 1),
                    Some(_) => Look::After(reply.wait_token),
                },
                effect::WAIT_NATIVE => {
                    let store = self.memory_groups().storage_owner(receipt).expect("it has an operation").0;
                    let resource = store.resource();
                    let (address, expected) = (reply.wait_address, reply.wait_expected);
                    match host.group_memory_wait(resource, address, expected, reply.delay, reply.wait_token) {
                        Ok(true) => Look::Word(reply.wait_token),
                        changed => {
                            self.settle_group_memory_wait(receipt.group, reply.wait_token);
                            if changed.is_ok() {
                                continue;
                            }
                            later(host, 1)
                        }
                    }
                }
                effect => panic!("operation {token} of {receipt:?} asks for {effect}"),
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
        let waiting = self.group_operations().entries.iter().find_map(|(key, operation)| {
            (key.group == group && operation.look == Look::Word(token)).then_some(*key)
        });
        if let Some(key) = waiting {
            self.group_call(key.group, key.token).expect("found just now").look = Look::Now;
        }
        Ok(())
    }

    /// When a waiting call has to be looked at next. The past means now.
    pub fn next_group_call(&mut self) -> Option<MonotonicNs> {
        // Asked at every turn of the host, and nearly always there is none.
        self.group_operations().entries.first_key()?;
        let looks = self.group_operations().entries.values().map(|operation| operation.look);
        looks.filter_map(|look| match look {
            Look::Now => Some(MonotonicNs::MIN),
            Look::At(at) => Some(at),
            _ => None,
        }).min()
    }

    /// Go on with every waiting call for which it is time at `now`, and answer
    /// those that are over.
    pub fn settle_group_calls(&mut self, now: MonotonicNs, host: &mut dyn HostIO) {
        // One that is over lets the next go on, but none gets two turns.
        let mut after = Key { group: 0, token: 0 };
        while let Some((key, receipt)) = self.group_operations().entries.iter().find_map(|(key, operation)| {
            let due = match operation.look {
                Look::Now => true,
                Look::At(at) => at <= now,
                Look::Host | Look::Word(_) | Look::After(_) => false,
            };
            (due && *key > after).then_some((*key, operation.receipt))
        }) {
            after = key;
            let Some(reply) = self.go_on_with_group_call(receipt, key.token, host) else { continue };
            let value = if reply.errno == 0 { reply.value as i32 } else { -(reply.errno as i32) };
            wait_park::with(|parks| parks.finish_group_call(key.group, key.token, value));
        }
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
