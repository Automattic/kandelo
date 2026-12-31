//! Staged address-space metadata. No host page table, byte, device or kernel
//! process state is changed here. The syscall owner must retain the exact
//! process/image authority, stage backing/device effects and validate this plan
//! before publishing them. Ordinary syscalls do not use this path yet.
use super::{MappedRegion, MemoryManager, MmapRefusal};
use crate::IoBuffer;
use core::sync::atomic::{AtomicU64, Ordering};
use wasm_posix_shared::{mmap, Errno};

static LAST_CHANGE: AtomicU64 = AtomicU64::new(0);
const PAGE: usize = 65536;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemoryChange {
    Map { hint: usize, len: usize, prot: u32, flags: u32 },
    Unmap { addr: usize, len: usize },
    Protect { addr: usize, len: usize, prot: u32 },
    Remap { addr: usize, old_len: usize, new_len: usize, flags: u32 },
    Break { addr: usize },
    ReserveHost { len: usize, owner: wasm_posix_shared::memory_group::ReceiptRecord },
}

/// Host work still required before metadata can be committed. These are guest
/// addresses; they never authorize dereferencing kernel or group storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryChangeEffect {
    Map { addr: usize, len: usize, prot: u32, flags: u32 },
    Unmap { addr: usize, len: usize },
    Protect { addr: usize, len: usize, prot: u32 },
    Remap { old_addr: usize, old_len: usize, new_addr: usize, new_len: usize, prot: u32 },
    Break { old: usize, new: usize },
}

