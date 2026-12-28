//! ProcessTable-owned continuation driver for grouped execution.
//! Host callbacks carry platform effects and observations, never VM phases.
mod calls;
mod clone;
mod layout;
#[cfg(test)]
mod tests;
pub use calls::GroupCall;
use calls::Look;
use crate::{
    fork_start::{ForkLaunch, ThreadRoot},
    thread_create::{ThreadLaunch, ThreadStart},
    group_memory_change::Description,
    group_place::Gone,
    io_buffer::IO_MEMORY,
    memory_group::{physical::HostMemory, storage::ProgressTarget, GroupExecution, StorageReply},
    prepared_map::{MapMemory, PreparedMap, PreparedMapSlot},
    process::HostIO,
    process_table::ProcessTable,
};
use wasm_posix_shared::{
    group_operation::{self as W, effect, flags, kind, Reply, Request},
    group_storage::mapping as M,
    memory_group::ReceiptRecord,
    Errno, Syscall,
};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    group: u32,
    token: u64,
}
impl MapMemory for Key {
    fn heap_bytes(&self) -> Result<usize, Errno> {
        Ok(0)
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Queued,
    Barrier,
    Prepare,
    Stage,
    Populate,
    Commit,
    Cancel,
    /// The new thread has its slot: give it the rest of what it needs. Then it
    /// is as any other that `clone` made (`thread_create`).
    ThreadOpen,
    /// It will not be, because of `failure`.
    ThreadUndo,
    /// Every thread of the caller stands still: make the child, and give it a
    /// copy of the caller's pages.
    ForkMake,
    ForkCopy,
    /// The child is whole. From here on it is a program that starts
    /// (`program_control`).
    ForkLaunch,
    /// The child will not be, because of `failure`.
    ForkCancel,
    ForkRemove,
    ForkResume,
    Done,
}
struct Operation {
    receipt: ReceiptRecord,
    token: u64,
    look: Look,
    request: Request,
    phase: Phase,
    epoch: Option<u32>,
    description: Option<Description>,
    old_break: Option<u64>,
    packet: [u8; W::PAYLOAD_BYTES],
    driver: u32,
    transaction: u64,
    failure: Option<Errno>,
    value: i64,
    length: u32,
    deliver: bool,
    owned_packet: bool,
    /// The main thread of the new process, or the new thread.
    child: Option<ReceiptRecord>,
    fork: Option<ForkLaunch>,
    start: Option<ThreadStart>,
    thread: Option<(ThreadLaunch, crate::memory_group::ReplicaDescriptor)>,
}
impl MapMemory for Operation {
    fn heap_bytes(&self) -> Result<usize, Errno> {
        Ok(0)
    }
}
pub(crate) struct Operations {
    entries: PreparedMap<Key, Operation>,
}
impl Operations {
    pub(crate) const fn new() -> Self {
        Self {
            entries: PreparedMap::new(),
        }
    }
}

impl ProcessTable {
    pub fn begin_group_operation(
        &mut self,
        receipt: ReceiptRecord,
        input: &[u8],
        host: &mut dyn HostIO,
    ) -> Result<Reply, Errno> {
        let request = Request::decode(input)?;
        match request.kind {
            kind::CLONE
                if request.syscall == wasm_posix_shared::abi::extended_syscalls::SYS_CLONE => {}
            kind::FORK if request.syscall == wasm_posix_shared::abi::host_intercepted::SYS_FORK => {
            }
            _ => return Err(Errno::EINVAL),
        }
        let token = self.admit_group_operation(receipt, request, [0; W::PAYLOAD_BYTES], Look::Host)?;
        match self.poll_group_operation(receipt, token, None, host) {
            Ok(reply) => Ok(reply),
            Err(error) => {
                panic!("retained group operation failed for {receipt:?}/{token}: {error:?}")
            }
        }
    }

