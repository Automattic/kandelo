//! Room in a memory group that is about to come back.
//!
//! A parent hears that its child has ended before the child's Workers have
//! stopped (`program_control`). Until they have, the child's place in its group
//! (`group_place`) is still taken: its pages, and its part of the quotas. On
//! macOS, Linux and the BSDs that is all free by the time `wait` returns, and
//! programs count on it. The same goes for a thread and `pthread_join`. So
//! whatever finds a group full asks here whether an ended program or thread is
//! about to leave it, and then tries again instead of failing.
//!
//! That ends: a host waits for a Worker only so long, and then says that it may
//! still be there (`Gone::Perhaps`). Nobody waits for the place of such a
//! program, because it never comes back. A thread like that ends its program.

use crate::memory_group::{MemoryGroupAttributes, MemoryGroupId};
use crate::process::{HostIO, ProcessState};
use crate::process_table::ProcessTable;
use crate::group_operation::{Kind, Request};
use wasm_posix_shared::memory_group::ReceiptRecord;
use wasm_posix_shared::process_memory::{PAGES_PER_THREAD_SLOT, WASM_PAGE_SIZE};
use wasm_posix_shared::{Errno, Syscall, memgroup};

impl ProcessTable {
    /// Whether a program or a thread that has ended is about to leave `group`.
    pub(crate) fn room_is_coming(&self, group: MemoryGroupId) -> bool {
        let groups = self.memory_groups_ref();
        groups.has_stopping_task(group)
            || groups.returnable_images(group).any(|(pid, generation)| self.has_ended(pid, generation))
    }

    /// Whether every program of `group` has ended and is about to leave it, so
    /// that the group is about to end.
    fn is_ending(&self, group: MemoryGroupId) -> bool {
        let groups = self.memory_groups_ref();
        let Ok(snapshot) = groups.snapshot(group) else { return false };
        let leaving = groups.returnable_images(group).filter(|&(pid, generation)| self.has_ended(pid, generation));
        snapshot.images != 0 && !groups.is_held(group) && leaving.count() == snapshot.images as usize
    }

    fn has_ended(&self, pid: u32, generation: u64) -> bool {
        self.get(pid).is_none_or(|proc| {
            matches!(proc.state, ProcessState::Exited | ProcessState::Limbo) || proc.exec_generation > generation
        })
    }

    /// Create a group. `EAGAIN` when its name, the GPU or its memory still
    /// belong to a group that is ending: try again.
    pub(crate) fn create_memory_group(
        &mut self, attributes: MemoryGroupAttributes, host: &mut dyn HostIO,
    ) -> Result<MemoryGroupId, Errno> {
        // One whose last program has left ends now.
        self.settle_memory_group_lifetimes(host);
        let groups = self.memory_groups();
        let error = match groups.create_owned(attributes) {
            Ok(group) => return Ok(group),
            Err(error) => error,
        };
        let makes_way = match error {
            Errno::EEXIST => {
                let name = memgroup::name_bytes(&attributes.name).unwrap_or(&[]);
                groups.find_by_name(name).is_some_and(|group| self.is_ending(group))
            }
            Errno::EBUSY => groups.gpu_group().is_some_and(|group| self.is_ending(group)),
            Errno::ENOMEM if attributes.memory_bytes <= groups.machine().total_bytes => {
                let groups = self.memory_groups_ref();
                let mut next = groups.next_group(0);
                core::iter::from_fn(|| {
                    let group = next?;
                    next = groups.next_group(group.as_raw());
                    Some(group)
                }).any(|group| self.is_ending(group))
            }
            _ => false,
        };
        Err(if makes_way { Errno::EAGAIN } else { error })
    }

    /// Whether `caller`, whose group has no `pages` more for it, has to wait
    /// for them.
    pub(crate) fn group_growth_awaits_room(&mut self, caller: ReceiptRecord, pages: u32) -> bool {
        // More than the program may ever have never comes.
        let fits = self.get(caller.pid).and_then(|proc| {
            Some(pages <= proc.memory.group_virtual_maximum()? - proc.memory.group_virtual_extent()?)
        });
        fits == Some(true) && self.memory_groups().resolve_group(caller.group).is_ok_and(|group| self.room_is_coming(group))
    }

    /// Whether `request` of `caller` has to wait for room. It has not taken
    /// anything yet. Asks for the most that it can need: at worst it waits when
    /// it did not have to.
    pub(crate) fn group_operation_awaits_room(
        &mut self, caller: ReceiptRecord, request: &Request, host: &mut dyn HostIO,
    ) -> Result<bool, Errno> {
        let group = self.memory_groups().resolve_group(caller.group)?;
        if !self.room_is_coming(group) {
            return Ok(false);
        }
        let pages = |bytes: u64| bytes.div_ceil(WASM_PAGE_SIZE as u64);
        let is = |syscall: Syscall| request.syscall == syscall as u32;
        let memory = &self.get(caller.pid).ok_or(Errno::ESRCH)?.memory;
        let (processes, tasks, wanted) = match request.kind {
            Kind::Fork => {
                let table = pages(u64::from(memory.group_virtual_maximum().ok_or(Errno::EOPNOTSUPP)?) * 4);
                // With copy-on-write that is far too much: at worst it waits
                // for a program that is about to leave anyway.
                let copied = self.memory_groups_ref().storage(group)?.private_pages(caller)?;
                // And what its thread has of its own.
                (1, 1, copied + table + u64::from(PAGES_PER_THREAD_SLOT))
            }
            Kind::Clone => (0, 1, u64::from(PAGES_PER_THREAD_SLOT) + 1),
            Kind::Mapping if is(Syscall::Mmap) => (0, 0, pages(request.args[1])),
            Kind::Mapping if is(Syscall::Mremap) => (0, 0, pages(request.args[2])),
            Kind::Mapping if is(Syscall::Brk) => (0, 0, pages(request.args[0].saturating_sub(memory.get_brk() as u64))),
            _ => return Ok(false),
        };
        let snapshot = self.memory_groups().snapshot(group)?;
        let limits = snapshot.limits;
        if snapshot.processes + processes > limits.maximum_processes || snapshot.tasks + tasks > limits.maximum_tasks {
            return Ok(true);
        }
        let taken = self.memory_groups().storage_allocated_pages(group, host)?;
        Ok(u64::from(taken) + wanted > u64::from(limits.maximum_pages))
    }
}