/// One-shot Rust custody. The two snapshots have admitted I/O metadata credit;
/// neither publishing nor cancellation needs another allocation. A failed
/// validation returns this owner so its actual manager can still cancel it.
#[must_use = "a prepared memory change must be committed or cancelled by its manager"]
pub(crate) struct PreparedMemoryChange {
    serial: u64,
    baseline: MemoryManager,
    proposed: MemoryManager,
    effect: MemoryChangeEffect,
    device_bo: Option<u32>,
    /// Sorted, disjoint `[start, end)` intervals of a scattered unmap. The
    /// effect then names their hull, and only these intervals lose pages:
    /// whatever lies between them (a fixed replacement, say) is untouched.
    /// Empty for every other change, including a contiguous unmap.
    fragments: alloc::vec::Vec<(usize, usize)>,
}
impl core::fmt::Debug for PreparedMemoryChange {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PreparedMemoryChange").field("serial", &self.serial)
            .field("effect", &self.effect).finish_non_exhaustive()
    }
}
impl PreparedMemoryChange {
    pub(crate) fn effect(&self) -> MemoryChangeEffect { self.effect }
    pub(crate) fn serial(&self) -> u64 { self.serial }
    pub(crate) fn unmap_fragments(&self) -> &[(usize, usize)] { &self.fragments }
    pub(crate) fn prepare_group_bo(&mut self, group: u32, bo: u32) -> Result<(), Errno> {
        let MemoryChangeEffect::Map { addr, len, prot, flags } = self.effect else { return Err(Errno::EINVAL); };
        if self.proposed.grouped_linear.is_none() { return Err(Errno::EOPNOTSUPP); }
        let mut name = alloc::vec::Vec::new();
        name.try_reserve_exact(14).map_err(|_| Errno::ENOMEM)?;
        name.extend_from_slice(b"/dev/dri/card0");
        let mut file = alloc::rc::Rc::try_new(super::MappingFile { dev: 0, ino: bo as u64, name,
            private_source: None, group_shared: None, psync_backing: None }).map_err(|_| Errno::ENOMEM)?;
        let object = crate::dri::with_registry(|r| r.prepare_group_storage(bo, group, self.serial))?;
        if len > object.length() {
            crate::dri::with_registry(|r| r.cancel_group_storage(bo, self.serial));
            return Err(Errno::EINVAL);
        }
        alloc::rc::Rc::get_mut(&mut file).expect("new BO mapping label").group_shared = Some(object);
        if !self.proposed.set_mapping_file(addr, 0, file) {
            crate::dri::with_registry(|r| r.cancel_group_storage(bo, self.serial));
            return Err(Errno::EIO);
        }
        // Device storage is shared; MAP_ANONYMOUS was only the internal
        // address allocator's input and must not describe the published VMA.
        let flags = (flags & !(mmap::MAP_PRIVATE | mmap::MAP_ANONYMOUS)) | mmap::MAP_SHARED;
        self.proposed.mappings.iter_mut().find(|m| m.addr == addr).unwrap().flags = flags;
        self.effect = MemoryChangeEffect::Map { addr, len, prot, flags };
        self.device_bo = Some(bo);
        Ok(())
    }
    pub(crate) fn prepare_group_shared(&mut self, group: u32) -> Result<(), Errno> {
        if self.device_bo.is_some() {
            return if self.shared_backing()?.is_some_and(|(object, _, _)| object.group() == group) {
                Ok(())
            } else { Err(Errno::EACCES) };
        }
        if let MemoryChangeEffect::Map { addr, len, flags, .. } = self.effect {
            if flags & mmap::MAP_SHARED != 0 {
                if self.proposed.grouped_linear.is_none() { return Err(Errno::EOPNOTSUPP); }
                if flags & mmap::MAP_ANONYMOUS == 0 {
                    let mapping = self.proposed.mappings.iter_mut().find(|m| m.addr == addr).ok_or(Errno::EIO)?;
                    let file = mapping.file.as_mut().and_then(alloc::rc::Rc::get_mut).ok_or(Errno::EIO)?;
                    if file.private_source.as_ref().is_some_and(|source| source.is_immutable_shared()) {
                        // Immutable file leases preserve shared-read semantics
                        // with independently reclaimable physical read copies.
                        // Keep MAP_SHARED in the VMA; only host allocation is
                        // private. No writable alias can exist during this lease.
                        self.effect = MemoryChangeEffect::Map { addr, len, flags: (flags & !mmap::MAP_SHARED) | mmap::MAP_PRIVATE,
                            prot: mapping.prot };
                        return Ok(());
                    }
                    let handle = file.private_source.as_ref().and_then(|s| s.kernel_handle()).ok_or(Errno::EOPNOTSUPP)?;
                    let (size, _) = crate::kernel_file_mapping::size_and_mode(handle)?;
                    let rounded = size.checked_add(65535).ok_or(Errno::ENOMEM)? & !65535;
                    let object_len = usize::try_from(rounded).map_err(|_| Errno::ENOMEM)?;
                    if object_len == 0 || mapping.file_offset % 65536 != 0
                        || mapping.file_offset.checked_add(len as u64).is_none_or(|end| end > rounded) {
                        return Err(Errno::EOPNOTSUPP);
                    }
                    file.group_shared = Some(crate::kernel_file_mapping::prepare_group_storage(handle, group, self.serial, object_len)?);
                } else {
                let object = super::GroupSharedMapping::new(group, self.serial, len)?;
                let mut name = alloc::vec::Vec::new();
                name.try_reserve_exact(19).map_err(|_| Errno::ENOMEM)?;
                name.extend_from_slice(b"/dev/zero (deleted)");
                let file = alloc::rc::Rc::try_new(super::MappingFile { dev: 0, ino: self.serial, name,
                    private_source: None, group_shared: Some(object), psync_backing: None }).map_err(|_| Errno::ENOMEM)?;
                if !self.proposed.set_mapping_file(addr, 0, file) { return Err(Errno::EIO); }
                }
            }
        }
        if let Some((object, length, offset)) = self.shared_backing()? {
            if object.0.group != group { return Err(Errno::EACCES); }
            let size = match self.effect { MemoryChangeEffect::Map { len, .. } => len,
                MemoryChangeEffect::Remap { new_len, .. } => new_len, _ => 0 };
            // Extending a VMA must not silently extend its underlying object.
            // EOF fault semantics are a separate supported-surface gate.
            if offset.checked_add(size as u64).is_none_or(|end| end > length) { return Err(Errno::EOPNOTSUPP); }
        }
        Ok(())
    }
    pub(crate) fn shared_backing(&self) -> Result<Option<(&super::GroupSharedMapping, u64, u64)>, Errno> {
        let address = match self.effect { MemoryChangeEffect::Map { addr, .. } => addr,
            MemoryChangeEffect::Remap { new_addr, .. } => new_addr, _ => return Ok(None) };
        let mapping = self.proposed.mappings.iter().find(|m| m.addr <= address && m.addr + m.len > address);
        let Some(mapping) = mapping else {
            // Host control reservations live in the MM's protected control
            // ledger, rather than its ordinary VMA table. They need private
            // physical pages and can never supply a shared-object backing.
            if let MemoryChangeEffect::Map { addr, len, .. } = self.effect {
                if self.proposed.grouped_linear.as_deref().is_some_and(|linear|
                    linear.controls.iter().any(|control| control.address == addr && control.length == len && control.owner.is_some())) {
                    return Ok(None);
                }
            }
            return Err(Errno::EIO);
        };
        let Some(object) = mapping.file.as_ref().and_then(|file| file.group_shared.as_ref()) else { return Ok(None); };
        Ok(Some((object, object.0.length as u64, mapping.offset_after(address - mapping.addr))))
    }
    pub(crate) fn shared_record(&self) -> Result<(u64, u64, u64), Errno> {
        Ok(self.shared_backing()?.map_or((0, 0, 0), |(object, length, offset)| (object.0.id, length, offset)))
    }
    pub(crate) fn private_population(&self) -> Result<Option<crate::group_memory_change::Population>, Errno> {
        let (address, len, lookup, advance) = match self.effect {
            MemoryChangeEffect::Map { addr, len, .. } => (addr, len, addr, 0),
            MemoryChangeEffect::Remap { old_addr, old_len, new_addr, new_len, .. } if new_len > old_len =>
                (new_addr + old_len, new_len - old_len, old_addr, old_len),
            _ => return Ok(None),
        };
        let mappings = if advance == 0 { &self.proposed.mappings } else { &self.baseline.mappings };
        let Some(mapping) = mappings.iter().find(|m| m.addr <= lookup && m.addr + m.len > lookup) else { return Ok(None); };
        let Some(file) = &mapping.file else { return Ok(None); };
        let Some(source) = &file.private_source else { return Ok(None); };
        if let Some(object) = &file.group_shared {
            if source.kernel_handle().is_some_and(crate::kernel_file_mapping::group_storage_committed) { return Ok(None); }
            // Promotion transfers all authoritative bytes, including portions
            // outside this first mapping. Zero padding remains newly allocated.
            return Ok(Some(crate::group_memory_change::Population { address: 0, len: object.length(), offset: 0, source: source.clone() }));
        }
        let offset = mapping.file_offset.checked_add((lookup - mapping.addr) as u64)
            .and_then(|offset| offset.checked_add(advance as u64)).ok_or(Errno::EOVERFLOW)?;
        if offset.checked_add(len as u64).is_none_or(|end| end > i64::MAX as u64) { return Err(Errno::EOVERFLOW); }
        Ok(Some(crate::group_memory_change::Population { address, len, offset, source: source.clone() }))
    }
    fn new_group_file(&self) -> Option<i64> {
        let MemoryChangeEffect::Map { addr, flags, .. } = self.effect else { return None; };
        if flags & mmap::MAP_SHARED == 0 || flags & mmap::MAP_ANONYMOUS != 0 { return None; }
        let file = self.proposed.mappings.iter().find(|m| m.addr == addr)?.file.as_ref()?;
        if file.group_shared.as_ref()?.id() != self.serial { return None; }
        file.private_source.as_ref()?.kernel_handle()
    }
}

