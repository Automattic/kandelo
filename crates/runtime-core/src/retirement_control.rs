//! Gives back what one thread of a memory group had, once its Worker is gone.
//! A whole program goes through `group_place`.
use crate::{
    io_buffer::IO_MEMORY,
    memory_group::{StorageReply, physical::HostMemory, storage::ProgressTarget},
    prepared_map::{MapMemory, PreparedMap, PreparedMapSlot},
    process::HostIO,
    process_table::ProcessTable,
};
use wasm_posix_shared::{
    Errno,
    group_operation::{Reply, effect},
    group_storage::status as S,
    memory_group::ReceiptRecord,
    retirement_control::{self as W, command as C},
};
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Key(u32, u64);
impl MapMemory for Key {
    fn heap_bytes(&self) -> Result<usize, Errno> {
        Ok(0)
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Platform,
    References,
    Release,
    Done,
}
struct Control {
    receipt: ReceiptRecord,
    phase: Phase,
}
impl MapMemory for Control {
    fn heap_bytes(&self) -> Result<usize, Errno> {
        Ok(0)
    }
}
pub(crate) struct Controls {
    entries: PreparedMap<Key, Control>,
}
impl Controls {
    pub(crate) const fn new() -> Self {
        Self {
            entries: PreparedMap::new(),
        }
    }
}
impl ProcessTable {
    /// Whether a thread of program `generation` of `pid` is giving back what
    /// it had.
    pub(crate) fn retires_group_thread_of(&mut self, pid: u32, generation: u64) -> bool {
        self.retirement_controls().entries.values().any(|control| {
            control.receipt.pid == pid && control.receipt.generation == generation && control.phase != Phase::Done
        })
    }

    pub fn retirement_control_retains(&mut self, record: ReceiptRecord) -> bool {
        self.retirement_controls()
            .entries
            .get(&Key(record.group, record.serial))
            .is_some_and(|control| control.receipt == record && control.phase != Phase::Done)
    }