    /// Take in an operation. It has its place among those of its program, and
    /// has done nothing yet.
    fn admit_group_operation(
        &mut self, receipt: ReceiptRecord, mut request: Request, packet: [u8; W::PAYLOAD_BYTES], look: Look,
    ) -> Result<u64, Errno> {
        if self.running_group_memory_caller(receipt.pid, receipt.tid)? != receipt {
            return Err(Errno::ESRCH);
        }
        // Normalize the wire's signed argument extension in Rust, before VM validation.
        if request.syscall == Syscall::Mmap as u32 || request.syscall == Syscall::Mprotect as u32 {
            request.args[2] = u64::from(request.args[2] as u32);
        }
        if request.syscall == Syscall::Mmap as u32 || request.syscall == Syscall::Mremap as u32 {
            request.args[3] = u64::from(request.args[3] as u32);
        }
        let slot = PreparedMapSlot::new_in(&IO_MEMORY, 0)?;
        let (store, admission) = self.memory_groups().storage_owner(receipt)?;
        let token = store.begin_image_operation(admission)?;
        let operation = Operation {
            receipt,
            token,
            look,
            request,
            phase: Phase::Queued,
            epoch: None,
            description: None,
            old_break: None,
            packet,
            driver: 0,
            transaction: 0,
            failure: None,
            value: 0,
            length: 0,
            deliver: true,
            owned_packet: false,
            child: None,
            fork: None,
            start: None,
            thread: None,
        };
        let entry = match slot.finish(
            Key {
                group: receipt.group,
                token,
            },
            operation,
        ) {
            Ok(entry) => entry,
            Err(error) => {
                store.finish_image_operation(admission, token)?;
                return Err(error);
            }
        };
        self.group_operations().entries.publish_io(entry);
        Ok(token)
    }

    /// A prepared map node retains its I/O reservation across driving. The
    /// storage queue entry stays live even while this continuation is borrowed.
    pub fn poll_group_operation(
        &mut self,
        receipt: ReceiptRecord,
        token: u64,
        cancel: Option<u32>,
        host: &mut dyn HostIO,
    ) -> Result<Reply, Errno> {
        let key = Key {
            group: receipt.group,
            token,
        };
        if self
            .group_operations()
            .entries
            .get(&key)
            .ok_or(Errno::ESRCH)?
            .receipt
            != receipt
        {
            return Err(Errno::ESRCH);
        }
        let mut entry = self
            .group_operations()
            .entries
            .remove_entry(&key)
            .ok_or(Errno::ESRCH)?;
        let operation = entry.value_mut();
        if let Some(reason) = cancel {
            operation.deliver &= reason & W::TRANSPORT_GONE == 0;
            // ForkResume has already handed over or removed the child. Late
            // parent cancellation can suppress delivery, never undo it.
            if !matches!(operation.phase, Phase::Done | Phase::ForkResume) {
                operation.failure.get_or_insert(
                    Errno::from_u32(reason & !W::TRANSPORT_GONE).unwrap_or(Errno::EIO),
                );
                operation.phase = Self::group_operation_cancellation_phase(operation);
            }
        }
        let result = self.advance_group_operation(operation, host);
        self.group_operations().entries.publish_io(entry);
        result
    }

    /// Do what the operation asked its caller for with `KERNEL_FORK_*`. Each
    /// happens in the same kernel entry, because none can be undone halfway:
    /// making the child, handing it over to `launch`, which returns the number
    /// of the wait that ends with it, and removing it.
    pub fn drive_group_fork(
        &mut self, receipt: ReceiptRecord, token: u64, host: &mut dyn HostIO,
        launch: impl FnOnce(ForkLaunch) -> Result<u64, Errno>, remove: impl FnOnce(u32),
    ) -> Result<Reply, Errno> {
        let key = Key { group: receipt.group, token };
        let operation = self.group_operations().entries.get(&key).ok_or(Errno::ESRCH)?;
        if operation.receipt != receipt {
            return Err(Errno::ESRCH);
        }
        let (phase, extent, fork, child) = (operation.phase, operation.value, operation.fork, operation.child);
        let failed = |operation: &mut Operation, error| {
            operation.failure = Some(error);
            operation.phase = Phase::ForkCancel;
        };
        match phase {
            Phase::ForkMake => {
                let extent = u32::try_from(extent).map_err(|_| Errno::EIO)?;
                let made = self.fork_group_memory_process(receipt, extent).map(|pid| {
                    let process = self.get_mut(pid).expect("new fork child vanished");
                    process.fork_child = false;
                    let exec_generation = process.exec_generation;
                    self.memory_group_prepared_admission(GroupExecution { pid, tid: pid, exec_generation })
                        .expect("new fork child has no admission")
                        .record()
                });
                let operation = self.group_operations().entries.get_mut(&key).unwrap();
                match made {
                    Ok(child) => {
                        operation.child = Some(child);
                        operation.phase = Phase::ForkCopy;
                    }
                    Err(error) => failed(operation, error),
                }
            }
            Phase::ForkLaunch => {
                let begun = launch(fork.ok_or(Errno::EIO)?);
                let operation = self.group_operations().entries.get_mut(&key).unwrap();
                match begun.and_then(|wait| i64::try_from(wait).map_err(|_| Errno::EOVERFLOW)) {
                    Ok(wait) => {
                        operation.value = wait;
                        operation.phase = Phase::ForkResume;
                    }
                    Err(error) => failed(operation, error),
                }
            }
            Phase::ForkRemove => {
                remove(child.ok_or(Errno::EIO)?.pid);
                self.group_operations().entries.get_mut(&key).unwrap().phase = Phase::ForkResume;
            }
            _ => return Err(Errno::ESRCH),
        }
        self.poll_group_operation(receipt, token, None, host)
    }