fn next_change(sequence: &AtomicU64) -> Result<u64, Errno> {
    sequence.try_update(Ordering::Relaxed, Ordering::Relaxed, |old| old.checked_add(1))
        .map(|old| old + 1).map_err(|_| Errno::EOVERFLOW)
}
fn aligned_len(len: usize) -> Result<usize, Errno> {
    if len == 0 { return Err(Errno::EINVAL); }
    len.checked_add(PAGE - 1).map(|n| n & !(PAGE - 1)).ok_or(Errno::EINVAL)
}
fn interval(addr: usize, len: usize) -> Result<usize, Errno> {
    if addr % PAGE != 0 { return Err(Errno::EINVAL); }
    addr.checked_add(len).ok_or(Errno::EINVAL)
}

/// Restoring protection must restore a contiguous VMA, so a later mremap
/// does not mistake our own protection fragments for unrelated mappings.
/// Equal file labels are insufficient: backing and driver authority must be
/// identical, and file offsets must remain exactly contiguous.
fn append_protection_fragment(regions: &mut IoBuffer<MappedRegion>, next: MappedRegion) {
    if let Some(previous) = regions.last_mut() {
        let same_backing = match (&previous.file, &next.file) {
            (None, None) => match (&previous.anonymous_backing, &next.anonymous_backing) {
                (None, None) => true,
                (Some(left), Some(right)) =>
                    left.same_object(right) && left.offset.checked_add(previous.len as u64) == Some(right.offset),
                _ => false,
            },
            (Some(a), Some(b)) => alloc::rc::Rc::ptr_eq(a, b)
                && previous.file_offset.checked_add(previous.len as u64) == Some(next.file_offset),
            _ => false,
        };
        if previous.addr.checked_add(previous.len) == Some(next.addr)
            && previous.prot == next.prot && previous.flags == next.flags
            && previous.exact_mapping == next.exact_mapping && same_backing {
            if let Some(len) = previous.len.checked_add(next.len) {
                previous.len = len;
                return;
            }
        }
    }
    regions.push(next);
}

impl MemoryManager {
    pub(crate) fn has_pending_memory_change(&self) -> bool { self.pending_change.is_some() }
    pub(crate) fn owns_memory_change(&self, plan: &PreparedMemoryChange) -> bool {
        self.pending_change.map(core::num::NonZeroU64::get) == Some(plan.serial)
    }

    pub(crate) fn prepare_memory_change(&mut self, change: MemoryChange) -> Result<PreparedMemoryChange, Errno> {
        self.prepare_memory_change_with_file(change, None)
    }

    pub(crate) fn prepare_memory_change_with_file(&mut self, change: MemoryChange,
        file: Option<(alloc::rc::Rc<super::MappingFile>, u64)>) -> Result<PreparedMemoryChange, Errno> {
        if self.pending_change.is_some() { return Err(Errno::EBUSY); }
        let baseline = self.copy_for_change()?;
        let mut proposed = self.copy_for_change()?;
        let effect = proposed.apply_change(change)?;
        if let Some((file, offset)) = file {
            let MemoryChangeEffect::Map { addr, .. } = effect else { return Err(Errno::EINVAL); };
            if !proposed.set_mapping_file(addr, offset, file) { return Err(Errno::EIO); }
        }
        let serial = next_change(&LAST_CHANGE)?;
        // No fallible step follows acquiring live transaction custody.
        self.pending_change = core::num::NonZeroU64::new(serial);
        Ok(PreparedMemoryChange { serial, baseline, proposed, effect, device_bo: None, fragments: alloc::vec::Vec::new() })
    }

    /// One transaction that unmaps several disjoint intervals, such as every
    /// surviving fragment of an exact device mapping that a munmap or a
    /// MAP_FIXED split. Each interval is an ordinary unmap of the proposed
    /// snapshot, so either all of them publish together or none does.
    /// Adjacent intervals coalesce; a single result is a plain unmap.
    pub(crate) fn prepare_fragment_unmap(&mut self, fragments: &[(usize, usize)]) -> Result<PreparedMemoryChange, Errno> {
        if self.pending_change.is_some() { return Err(Errno::EBUSY); }
        if fragments.is_empty() || fragments.iter().any(|&(start, end)| start >= end)
            || fragments.windows(2).any(|pair| pair[0].1 > pair[1].0) {
            return Err(Errno::EINVAL);
        }
        let mut spans: alloc::vec::Vec<(usize, usize)> = alloc::vec::Vec::new();
        spans.try_reserve_exact(fragments.len()).map_err(|_| Errno::ENOMEM)?;
        for &(start, end) in fragments {
            match spans.last_mut() {
                Some(last) if last.1 == start => last.1 = end,
                _ => spans.push((start, end)),
            }
        }
        let baseline = self.copy_for_change()?;
        let mut proposed = self.copy_for_change()?;
        for &(start, end) in &spans {
            proposed.apply_change(MemoryChange::Unmap { addr: start, len: end - start })?;
        }
        let (addr, end) = (spans[0].0, spans[spans.len() - 1].1);
        let effect = MemoryChangeEffect::Unmap { addr, len: end - addr };
        if spans.len() == 1 { spans = alloc::vec::Vec::new(); }
        let serial = next_change(&LAST_CHANGE)?;
        // No fallible step follows acquiring live transaction custody.
        self.pending_change = core::num::NonZeroU64::new(serial);
        Ok(PreparedMemoryChange { serial, baseline, proposed, effect, device_bo: None, fragments: spans })
    }

    pub(crate) fn validate_memory_change(&self, plan: &PreparedMemoryChange) -> Result<(), Errno> {
        if self.pending_change.map(core::num::NonZeroU64::get) != Some(plan.serial) { return Err(Errno::ESRCH); }
        if !self.same_metadata(&plan.baseline) { return Err(Errno::EAGAIN); }
        Ok(())
    }

