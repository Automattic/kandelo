//! Where the threads of a memory group's program have their channels and their
//! saved stacks.
use super::*;
use wasm_posix_shared::process_memory as M;
const PAGE: u32 = M::WASM_PAGE_SIZE;

impl ProcessTable {
    pub(crate) fn group_task_channel(&self, receipt: ReceiptRecord) -> Result<u32, Errno> {
        let process = self.get(receipt.pid).ok_or(Errno::ESRCH)?;
        if process.exec_generation != receipt.generation {
            return Err(Errno::ESRCH);
        }
        let channel = if receipt.pid == receipt.tid {
            process.main_channel_addr
        } else {
            let (start, _) = process.memory.group_thread_control_interval(receipt)?;
            start as u64 + u64::from(M::THREAD_SLOT_CHANNEL_PRIMARY_PAGE) * u64::from(PAGE)
        };
        u32::try_from(channel)
            .ok()
            .filter(|value| *value != 0)
            .ok_or(Errno::EFAULT)
    }

    /// Every live task of the caller's image with its completion channel.
    /// Fork copies the pages these span instead of aliasing them.
    fn group_fork_channels(
        &mut self,
        caller: ReceiptRecord,
    ) -> Result<crate::IoBuffer<(ReceiptRecord, u32)>, Errno> {
        let members = {
            let (store, parent) = self.memory_groups().storage_owner(caller)?;
            store.image_member_receipts(parent)?
        };
        let mut channels = crate::IoBuffer::try_with_capacity(members.len())?;
        for member in members.iter().copied() {
            channels.push((member, self.group_task_channel(member)?));
        }
        Ok(channels)
    }

    pub(super) fn group_caller_word(
        &mut self,
        receipt: ReceiptRecord,
        address: u32,
        host: &mut dyn HostIO,
    ) -> Result<u32, Errno> {
        let (store, admission) = self.memory_groups().storage_owner(receipt)?;
        store.execution_word(
            &HostMemory {
                resource: store.resource(),
                host,
            },
            admission,
            address,
        )
    }

    /// Give `child` a copy of the pages of `caller`, whose threads stand still
    /// for pause `epoch`, and say from where the child goes on.
    pub(super) fn copy_for_group_fork(
        &mut self, caller: ReceiptRecord, child: ReceiptRecord, epoch: u32, host: &mut dyn HostIO,
    ) -> Result<ForkLaunch, Errno> {
        let channel = self.group_task_channel(caller)?;
        let anchor = channel.checked_sub(M::FORK_SAVE_BUFFER_SIZE).ok_or(Errno::EFAULT)?;
        let continuation = self.group_caller_word(caller, anchor, host)?;
        let header = wasm_posix_shared::abi::wpk_fork_linked_chunk_header_size(4).ok_or(Errno::EIO)?;
        let process = self.get(caller.pid).ok_or(Errno::ESRCH)?;
        let extent = process.memory.group_virtual_extent().ok_or(Errno::EFAULT)?;
        let chunk = continuation.checked_sub(header).filter(|chunk| *chunk != 0 && *chunk % PAGE == 0);
        if chunk.is_none_or(|chunk| u64::from(chunk) + u64::from(PAGE) > u64::from(extent) * u64::from(PAGE)) {
            return Err(Errno::EFAULT);
        }
        // Where the caller's stack begins, if not where the program does.
        let root = match process.get_thread(caller.tid) {
            Some(thread) => {
                let (function, argument) = thread.entry.ok_or(Errno::EINVAL)?;
                let (address, length) = process.memory.group_thread_control_interval(caller)?;
                Some(ThreadRoot { function, argument, address, length })
            }
            None => process.thread_root,
        };
        let main = u32::try_from(process.main_channel_addr).ok().filter(|main| *main != 0).ok_or(Errno::EFAULT)?;
        let channels = self.group_fork_channels(caller)?;
        let written = self.get(caller.pid).ok_or(Errno::ESRCH)?.words_the_kernel_writes()?;
        self.memory_groups().prepare_storage_fork(caller, child, epoch, &channels, main, &written, host)?;
        // The call in the copied mailbox is the parent's.
        let (store, admission) = self.memory_groups().storage_owner(child)?;
        store.initialize_fork_channel(&mut HostMemory { resource: store.resource(), host }, admission, main)?;
        let process = self.get_mut(child.pid).ok_or(Errno::ESRCH)?;
        process.thread_root = root;
        process.main_channel_addr = main.into();
        Ok(ForkLaunch {
            child: child.pid,
            continuation: continuation.into(),
            root,
            slot: None,
        })
    }
}