    pub fn acknowledge_group_operation(
        &mut self,
        receipt: ReceiptRecord,
        token: u64,
    ) -> Result<(), Errno> {
        let key = Key {
            group: receipt.group,
            token,
        };
        let operation = self
            .group_operations()
            .entries
            .get(&key)
            .ok_or(Errno::ESRCH)?;
        if operation.receipt != receipt {
            return Err(Errno::ESRCH);
        }
        if operation.phase != Phase::Done {
            return Err(Errno::EBUSY);
        }
        let (store, admission) = self.memory_groups().storage_owner(receipt)?;
        store.finish_image_operation(admission, token)?;
        self.group_operations().entries.remove(&key);
        self.after_group_operation(receipt.group, token);
        Ok(())
    }

    fn group_operation_cancellation_phase(operation: &Operation) -> Phase {
        if operation.request.kind == kind::FORK {
            return Phase::ForkCancel;
        }
        // The program goes on before a thread that failed is taken back.
        if operation.child.is_none() || operation.description.is_some() || operation.epoch.is_some() {
            Phase::Cancel
        } else {
            Phase::ThreadUndo
        }
    }

    fn group_operation_reply(operation: &Operation, effect: u32) -> Reply {
        let mut reply = Reply::new(operation.receipt, operation.token, effect);
        if !operation.deliver {
            reply.flags &= !flags::DELIVER;
        }
        if let (Phase::Done, None, Some((launch, descriptor))) = (operation.phase, operation.failure, &operation.thread) {
            reply.flags |= flags::THREAD_LAUNCH;
            StorageReply { descriptor: Some(*descriptor), value: 0, wait: None }
                .encode(&mut reply.storage)
                .expect("the kernel's own descriptor");
            let record = reply.payload.first_chunk_mut().expect("a payload holds the record");
            launch.encode(record);
            reply.payload_bytes = record.len() as u32;
        }
        reply.value = operation.value;
        reply.length = operation.length;
        if let Some(error) = operation.failure {
            reply.errno = error as u32;
            if operation.request.syscall == Syscall::Brk as u32
                && error == Errno::ENOMEM
                && operation.old_break.is_some()
            {
                reply.value = operation.old_break.unwrap() as i64;
                reply.errno = 0;
            } else {
                reply.value = -1;
            }
        }
        if operation.owned_packet {
            reply.flags |= flags::OWNED_PACKET;
            reply.payload_bytes = W::PAYLOAD_BYTES as u32;
            reply.payload = operation.packet;
        }
        reply
    }

    fn group_operation_wait(
        &mut self,
        operation: &Operation,
        target: ProgressTarget,
        host: &mut dyn HostIO,
    ) -> Result<Reply, Errno> {
        let (store, _) = self.memory_groups().storage_owner(operation.receipt)?;
        // Retry observers can outlive the requesting pthread. Pin under the
        // image's root custody, which cannot retire before these waits settle.
        let admission = store.root_for_image(operation.receipt)?;
        let memory = HostMemory {
            resource: store.resource(),
            host,
        };
        let wait = store.prepare_progress(&memory, admission, target)?;
        let mut reply = Self::group_operation_reply(
            operation,
            if wait.is_some() {
                effect::WAIT_NATIVE
            } else {
                effect::YIELD
            },
        );
        reply.delay = 10;
        if let Some(wait) = wait {
            reply.wait_token = wait.token;
            reply.wait_address = wait.address;
            reply.wait_expected = wait.expected;
            StorageReply::encode_progress(
                admission.record(),
                store.resource(),
                wait,
                &mut reply.storage,
            )?;
        }
        Ok(reply)
    }