    pub(crate) fn commit_memory_change(&mut self, plan: PreparedMemoryChange)
        -> Result<MemoryChangeEffect, (Errno, PreparedMemoryChange)> {
        if let Err(error) = self.validate_memory_change(&plan) { return Err((error, plan)); }
        if let Some(handle) = plan.new_group_file() {
            if let Err(error) = crate::kernel_file_mapping::commit_group_storage(handle, plan.serial) { return Err((error, plan)); }
        }
        if let Some(bo) = plan.device_bo {
            let id = plan.shared_record().expect("prepared device backing").0;
            if let Err(error) = crate::dri::with_registry(|r| r.commit_group_storage(bo, id)) { return Err((error, plan)); }
        }
        let effect = plan.effect;
        // The per-image latch for unenforced protection is not memory state:
        // keep a record logged while the change was pending.
        let unenforced_protection_seen = self.unenforced_protection_seen;
        let old = core::mem::replace(self, plan.proposed);
        (self.shm_mappings, self.dri_bindings, self.displayed) = (old.shm_mappings, old.dri_bindings, old.displayed);
        self.unenforced_protection_seen |= unenforced_protection_seen;
        Ok(effect)
    }

    pub(crate) fn cancel_memory_change(&mut self, plan: PreparedMemoryChange)
        -> Result<(), (Errno, PreparedMemoryChange)> {
        if self.pending_change.map(core::num::NonZeroU64::get) != Some(plan.serial) { return Err((Errno::ESRCH, plan)); }
        if let Some(handle) = plan.new_group_file() { crate::kernel_file_mapping::cancel_group_storage(handle, plan.serial); }
        if let Some(bo) = plan.device_bo { crate::dri::with_registry(|r| r.cancel_group_storage(bo, plan.serial)); }
        // Cancellation never restores an old snapshot over intervening writes.
        self.pending_change = None;
        Ok(())
    }

    pub(super) fn copy_for_change(&self) -> Result<Self, Errno> {
        let mut mappings = IoBuffer::try_with_capacity(self.mappings.len())?;
        for mapping in &self.mappings { mappings.push(mapping.clone()); }
        let mut reserved_regions = IoBuffer::try_with_capacity(self.reserved_regions.len())?;
        for region in &self.reserved_regions { reserved_regions.push(*region); }
        let grouped_linear = match &self.grouped_linear { Some(linear) => Some(linear.copy()?), None => None };
        Ok(Self { mappings, reserved_regions, grouped_linear, pending_change: None,
            address_space_id: self.address_space_id,
            psync_lifetime: self.psync_lifetime.clone(),
            last_exact_mapping_id: self.last_exact_mapping_id,
            program_break: self.program_break, max_addr: self.max_addr,
            mmap_base: self.mmap_base, reserved_until: self.reserved_until,
            brk_limit: self.brk_limit, data_limit: self.data_limit, initial_brk: self.initial_brk,
            // They stay where they are (`commit_memory_change`).
            shm_mappings: IoBuffer::new(), dri_bindings: IoBuffer::new(), displayed: None,
            unenforced_protection_seen: self.unenforced_protection_seen })
    }

    fn same_metadata(&self, baseline: &Self) -> bool {
        self.last_exact_mapping_id == baseline.last_exact_mapping_id
            && self.program_break == baseline.program_break && self.max_addr == baseline.max_addr
            && self.mmap_base == baseline.mmap_base && self.reserved_until == baseline.reserved_until
            && self.brk_limit == baseline.brk_limit && self.data_limit == baseline.data_limit
            && self.initial_brk == baseline.initial_brk
            && match (&self.grouped_linear, &baseline.grouped_linear) {
                (Some(a), Some(b)) => a.same(b), (None, None) => true, _ => false,
            }
            && self.reserved_regions[..] == baseline.reserved_regions[..]
            && self.mappings.len() == baseline.mappings.len()
            && self.mappings.iter().zip(baseline.mappings.iter()).all(|(a, b)| {
                a == b && match (&a.file, &b.file) {
                    (Some(a), Some(b)) => alloc::rc::Rc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                }
            })
    }