    pub fn retirement_control(
        &mut self,
        record: ReceiptRecord,
        command: u32,
        argument: u32,
        host: &mut dyn HostIO,
    ) -> Result<Reply, Errno> {
        if matches!(command, C::BIND_REFERENCES | C::WORKER_CONTAINED) {
            if argument & !W::WORKER_JOINED != 0 {
                return Err(Errno::EINVAL);
            }
        } else if argument != 0 {
            return Err(Errno::EINVAL);
        }
        if matches!(
            command,
            C::WORKER_FENCE | C::NATIVE_JOIN | C::SEALED_ABSENCE
        ) {
            let accepted = self
                .memory_groups()
                .report_worker_fact(record, command, host)?;
            let mut reply = Reply::new(record, record.serial, effect::COMPLETE);
            reply.flags = if accepted { W::STOP_ACCEPTED } else { 0 };
            return Ok(reply);
        }
        let key = Key(record.group, record.serial);
        if command == C::WORKER_CONTAINED {
            let (store, admission) = self.memory_groups().storage_owner(record)?;
            store.complete_worker_containment(admission, argument & W::WORKER_JOINED != 0)?;
            return Ok(Reply::new(record, record.serial, effect::COMPLETE));
        }
        if matches!(
            command,
            C::BIND_REFERENCES | C::BEGIN_REFERENCES | C::REFERENCES_DETACHED
        ) {
            let (store, admission) = self.memory_groups().storage_owner(record)?;
            if command == C::BEGIN_REFERENCES && store.begin_worker_containment(admission)? {
                return Self::selected_retirement_effect(record, W::CONTAIN_WORKER, record);
            }
            let detach = match command {
                C::BIND_REFERENCES => {
                    store.bind_platform_references(
                        admission,
                        argument & W::NATIVE_JOIN_CAPABILITY != 0,
                    )?;
                    false
                }
                C::BEGIN_REFERENCES => store.begin_reference_detachment(admission)?,
                C::REFERENCES_DETACHED => {
                    store.complete_reference_detachment(admission)?;
                    false
                }
                _ => unreachable!(),
            };
            return Ok(Reply::new(
                record,
                record.serial,
                if detach {
                    W::DETACH_PLATFORM
                } else {
                    effect::COMPLETE
                },
            ));
        }
        let beginning = command == C::BEGIN_THREAD;
        if beginning {
            if record.pid == record.tid {
                return Err(Errno::EINVAL);
            }
            if self.retirement_controls().entries.get(&key).is_some() {
                return Err(Errno::EBUSY);
            }
            let (store, admission) = self.memory_groups().storage_owner(record)?;
            if store.status(admission)? & S::STOPPED == 0 {
                return Err(Errno::EBUSY);
            }
            let entry = PreparedMapSlot::new_in(&IO_MEMORY, 0)?.finish(
                key,
                Control {
                    receipt: record,
                    phase: Phase::Platform,
                },
            )?;
            self.retirement_controls().entries.publish_io(entry);
        }
        let control = self
            .retirement_controls()
            .entries
            .get(&key)
            .ok_or(Errno::ESRCH)?;
        if control.receipt != record {
            return Err(Errno::ESRCH);
        }
        if command == C::ACK {
            if control.phase != Phase::Done {
                return Err(Errno::EBUSY);
            }
            self.retirement_controls().entries.remove(&key);
            return Ok(Reply::new(record, record.serial, effect::COMPLETE));
        }
        let mut entry = self
            .retirement_controls()
            .entries
            .remove_entry(&key)
            .ok_or(Errno::ESRCH)?;
        let result = self.advance_retirement(entry.value_mut(), command, host);
        self.retirement_controls().entries.publish_io(entry);
        if beginning {
            match result {
                Ok(reply) => Ok(reply),
                Err(error) => {
                    panic!("retained retirement continuation failed for {record:?}: {error:?}")
                }
            }
        } else {
            result
        }
    }
    fn advance_retirement(
        &mut self,
        control: &mut Control,
        command: u32,
        host: &mut dyn HostIO,
    ) -> Result<Reply, Errno> {
        let record = control.receipt;
        if command == C::PLATFORM_DETACHED {
            if control.phase != Phase::Platform {
                return Err(Errno::EBUSY);
            }
            control.phase = Phase::References;
        } else if !matches!(command, C::BEGIN_THREAD | C::POLL) {
            return Err(Errno::EINVAL);
        }
        if control.phase == Phase::Platform {
            return Ok(Reply::new(record, record.serial, W::DETACH_PLATFORM));
        }
        if control.phase == Phase::References {
            let (store, admission) = self.memory_groups().storage_owner(record)?;
            if let Some(selected) = store.pending_platform_references(admission)? {
                let selected_admission = store.resolve(selected)?;
                if store.begin_worker_containment(selected_admission)? {
                    return Self::selected_retirement_effect(record, W::CONTAIN_WORKER, selected);
                }
                store.begin_reference_detachment(selected_admission)?;
                let mut reply = Reply::new(record, record.serial, W::DETACH_REFERENCES);
                reply.payload_bytes = wasm_posix_shared::group_operation::PAYLOAD_BYTES as u32;
                selected.encode(&mut reply.payload[..32])?;
                return Ok(reply);
            }
            control.phase = Phase::Release;
        }
        if control.phase == Phase::Release {
            match self.release_group_storage_thread(record, host) {
                Ok(()) => control.phase = Phase::Done,
                Err(Errno::EBUSY | Errno::EAGAIN) => return self.retirement_wait(record, host),
                Err(error) => return Err(error),
            }
        }
        Ok(Reply::new(record, record.serial, effect::COMPLETE))
    }
    fn selected_retirement_effect(record: ReceiptRecord, effect: u32, selected: ReceiptRecord) -> Result<Reply, Errno> {
        let mut reply = Reply::new(record, record.serial, effect);
        reply.payload_bytes = wasm_posix_shared::group_operation::PAYLOAD_BYTES as u32;
        selected.encode(&mut reply.payload[..32])?;
        Ok(reply)
    }
    fn retirement_wait(
        &mut self,
        record: ReceiptRecord,
        host: &mut dyn HostIO,
    ) -> Result<Reply, Errno> {
        let (store, _) = self.memory_groups().storage_owner(record)?;
        let root = store.root_for_image(record)?;
        let wait = store.prepare_progress(
            &HostMemory {
                resource: store.resource(),
                host,
            },
            root,
            ProgressTarget::Pool,
        )?;
        let mut reply = Reply::new(
            record,
            record.serial,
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
                root.record(),
                store.resource(),
                wait,
                &mut reply.storage,
            )?;
        }
        Ok(reply)
    }
}