    fn resume_group_operation(
        &mut self,
        operation: &mut Operation,
        host: &mut dyn HostIO,
    ) -> Result<(), Errno> {
        if let Some(epoch) = operation.epoch {
            let (store, admission) = self.memory_groups().storage_owner(operation.receipt)?;
            match store.resume_image(
                &mut HostMemory {
                    resource: store.resource(),
                    host,
                },
                admission,
                epoch,
            ) {
                Ok(()) | Err(Errno::ESRCH) => operation.epoch = None,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn advance_group_operation(
        &mut self,
        operation: &mut Operation,
        host: &mut dyn HostIO,
    ) -> Result<Reply, Errno> {
        let receipt = operation.receipt;
        let mut population_chunks = 0;
        for _ in 0..16 {
            if !matches!(
                    operation.phase,
                    Phase::Cancel
                        | Phase::ThreadUndo
                        | Phase::ForkCancel
                        | Phase::ForkRemove
                        | Phase::ForkResume
                        | Phase::Done
                )
            {
                let (store, admission) = self.memory_groups().storage_owner(receipt)?;
                let status = store.status(admission)?;
                use wasm_posix_shared::group_storage::status as S;
                if status & (S::STOPPING | S::STOPPED) != 0 || status & S::SOURCE_LIVE == 0 {
                    operation.failure = Some(Errno::ESRCH);
                    operation.deliver = false;
                    operation.phase = Self::group_operation_cancellation_phase(operation);
                }
            }
            if !matches!(
                    operation.phase,
                    Phase::Cancel
                        | Phase::ThreadUndo
                        | Phase::ForkCancel
                        | Phase::ForkRemove
                        | Phase::ForkResume
                        | Phase::Done
                )
            {
                match self.running_group_memory_caller(receipt.pid, receipt.tid) {
                    Ok(current) if current == receipt => {}
                    Err(Errno::EAGAIN) => {
                        let mut reply = Self::group_operation_reply(operation, effect::YIELD);
                        reply.delay = 10;
                        return Ok(reply);
                    }
                    _ => {
                        operation.failure = Some(Errno::ESRCH);
                        operation.deliver = false;
                        operation.phase = Self::group_operation_cancellation_phase(operation);
                    }
                }
            }
            match operation.phase {
                Phase::Queued => {
                    let (store, admission) = self.memory_groups().storage_owner(receipt)?;
                    if let Some(blocker) =
                        store.blocking_image_operation(admission, operation.token)?
                    {
                        // The host knows only of operations that it drives.
                        let hidden = operation.look == Look::Host
                            && self.group_call(receipt.group, blocker).is_some_and(|other| other.look != Look::Host);
                        let effect = if hidden { effect::YIELD } else { effect::WAIT_OPERATION };
                        let mut reply = Self::group_operation_reply(operation, effect);
                        reply.delay = 1;
                        reply.wait_token = blocker;
                        return Ok(reply);
                    }
                    match self.group_operation_awaits_room(receipt, &operation.request, host) {
                        Ok(false) => {}
                        Ok(true) | Err(Errno::EAGAIN) => {
                            let mut reply = Self::group_operation_reply(operation, effect::YIELD);
                            reply.delay = 1;
                            return Ok(reply);
                        }
                        Err(error) => return Err(error),
                    }
                    if operation.request.kind == kind::CLONE && operation.child.is_none() {
                        match self.make_group_thread(receipt, host) {
                            Ok((start, child)) => (operation.start, operation.child) = (Some(start), Some(child)),
                            Err(error) => {
                                operation.failure = Some(error);
                                operation.phase = Phase::Cancel;
                                continue;
                            }
                        }
                    }
                    let (store, admission) = self.memory_groups().storage_owner(receipt)?;
                    let epoch = store.begin_operation_pause(
                        &mut HostMemory {
                            resource: store.resource(),
                            host,
                        },
                        admission,
                        operation.token,
                    );
                    match epoch {
                        Ok(epoch) => {
                            operation.epoch = Some(epoch);
                            operation.phase = Phase::Barrier;
                        }
                        Err(Errno::EBUSY) | Err(Errno::EAGAIN) => {
                            let mut reply = Self::group_operation_reply(operation, effect::YIELD);
                            reply.delay = 1;
                            return Ok(reply);
                        }
                        Err(error) => {
                            operation.failure = Some(error);
                            operation.phase = Phase::Cancel;
                        }
                    }
                }
                Phase::ThreadOpen => {
                    let child = operation.child.ok_or(Errno::EIO)?;
                    let start = operation.start.ok_or(Errno::EIO)?;
                    match self.open_group_thread(child, start, host) {
                        Ok(thread) => {
                            operation.thread = Some(thread);
                            operation.value = i64::from(child.tid);
                            operation.phase = Phase::Done;
                        }
                        Err(Errno::EAGAIN) => {
                            return self.group_operation_wait(operation, ProgressTarget::Pool, host);
                        }
                        Err(error) => {
                            operation.failure = Some(error);
                            operation.phase = Phase::ThreadUndo;
                        }
                    }
                }
                Phase::ThreadUndo => match self.undo_group_thread(operation.child.ok_or(Errno::EIO)?, host) {
                    Ok(()) => operation.phase = Phase::Done,
                    Err(Errno::EAGAIN | Errno::EBUSY) => {
                        return self.group_operation_wait(operation, ProgressTarget::Pool, host);
                    }
                    Err(error) => return Err(error),
                },
                Phase::ForkMake => {
                    return Ok(Self::group_operation_reply(operation, effect::KERNEL_FORK_MAKE));
                }
                Phase::ForkCopy => {
                    let child = operation.child.ok_or(Errno::EIO)?;
                    let epoch = operation.epoch.ok_or(Errno::EIO)?;
                    match self.copy_for_group_fork(receipt, child, epoch, host) {
                        Ok(fork) => {
                            operation.fork = Some(fork);
                            operation.phase = Phase::ForkLaunch;
                        }
                        Err(Errno::EAGAIN) => {
                            return self.group_operation_wait(operation, ProgressTarget::Pool, host);
                        }
                        Err(error) => {
                            operation.failure = Some(error);
                            operation.phase = Phase::ForkCancel;
                        }
                    }
                }
                Phase::ForkLaunch => {
                    return Ok(Self::group_operation_reply(operation, effect::KERNEL_FORK_LAUNCH));
                }
                Phase::ForkCancel => {
                    let Some(child) = operation.child else {
                        operation.phase = Phase::ForkResume;
                        continue;
                    };
                    // No Worker ever had its pages.
                    match self.release_group_place(child.pid, child.generation, Gone::Surely, host) {
                        Ok(_) => operation.phase = Phase::ForkRemove,
                        Err(Errno::EINTR) => {
                            return self.group_operation_wait(operation, ProgressTarget::Pool, host);
                        }
                        Err(error) => return Err(error),
                    }
                }
                Phase::ForkRemove => {
                    return Ok(Self::group_operation_reply(operation, effect::KERNEL_FORK_REMOVE));
                }
                Phase::ForkResume => match self.resume_group_operation(operation, host) {
                    Ok(()) => operation.phase = Phase::Done,
                    Err(Errno::EAGAIN) => {
                        let target = operation.epoch.map_or(ProgressTarget::Pool, ProgressTarget::Locks);
                        return self.group_operation_wait(operation, target, host);
                    }
                    Err(error) => return Err(error),
                },
                Phase::Barrier => {
                    let epoch = operation.epoch.ok_or(Errno::EIO)?;
                    let (store, admission) = self.memory_groups().storage_owner(receipt)?;
                    let ready = store.image_pause_acknowledged(
                        &mut HostMemory {
                            resource: store.resource(),
                            host,
                        },
                        admission,
                        epoch,
                    )?;
                    if !ready {
                        return self.group_operation_wait(
                            operation,
                            ProgressTarget::Barrier(epoch),
                            host,
                        );
                    }
                    operation.phase = Phase::Prepare;
                }
                Phase::Prepare => {
                    let epoch = operation.epoch.ok_or(Errno::EIO)?;
                    let (store, admission) = self.memory_groups().storage_owner(receipt)?;
                    let mut memory = HostMemory {
                        resource: store.resource(),
                        host,
                    };
                    let extent = match store.paused_extent(&mut memory, admission, epoch) {
                        Ok(extent) => extent,
                        Err(Errno::EAGAIN) => {
                            return self.group_operation_wait(
                                operation,
                                ProgressTarget::Locks(epoch),
                                host,
                            );
                        }
                        Err(error) => return Err(error),
                    };
                    match store.reclaim_removed_pages(&mut memory, admission) {
                        Ok(_) => {}
                        Err(Errno::EAGAIN) => {
                            return self.group_operation_wait(
                                operation,
                                ProgressTarget::Locks(epoch),
                                host,
                            );
                        }
                        Err(error) => return Err(error),
                    }
                    // Collection is opportunistic: another image can acquire
                    // Q or retain a native wait after removed-page inspection.
                    // Keep its custody and let this mapping continue.
                    match store.sweep_objects(&mut memory) {
                        Ok(_) | Err(Errno::EAGAIN) => {}
                        Err(error) => return Err(error),
                    }
                    if operation.request.kind == kind::FORK {
                        operation.value = i64::from(extent);
                        operation.phase = Phase::ForkMake;
                        continue;
                    }
                    if operation.request.syscall == Syscall::Brk as u32 {
                        operation.old_break =
                            Some(self.group_memory_break(receipt.pid, receipt.tid)?);
                    }
                    let prepared = match operation.request.kind {
                        kind::CLONE => {
                            match self.reuse_group_thread_control(
                                receipt.pid,
                                receipt.tid,
                                operation.child.ok_or(Errno::EIO)?.tid,
                            ) {
                                Ok(_) => {
                                    self.resume_group_operation(operation, host)?;
                                    operation.phase = Phase::ThreadOpen;
                                    continue;
                                }
                                Err(Errno::ENOENT) => self
                                    .prepare_group_thread_control(
                                        receipt.pid,
                                        receipt.tid,
                                        operation.child.ok_or(Errno::EIO)?.tid,
                                        extent,
                                    )
                                    .map(Some),
                                Err(error) => Err(error),
                            }
                        }
                        kind::OWNED_MAPPING => {
                            let result = self.prepare_group_owned_mapping(
                                receipt.pid,
                                receipt.tid,
                                extent,
                                &mut operation.packet,
                                host,
                            );
                            operation.driver =
                                u32::from_le_bytes(operation.packet[24..28].try_into().unwrap());
                            operation.transaction =
                                u64::from_le_bytes(operation.packet[8..16].try_into().unwrap());
                            result
                        }
                        _ => self
                            .prepare_group_memory_change_with_io(
                                receipt.pid,
                                receipt.tid,
                                operation.request.syscall,
                                operation.request.args,
                                extent,
                                host,
                            )
                            .map(Some),
                    };
                    match prepared {
                        Ok(Some(description)) => {
                            operation.description = Some(description);
                            operation.phase = Phase::Stage;
                        }
                        Ok(None) => {
                            operation.owned_packet = true;
                            self.resume_group_operation(operation, host)?;
                            operation.phase = Phase::Done;
                        }
                        Err(error) => {
                            operation.failure = Some(error);
                            operation.phase = Phase::Cancel;
                        }
                    }
                }
                Phase::Stage | Phase::Populate | Phase::Commit => {
                    let description = operation.description.ok_or(Errno::EIO)?;
                    let command = match operation.phase {
                        Phase::Stage => M::STAGE,
                        Phase::Populate => M::POPULATE,
                        _ => M::COMMIT,
                    };
                    let result = self.group_storage_mapping_action(
                        receipt,
                        command,
                        description.token,
                        operation.driver,
                        operation.transaction,
                        if command == M::STAGE {
                            operation.epoch.ok_or(Errno::EIO)?
                        } else {
                            0
                        },
                        host,
                    );
                    match result {
                        Err(Errno::EAGAIN) => {
                            if operation.phase == Phase::Populate {
                                let mut reply =
                                    Self::group_operation_reply(operation, effect::YIELD);
                                reply.delay = 10;
                                return Ok(reply);
                            }
                            return self.group_operation_wait(
                                operation,
                                ProgressTarget::Locks(operation.epoch.ok_or(Errno::EIO)?),
                                host,
                            );
                        }
                        Err(error) => {
                            operation.failure = Some(error);
                            operation.phase = Phase::Cancel;
                        }
                        Ok(_) if operation.phase == Phase::Stage => {
                            operation.phase = Phase::Populate
                        }
                        Ok(0) if operation.phase == Phase::Populate => {
                            population_chunks += 1;
                            if population_chunks >= 4 {
                                return Ok(Self::group_operation_reply(operation, effect::YIELD));
                            }
                        }
                        Ok(1) if operation.phase == Phase::Populate => {
                            operation.phase = Phase::Commit
                        }
                        Ok(_) if operation.phase == Phase::Commit => {
                            operation.value = description.record().result as i64;
                            if operation.request.kind == kind::OWNED_MAPPING {
                                self.recover_group_operation_packet(operation, host)?;
                            }
                            let (store, admission) = self.memory_groups().storage_owner(receipt)?;
                            match store.reclaim_removed_pages(
                                &mut HostMemory {
                                    resource: store.resource(),
                                    host,
                                },
                                admission,
                            ) {
                                Ok(_) | Err(Errno::EAGAIN) => {}
                                Err(error) => return Err(error),
                            }
                            // Publication has committed. A busy collector keeps
                            // the orphan charged; it cannot fail this operation.
                            match store.sweep_objects(&mut HostMemory {
                                resource: store.resource(),
                                host,
                            }) {
                                Ok(_) | Err(Errno::EAGAIN) => {}
                                Err(error) => return Err(error),
                            }
                            self.resume_group_operation(operation, host)?;
                            operation.description = None;
                            operation.phase = if operation.request.kind == kind::CLONE {
                                Phase::ThreadOpen
                            } else {
                                Phase::Done
                            };
                        }
                        Ok(_) => return Err(Errno::EIO),
                    }
                }
                Phase::Cancel => {
                    if let Some(description) = operation.description {
                        match self.group_storage_mapping_action(
                            receipt,
                            M::CANCEL,
                            description.token,
                            operation.driver,
                            operation.transaction,
                            operation.failure.unwrap_or(Errno::EIO) as u32,
                            host,
                        ) {
                            Ok(_) | Err(Errno::ESRCH) => operation.description = None,
                            Err(Errno::EAGAIN) => {
                                return self.group_operation_wait(
                                    operation,
                                    ProgressTarget::Pool,
                                    host,
                                );
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    self.resume_group_operation(operation, host)?;
                    operation.phase = if operation.child.is_some() { Phase::ThreadUndo } else { Phase::Done };
                }
                Phase::Done => return Ok(Self::group_operation_reply(operation, effect::COMPLETE)),
            }
        }
        Ok(Self::group_operation_reply(operation, effect::YIELD))
    }

    fn recover_group_operation_packet(
        &mut self,
        operation: &mut Operation,
        host: &mut dyn HostIO,
    ) -> Result<(), Errno> {
        let bytes = &mut operation.packet;
        bytes[4..8].copy_from_slice(&wasm_posix_shared::dri_owned::READ_LAST.to_le_bytes());
        bytes[16..24].fill(0);
        bytes[28..32].fill(0);
        bytes[32..36].copy_from_slice(&(-1i32).to_le_bytes());
        bytes[36..56].fill(0);
        bytes[64..].fill(0);
        let (proc, locks) = self
            .task_and_advisory_locks(operation.receipt.pid, operation.receipt.tid)
            .ok_or(Errno::ESRCH)?;
        crate::owned_resource::ioctl(proc, locks, host, -1, bytes)?;
        if u32::from_le_bytes(bytes[24..28].try_into().unwrap()) != operation.driver
            || u64::from_le_bytes(bytes[8..16].try_into().unwrap()) != operation.transaction
            || u32::from_le_bytes(bytes[52..56].try_into().unwrap())
                != wasm_posix_shared::dri_owned::COMPLETE
            || i32::from_le_bytes(bytes[48..52].try_into().unwrap()) != 0
        {
            return Err(Errno::EIO);
        }
        operation.owned_packet = true;
        Ok(())
    }
}