    fn apply_change(&mut self, change: MemoryChange) -> Result<MemoryChangeEffect, Errno> {
        let effect: MemoryChangeEffect = match change {
            MemoryChange::ReserveHost { len, owner } => {
                if self.has_group_thread_control(owner) { return Err(Errno::EBUSY); }
                let len = aligned_len(len)?;
                let addr = self.reserve_host_region(len);
                if addr == mmap::MAP_FAILED { return Err(Errno::ENOMEM); }
                let linear = self.grouped_linear.as_deref_mut().ok_or(Errno::EOPNOTSUPP)?;
                linear.replace(addr, addr + len, Some(3))?;
                linear.controls.try_reserve(1)?;
                linear.controls.push(super::linear::GroupThreadControl { address: addr, length: len, owner: Some(owner) });
                Ok(MemoryChangeEffect::Map { addr, len, prot: 3, flags: mmap::MAP_PRIVATE | mmap::MAP_ANONYMOUS })
            }
            MemoryChange::Map { hint, len, prot, flags } => {
                let len = aligned_len(len)?;
                if prot & !7 != 0 || (flags & mmap::MAP_FIXED != 0 && hint % PAGE != 0) { return Err(Errno::EINVAL); }
                if self.grouped_linear.is_some() && flags & mmap::MAP_FIXED != 0
                    && self.overlaps_reserved_prefix(hint, len) { return Err(Errno::EINVAL); }
                let addr = self.try_mmap_anonymous(hint, len, prot, flags).map_err(|error| match error {
                    MmapRefusal::Invalid => Errno::EINVAL,
                    MmapRefusal::AddressSpaceExhausted
                    | MmapRefusal::KernelMemoryExhausted
                    | MmapRefusal::HostMemoryExhausted => Errno::ENOMEM,
                })?;
                if let Some(linear) = self.grouped_linear.as_deref_mut() { linear.replace(addr, addr + len, None)?; }
                Ok(MemoryChangeEffect::Map { addr, len, prot, flags })
            }
            MemoryChange::Unmap { addr, len } => {
                let len = aligned_len(len)?;
                let end = interval(addr, len)?;
                if self.overlaps_host_reserved_region(addr, len) { return Err(Errno::EINVAL); }
                self.munmap(addr, len)?;
                if let Some(linear) = self.grouped_linear.as_deref_mut() { linear.replace(addr, end, None)?; }
                Ok(MemoryChangeEffect::Unmap { addr, len })
            }
            MemoryChange::Protect { addr, len, prot } => {
                if prot & !7 != 0 { return Err(Errno::EINVAL); }
                let len = if len == 0 { 0 } else { aligned_len(len)? };
                let end = interval(addr, len)?;
                if self.overlaps_host_reserved_region(addr, len) { return Err(Errno::EINVAL); }
                if prot & mmap::PROT_WRITE != 0 && self.mappings.iter().any(|mapping|
                    mapping.addr < end && mapping.addr + mapping.len > addr
                    && mapping.file.as_ref().and_then(|file| file.private_source.as_ref()).is_some_and(|source| source.is_immutable_shared())) {
                    return Err(Errno::EACCES);
                }
                self.protect_mapped_range(addr, end, prot)?;
                Ok(MemoryChangeEffect::Protect { addr, len, prot })
            }
            MemoryChange::Break { addr } => {
                let old = self.get_brk();
                let new = self.set_brk(addr);
                if let Some(linear) = self.grouped_linear.as_deref_mut() {
                    let (start, end) = (Self::align_page_up(old.min(new)), Self::align_page_up(old.max(new)));
                    if new > old { linear.map_missing(start, end)?; }
                    else if new < old { linear.replace(start, end, None)?; }
                }
                Ok(MemoryChangeEffect::Break { old, new })
            }
            MemoryChange::Remap { addr, old_len, new_len, flags } => {
                if flags & !1 != 0 { return Err(Errno::EINVAL); }
                let old_len = aligned_len(old_len)?;
                let new_len = aligned_len(new_len)?;
                if new_len > old_len && self.mappings.iter().any(|mapping| mapping.addr <= addr && mapping.addr + mapping.len > addr
                    && mapping.file.as_ref().and_then(|file| file.private_source.as_ref()).is_some_and(|source| source.is_immutable_shared())) {
                    return Err(Errno::EOPNOTSUPP);
                }
                let end = interval(addr, old_len)?;
                if self.overlaps_host_reserved_region(addr, old_len) { return Err(Errno::EINVAL); }
                let original = self.mappings.iter().find(|m| m.addr <= addr && m.addr.checked_add(m.len).is_some_and(|e| e >= end))
                    .cloned().ok_or(Errno::EFAULT)?;
                let new_addr = if new_len <= old_len {
                    if new_len < old_len { self.munmap(addr + new_len, old_len - new_len)?; }
                    addr
                } else if self.can_grow_at(end, new_len - old_len) {
                    // Protection restoration may have joined this interval
                    // with its predecessor. Free space at `end` proves this
                    // is a suffix of the containing VMA; grow that VMA while
                    // preserving the predecessor's address and backing offset.
                    let extended = original.len.checked_add(new_len - old_len).ok_or(Errno::ENOMEM)?;
                    if !self.extend_mapping(original.addr, original.len, extended) { return Err(Errno::EFAULT); }
                    addr
                } else if flags & 1 != 0 {
                    self.reserve_mapping_slots(2)?;
                    let target = self.try_mmap_anonymous(0, new_len, original.prot, original.flags & !mmap::MAP_FIXED)
                        .map_err(|_| Errno::ENOMEM)?;
                    let delta = addr - original.addr;
                    self.preserve_remapped_backing(target, original.clone(), delta);
                    self.munmap(addr, old_len)?;
                    target
                } else { return Err(Errno::ENOMEM); };
                if let Some(linear) = self.grouped_linear.as_deref_mut() { linear.replace(new_addr, new_addr + new_len, None)?; }
                Ok(MemoryChangeEffect::Remap { old_addr: addr, old_len, new_addr, new_len, prot: original.prot })
            }
        }?;
        if let Some(linear) = self.grouped_linear.as_deref_mut() {
            let end = match effect {
                MemoryChangeEffect::Map { addr, len, .. } => addr + len,
                MemoryChangeEffect::Remap { new_addr, new_len, .. } => new_addr + new_len,
                MemoryChangeEffect::Break { new, .. } => new,
                _ => 0,
            };
            linear.extent_pages = linear.extent_pages.max(Self::align_page_up(end) as u32 / PAGE as u32);
        }
        Ok(effect)
    }

    /// A protection change must cover existing mmap or real linear intervals;
    /// a hole never acquires a mapping merely because protection was asked.
    fn protect_mapped_range(&mut self, addr: usize, end: usize, prot: u32) -> Result<(), Errno> {
        if addr == end { return Ok(()); }
        let mut cursor = addr;
        let linear = self.grouped_linear.as_deref().map(|state| &state.regions[..]).unwrap_or(&[]);
        let (mut map_index, mut linear_index) = (0, 0);
        while cursor < end {
            while map_index < self.mappings.len() && self.mappings[map_index].addr + self.mappings[map_index].len <= cursor { map_index += 1; }
            while linear_index < linear.len() && linear[linear_index].end <= cursor { linear_index += 1; }
            let mapped_end = self.mappings.get(map_index).filter(|m| m.addr <= cursor).map(|m| m.addr + m.len);
            let linear_end = linear.get(linear_index).filter(|r| r.start <= cursor).map(|r| r.end);
            match mapped_end.into_iter().chain(linear_end).max() {
                Some(limit) => cursor = limit.min(end), None => return Err(Errno::ENOMEM),
            }
        }
        if cursor != end { return Err(Errno::ENOMEM); }
        let capacity = self.mappings.len().checked_add(2).ok_or(Errno::ENOMEM)?;
        let mut replacement = IoBuffer::try_with_capacity(capacity)?;
        for mapping in &self.mappings {
            let map_end = mapping.addr + mapping.len;
            let start = addr.max(mapping.addr);
            let finish = end.min(map_end);
            if start >= finish { append_protection_fragment(&mut replacement, mapping.clone()); continue; }
            for (base, limit, rights) in [(mapping.addr, start, mapping.prot), (start, finish, prot), (finish, map_end, mapping.prot)] {
                if base >= limit { continue; }
                let mut fragment: MappedRegion = mapping.clone();
                fragment.addr = base; fragment.len = limit - base; fragment.prot = rights;
                fragment.advance_backing(base - mapping.addr);
                append_protection_fragment(&mut replacement, fragment);
            }
        }
        self.mappings = replacement;
        if let Some(linear) = self.grouped_linear.as_deref_mut() { linear.replace(addr, end, Some(prot))?; }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::MappingFile;
    use alloc::{rc::Rc, vec};
    const ANON: u32 = mmap::MAP_PRIVATE | mmap::MAP_ANONYMOUS;
    fn manager() -> MemoryManager {
        let mut mm = MemoryManager::new();
        mm.set_brk_base(PAGE);
        mm.set_mmap_base(4 * PAGE);
        mm.set_max_addr(32 * PAGE);
        mm
    }
    fn map(len: usize) -> MemoryChange { MemoryChange::Map { hint: 0, len, prot: 3, flags: ANON } }

    #[test]
    fn preparation_and_cancellation_do_not_publish_or_restore_live_mappings() {
        let mut mm = manager();
        let old = mm.mmap_anonymous(0, PAGE, 3, ANON);
        let before = mm.mappings().to_vec();
        let plan = mm.prepare_memory_change(MemoryChange::Map { hint: old, len: PAGE, prot: 1, flags: ANON | mmap::MAP_FIXED }).unwrap();
        assert_eq!(plan.effect(), MemoryChangeEffect::Map { addr: old, len: PAGE, prot: 1, flags: ANON | mmap::MAP_FIXED });
        assert_eq!(mm.mappings(), before);
        assert_eq!(mm.prepare_memory_change(map(PAGE)).unwrap_err(), Errno::EBUSY);
        let other = mm.mmap_anonymous(0, PAGE, 3, ANON);
        assert_eq!(mm.validate_memory_change(&plan), Err(Errno::EAGAIN));
        mm.cancel_memory_change(plan).unwrap();
        assert!(mm.is_mapped(other));
        assert_eq!(mm.mappings()[0].prot, 3);
        assert!(!mm.has_pending_memory_change());
    }

    #[test]
    fn exact_owner_and_consumption_survive_rejected_foreign_commit() {
        let mut a = manager();
        let mut b = manager();
        let left = a.prepare_memory_change(map(PAGE)).unwrap();
        let right = b.prepare_memory_change(map(2 * PAGE)).unwrap();
        let (error, left) = b.commit_memory_change(left).unwrap_err();
        assert_eq!(error, Errno::ESRCH);
        assert!(a.has_pending_memory_change() && b.has_pending_memory_change());
        a.commit_memory_change(left).unwrap();
        b.cancel_memory_change(right).unwrap();
        assert_eq!(a.mappings().len(), 1);
        assert!(b.mappings().is_empty());
        assert!(!a.has_pending_memory_change());
        let next = a.prepare_memory_change(map(PAGE)).unwrap();
        a.cancel_memory_change(next).unwrap();
    }

    #[test]
    fn publication_needs_no_new_metadata_allocation() {
        let mut mm = manager();
        mm.mmap_anonymous(0, 3 * PAGE, 3, ANON);
        let plan = mm.prepare_memory_change(MemoryChange::Protect { addr: 5 * PAGE, len: PAGE, prot: 1 }).unwrap();
        let held = crate::io_buffer::IO_MEMORY.usage().0;
        let _limit = crate::io_buffer::test_budget(held);
        mm.commit_memory_change(plan).unwrap();
        assert_eq!(mm.mappings().iter().map(|m| (m.addr, m.len, m.prot)).collect::<alloc::vec::Vec<_>>(),
            vec![(4 * PAGE, PAGE, 3), (5 * PAGE, PAGE, 1), (6 * PAGE, PAGE, 3)]);
    }

    #[test]
    fn split_protection_keeps_exact_file_identity_and_byte_offsets() {
        let mut mm = manager();
        let base = mm.mmap_anonymous(0, 3 * PAGE, 3, ANON);
        let file = Rc::new(MappingFile { dev: 7, ino: 9, name: vec![b'x'], private_source: None, group_shared: None, psync_backing: None });
        mm.set_mapping_file(base, 4096, file.clone());
        let plan = mm.prepare_memory_change(MemoryChange::Protect { addr: base + PAGE, len: PAGE, prot: 0 }).unwrap();
        assert_eq!(mm.mappings().len(), 1);
        mm.commit_memory_change(plan).unwrap();
        assert_eq!(mm.mappings().len(), 3);
        for (i, m) in mm.mappings().iter().enumerate() {
            assert!(Rc::ptr_eq(m.file.as_ref().unwrap(), &file));
            assert_eq!(m.file_offset, 4096 + (i * PAGE) as u64);
        }
    }

    #[test]
    fn restored_protection_allows_remapping_the_original_anonymous_interval() {
        let mut mm = manager();
        let base = mm.mmap_anonymous(0, 2 * PAGE, 3, ANON);
        for prot in [1, 3] {
            let plan = mm.prepare_memory_change(MemoryChange::Protect { addr: base, len: PAGE, prot }).unwrap();
            mm.commit_memory_change(plan).unwrap();
        }
        let plan = mm.prepare_memory_change(MemoryChange::Remap {
            addr: base, old_len: 2 * PAGE, new_len: 3 * PAGE, flags: 1,
        }).unwrap();
        assert_eq!(plan.effect(), MemoryChangeEffect::Remap {
            old_addr: base, old_len: 2 * PAGE, new_addr: base, new_len: 3 * PAGE, prot: 3,
        });
        mm.commit_memory_change(plan).unwrap();
        assert_eq!(mm.mappings().len(), 1);
        assert_eq!(mm.mappings()[0].len, 3 * PAGE);
    }

    #[test]
    fn protection_fragments_rejoin_only_with_contiguous_identical_backing() {
        let mut mm = manager();
        let base = mm.mmap_anonymous(0, 3 * PAGE, 3, ANON);
        let file = Rc::new(MappingFile { dev: 7, ino: 9, name: vec![b'x'], private_source: None, group_shared: None, psync_backing: None });
        mm.set_mapping_file(base, 4096, file.clone());
        for prot in [0, 3] {
            let plan = mm.prepare_memory_change(MemoryChange::Protect { addr: base + PAGE, len: PAGE, prot }).unwrap();
            mm.commit_memory_change(plan).unwrap();
        }
        assert_eq!(mm.mappings().len(), 1);
        assert_eq!(mm.mappings()[0].file_offset, 4096);
        assert!(Rc::ptr_eq(mm.mappings()[0].file.as_ref().unwrap(), &file));
        // Distinct Rc ownership must not be merged merely because metadata is
        // equal, and a gap/overlap in file offsets must remain a separate VMA.
        let mut parts = IoBuffer::try_with_capacity(3).unwrap();
        for (i, offset, backing) in [(0, 0, file.clone()), (1, PAGE as u64, Rc::new((*file).clone())),
            (2, PAGE as u64, file.clone())] {
            let mut part = MappedRegion::anonymous(base + i * PAGE, PAGE, 3, ANON);
            part.file = Some(backing); part.file_offset = offset;
            append_protection_fragment(&mut parts, part);
        }
        assert_eq!(parts.len(), 3);
        parts.clear();
        for (i, offset) in [(0, 0), (1, 2 * PAGE as u64)] {
            let mut part = MappedRegion::anonymous(base + i * PAGE, PAGE, 3, ANON);
            part.file = Some(file.clone()); part.file_offset = offset;
            append_protection_fragment(&mut parts, part);
        }
        assert_eq!(parts.len(), 2);
    }

    #[test]
    fn remap_grows_a_suffix_after_restored_protection_joins_a_neighbor() {
        let mut mm = manager();
        let neighbor = mm.mmap_anonymous(0, PAGE, 3, ANON);
        let base = mm.mmap_anonymous(0, 2 * PAGE, 3, ANON);
        assert_eq!(base, neighbor + PAGE);
        for prot in [1, 3] {
            let plan = mm.prepare_memory_change(MemoryChange::Protect { addr: base, len: PAGE, prot }).unwrap();
            mm.commit_memory_change(plan).unwrap();
        }
        assert_eq!(mm.mappings().len(), 1);
        let plan = mm.prepare_memory_change(MemoryChange::Remap {
            addr: base, old_len: 2 * PAGE, new_len: 3 * PAGE, flags: 1,
        }).unwrap();
        mm.commit_memory_change(plan).unwrap();
        assert_eq!(mm.mappings()[0].addr, neighbor);
        assert_eq!(mm.mappings()[0].len, 4 * PAGE);
    }

    #[test]
    fn protection_coalescing_preserves_holes_flags_rights_and_driver_identity() {
        use super::super::ExactMappingIdentity;
        let mut parts = IoBuffer::try_with_capacity(2).unwrap();
        let a = MappedRegion::anonymous(PAGE, PAGE, 3, ANON);
        for mut next in [MappedRegion::anonymous(3 * PAGE, PAGE, 3, ANON),
            MappedRegion::anonymous(2 * PAGE, PAGE, 1, ANON),
            MappedRegion::anonymous(2 * PAGE, PAGE, 3, ANON | mmap::MAP_FIXED),
            MappedRegion::anonymous(2 * PAGE, PAGE, 3, ANON)] {
            parts.clear(); parts.push(a.clone());
            if next.addr == 2 * PAGE && next.prot == 3 && next.flags == ANON {
                next.exact_mapping = Some(ExactMappingIdentity { id: 1, source_file: 2, source_bo: None });
            }
            append_protection_fragment(&mut parts, next);
            assert_eq!(parts.len(), 2);
        }
    }

    #[test]
    fn protection_of_a_hole_fails_without_mapping_it_or_taking_custody() {
        let mut mm = manager();
        let base = mm.mmap_anonymous(0, 3 * PAGE, 3, ANON);
        mm.munmap(base + PAGE, PAGE).unwrap();
        let before = mm.mappings().to_vec();
        assert_eq!(mm.prepare_memory_change(MemoryChange::Protect { addr: base, len: 3 * PAGE, prot: 1 }).unwrap_err(), Errno::ENOMEM);
        assert_eq!(mm.mappings(), before);
        assert!(!mm.has_pending_memory_change());
    }

    #[test]
    fn allocation_refusal_releases_staging_and_leaves_fixed_target_intact() {
        let mut mm = manager();
        let base = mm.mmap_anonymous(0, 3 * PAGE, 3, ANON);
        let before = mm.mappings().to_vec();
        let held = crate::io_buffer::IO_MEMORY.usage().0;
        {
            let _limit = crate::io_buffer::test_budget(held);
            assert_eq!(mm.prepare_memory_change(MemoryChange::Map { hint: base + PAGE, len: PAGE, prot: 0, flags: ANON | mmap::MAP_FIXED }).unwrap_err(), Errno::ENOMEM);
        }
        assert_eq!(mm.mappings(), before);
        assert!(!mm.has_pending_memory_change());
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, held);
    }

    #[test]
    fn cancellation_returns_all_staging_credit() {
        let mut mm = manager();
        mm.mmap_anonymous(0, PAGE, 3, ANON);
        let held = crate::io_buffer::IO_MEMORY.usage().0;
        let plan = mm.prepare_memory_change(map(PAGE)).unwrap();
        assert!(crate::io_buffer::IO_MEMORY.usage().0 > held);
        mm.cancel_memory_change(plan).unwrap();
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, held);
    }

    #[test]
    fn stale_commit_returns_its_owner_and_preserves_new_limit_and_mapping() {
        let mut mm = manager();
        let plan = mm.prepare_memory_change(map(PAGE)).unwrap();
        mm.set_data_limit(77);
        let address = mm.mmap_anonymous(0, 2 * PAGE, 1, ANON);
        let (error, plan) = mm.commit_memory_change(plan).unwrap_err();
        assert_eq!(error, Errno::EAGAIN);
        mm.cancel_memory_change(plan).unwrap();
        assert_eq!(mm.data_limit, 77);
        assert_eq!(mm.mappings()[0].addr, address);
        assert_eq!(mm.mappings()[0].len, 2 * PAGE);
    }

    #[test]
    fn equal_file_labels_and_consumed_mapping_ids_do_not_forge_baseline_identity() {
        let mut mm = manager();
        let base = mm.mmap_anonymous(0, PAGE, 3, ANON);
        let file = Rc::new(MappingFile { dev: 7, ino: 9, name: vec![b'x'], private_source: None, group_shared: None, psync_backing: None });
        mm.set_mapping_file(base, 0, file);
        let plan = mm.prepare_memory_change(map(PAGE)).unwrap();
        mm.set_mapping_file(base, 0, Rc::new(MappingFile { dev: 7, ino: 9, name: vec![b'x'], private_source: None, group_shared: None, psync_backing: None }));
        assert_eq!(mm.validate_memory_change(&plan), Err(Errno::EAGAIN));
        mm.cancel_memory_change(plan).unwrap();
        let plan = mm.prepare_memory_change(map(PAGE)).unwrap();
        mm.reserve_exact_mapping_id().unwrap();
        assert_eq!(mm.validate_memory_change(&plan), Err(Errno::EAGAIN));
        mm.cancel_memory_change(plan).unwrap();
    }

    #[test]
    fn staged_break_and_unmap_only_change_the_live_manager_on_commit() {
        let mut mm = manager();
        let plan = mm.prepare_memory_change(MemoryChange::Break { addr: 2 * PAGE }).unwrap();
        assert_eq!(plan.effect(), MemoryChangeEffect::Break { old: PAGE, new: 2 * PAGE });
        assert_eq!(mm.get_brk(), PAGE);
        mm.commit_memory_change(plan).unwrap();
        assert_eq!(mm.get_brk(), 2 * PAGE);
        let base = mm.mmap_anonymous(0, 3 * PAGE, 3, ANON);
        let plan = mm.prepare_memory_change(MemoryChange::Unmap { addr: base + PAGE, len: 1 }).unwrap();
        assert_eq!(plan.effect(), MemoryChangeEffect::Unmap { addr: base + PAGE, len: PAGE });
        assert_eq!(mm.mappings().len(), 1);
        mm.commit_memory_change(plan).unwrap();
        assert_eq!(mm.mappings().len(), 2);
    }

    #[test]
    fn moving_and_shrinking_remap_plans_keep_backing_offsets() {
        let mut mm = manager();
        let base = mm.mmap_anonymous(0, 3 * PAGE, 1, ANON);
        let file = Rc::new(MappingFile { dev: 3, ino: 5, name: vec![], private_source: None, group_shared: None, psync_backing: None });
        mm.set_mapping_file(base, 4096, file.clone());
        mm.mmap_anonymous(base + 3 * PAGE, PAGE, 3, ANON | mmap::MAP_FIXED);
        let plan = mm.prepare_memory_change(MemoryChange::Remap { addr: base, old_len: 3 * PAGE, new_len: 4 * PAGE, flags: 1 }).unwrap();
        let MemoryChangeEffect::Remap { new_addr, .. } = plan.effect() else { panic!("not remap") };
        assert_ne!(new_addr, base);
        assert!(mm.is_mapped(base));
        mm.commit_memory_change(plan).unwrap();
        assert!(!mm.is_mapped(base));
        let moved = mm.mappings().iter().find(|m| m.addr == new_addr).unwrap();
        assert_eq!(moved.file_offset, 4096);
        assert!(Rc::ptr_eq(moved.file.as_ref().unwrap(), &file));
        let plan = mm.prepare_memory_change(MemoryChange::Remap { addr: new_addr, old_len: 4 * PAGE, new_len: PAGE, flags: 0 }).unwrap();
        mm.commit_memory_change(plan).unwrap();
        assert_eq!(mm.mappings().iter().find(|m| m.addr == new_addr).unwrap().len, PAGE);
    }

    #[test]
    fn invalid_or_wrapped_operations_cannot_consume_a_plan_slot() {
        let mut mm = manager();
        for change in [map(0), MemoryChange::Unmap { addr: 1, len: PAGE },
            MemoryChange::Protect { addr: 0, len: PAGE, prot: 8 },
            MemoryChange::Remap { addr: 0, old_len: usize::MAX, new_len: PAGE, flags: 0 },
            MemoryChange::Remap { addr: 0, old_len: PAGE, new_len: PAGE, flags: 2 }] {
            assert!(mm.prepare_memory_change(change).is_err());
            assert!(!mm.has_pending_memory_change());
        }
    }

    #[test]
    fn transaction_serial_exhaustion_is_terminal_and_never_wraps() {
        let counter = AtomicU64::new(u64::MAX - 1);
        assert_eq!(next_change(&counter), Ok(u64::MAX));
        assert_eq!(next_change(&counter), Err(Errno::EOVERFLOW));
        assert_eq!(counter.load(Ordering::Relaxed), u64::MAX);
    }
}
