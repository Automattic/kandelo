use alloc::vec::{IntoIter, Vec};
use alloc::collections::VecDeque;
use core::ops::{Deref, DerefMut};
use wasm_posix_shared::Errno;
use wasm_posix_shared::platform_limits::LIVE_IO_BUDGET_BYTES;
use crate::metadata_budget::{MetadataBudget, MetadataReservation};

pub(crate) const WRITEBACK_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const DEFAULT_IO_BYTES: usize = LIVE_IO_BUDGET_BYTES + WRITEBACK_BYTES;
pub(crate) static IO_MEMORY: MetadataBudget = MetadataBudget::tracked(LIVE_IO_BUDGET_BYTES, &crate::metadata_budget::FILESYSTEM_ADMISSION);
pub(crate) static WRITEBACK_MEMORY: MetadataBudget = MetadataBudget::tracked(WRITEBACK_BYTES, &crate::metadata_budget::FILESYSTEM_ADMISSION);

pub(crate) fn reserve_payload(bytes: usize, writeback: bool) -> Result<MetadataReservation<'static>, Errno> {
    let budget = if writeback { &WRITEBACK_MEMORY } else { &IO_MEMORY };
    budget.reserve(bytes.checked_mul(2).ok_or(Errno::ENOMEM)?)
}

/// Unreserved bytes available for a new live I/O payload.
pub(crate) fn available_payload_bytes() -> usize {
    let (used, limit) = IO_MEMORY.usage();
    // Payload reservations charge two credits per byte.
    limit.saturating_sub(used) / 2
}

/// Temporary-owned staging cannot become a published IoBuffer without an
/// admitted replacement. Stage metadata can use the same bounded class while
/// it holds replacement guards; it never becomes retained kernel state.
pub(crate) struct StagedIoBuffer<Value> {
    values: Vec<Value>,
    reservation: MetadataReservation<'static>,
}

impl<Value> StagedIoBuffer<Value> {
    pub(crate) fn try_with_capacity(capacity: usize) -> Result<Self, Errno> {
        let credits = capacity.checked_mul(core::mem::size_of::<Value>())
            .and_then(|bytes| bytes.checked_mul(2)).ok_or(Errno::ENOMEM)?;
        let mut reservation = IO_MEMORY.reserve_temporary(credits)?;
        let mut values = Vec::new();
        values.try_reserve_exact(capacity).map_err(|_| Errno::ENOMEM)?;
        reservation.resize(values.capacity().checked_mul(core::mem::size_of::<Value>())
            .and_then(|bytes| bytes.checked_mul(2)).ok_or(Errno::ENOMEM)?)?;
        Ok(Self { values, reservation })
    }

    pub(crate) fn push(&mut self, value: Value) {
        assert!(self.values.len() < self.values.capacity(), "staged I/O publication lacks capacity");
        self.values.push(value);
    }

    pub(crate) fn prepare_replacing<'a>(
        mut self, target: &'a mut Option<IoBuffer<Value>>,
    ) -> Result<PreparedIoBufferReplacement<'a, Value>, Errno> {
        let budget = self.reservation.budget();
        if target.as_ref().is_some_and(|old| !core::ptr::eq(old.budget(), budget)) {
            return Err(Errno::EIO);
        }
        let old_bytes = target.as_ref().map_or(0, |old| old.reservation.bytes());
        let growth = self.reservation.bytes().saturating_sub(old_bytes);
        let live_surplus = if growth == 0 { budget.empty() } else { budget.reserve(growth)? };
        let temporary_surplus = self.reservation.split(growth);
        let mut matched = match target.as_mut() {
            Some(old) => old.reservation.split(old_bytes.min(self.reservation.bytes())),
            None => budget.empty(),
        };
        // WHY: exchange equal matched credits, retain a shrinking old buffer's
        // unmatched LIVE credit, and escrow a growing incoming buffer's TEMP
        // surplus beside separately admitted LIVE growth. Neither class lends
        // rollback headroom to later work; Drop cannot increase either class,
        // even when mixed-size guards are committed/dropped in arbitrary order.
        if let Err(error) = budget.exchange(&mut [&mut self.reservation], &mut [&mut matched]) {
            if let Some(old) = target.as_mut() { old.reservation.merge(matched); }
            return Err(error);
        }
        Ok(PreparedIoBufferReplacement {
            target, incoming: Some(self), matched, live_surplus, temporary_surplus,
        })
    }
}

impl<Value: Copy> StagedIoBuffer<Value> {
    pub(crate) fn try_filled(length: usize, value: Value) -> Result<Self, Errno> {
        let mut staged = Self::try_with_capacity(length)?;
        staged.values.resize(length, value);
        Ok(staged)
    }
}

impl<Value> Deref for StagedIoBuffer<Value> {
    type Target = [Value];
    fn deref(&self) -> &[Value] { &self.values }
}

impl<Value> DerefMut for StagedIoBuffer<Value> {
    fn deref_mut(&mut self) -> &mut [Value] { &mut self.values }
}

impl<Value> IntoIterator for StagedIoBuffer<Value> {
    type Item = Value;
    type IntoIter = IoIntoIter<Value>;
    fn into_iter(self) -> Self::IntoIter {
        IoIntoIter { values: self.values.into_iter(), _reservation: self.reservation }
    }
}

/// The exclusive target borrow prevents a demoted old allocation from escaping
/// while its replacement owns the live credit. Only commit publishes incoming
/// bytes; all error/drop paths restore the exact original allocation and credit.
pub(crate) struct PreparedIoBufferReplacement<'a, Value> {
    target: &'a mut Option<IoBuffer<Value>>,
    incoming: Option<StagedIoBuffer<Value>>,
    matched: MetadataReservation<'static>,
    live_surplus: MetadataReservation<'static>,
    temporary_surplus: MetadataReservation<'static>,
}

impl<Value> PreparedIoBufferReplacement<'_, Value> {
    pub(crate) fn latest(&self) -> &[Value] { self.incoming.as_ref().expect("prepared replacement") }
    pub(crate) fn original(&self) -> Option<&[Value]> { self.target.as_deref() }

    pub(crate) fn commit(mut self) {
        let StagedIoBuffer { values, mut reservation } = self.incoming.take().expect("prepared replacement");
        let admitted_growth = self.live_surplus.split(self.live_surplus.bytes());
        reservation.merge(admitted_growth);
        // Preparation already promoted this exact allocation. No fallible
        // admission may remain after the caller's first process-memory write.
        let old = self.target.replace(IoBuffer { values, reservation });
        drop(old);
    }
}

impl<Value> Drop for PreparedIoBufferReplacement<'_, Value> {
    fn drop(&mut self) {
        if let Some(incoming) = self.incoming.as_mut() {
            incoming.reservation.budget().exchange(
                &mut [&mut self.matched], &mut [&mut incoming.reservation],
            ).expect("replacement rollback exchanges equal admitted credits");
            let restored_temporary = self.temporary_surplus.split(self.temporary_surplus.bytes());
            incoming.reservation.merge(restored_temporary);
            if let Some(old) = self.target.as_mut() {
                let restored = self.matched.split(self.matched.bytes());
                old.reservation.merge(restored);
            }
        }
    }
}

pub struct IoBuffer<Value> {
    values: Vec<Value>,
    reservation: MetadataReservation<'static>,
}

impl<Value> Default for IoBuffer<Value> {
    fn default() -> Self { Self::new() }
}

impl<Value> crate::prepared_map::MapMemory for IoBuffer<Value> {
    fn heap_bytes(&self) -> Result<usize, Errno> { Ok(0) }
}

impl<Value> IoBuffer<Value> {
    pub const fn new() -> Self {
        Self::new_in(&IO_MEMORY)
    }

    pub fn try_with_capacity(capacity: usize) -> Result<Self, Errno> {
        let mut buffer = Self::new();
        buffer.try_reserve_exact(capacity)?;
        Ok(buffer)
    }

    pub fn try_reserve_exact(&mut self, additional: usize) -> Result<(), Errno> {
        let capacity = self.values.len().checked_add(additional).ok_or(Errno::ENOMEM)?;
        self.reserve_with(capacity, |values| values.try_reserve_exact(capacity).map_err(|_| Errno::ENOMEM))
    }

    pub fn try_reserve(&mut self, additional: usize) -> Result<(), Errno> {
        let length = self.values.len().checked_add(additional).ok_or(Errno::ENOMEM)?;
        if length <= self.values.capacity() { return Ok(()); }
        let capacity = length.max(self.values.capacity().saturating_mul(2)).max(4);
        self.reserve_with(capacity, |values| values.try_reserve_exact(capacity).map_err(|_| Errno::ENOMEM))
            .or_else(|_| self.reserve_with(length, |values| values.try_reserve_exact(length).map_err(|_| Errno::ENOMEM)))
    }

    #[cfg(test)]
    pub(crate) fn try_adopt(values: Vec<Value>) -> Result<Self, Errno> {
        let bytes = values.capacity().checked_mul(core::mem::size_of::<Value>()).ok_or(Errno::ENOMEM)?;
        Ok(Self { values, reservation: reserve_payload(bytes, false)? })
    }

    pub(crate) const fn new_in(budget: &'static MetadataBudget) -> Self {
        Self { values: Vec::new(), reservation: budget.empty() }
    }

    pub(crate) fn budget(&self) -> &'static MetadataBudget {
        self.reservation.budget()
    }

    /// Admit an owned buffer before a kernel/host full-write initializer.
    /// The closure must leave the requested capacity owned by this buffer;
    /// callers publish initialized bytes only after exact backend success.
    #[doc(hidden)]
    pub fn allocate(
        capacity: usize,
        writeback: bool,
        allocate: impl FnOnce(&mut Vec<Value>) -> Result<(), Errno>,
    ) -> Result<Self, Errno> {
        let bytes = capacity.checked_mul(core::mem::size_of::<Value>()).ok_or(Errno::ENOMEM)?;
        let reservation = reserve_payload(bytes, writeback)?;
        let mut result = Self { values: Vec::new(), reservation };
        allocate(&mut result.values)?;
        if result.values.capacity() < capacity { return Err(Errno::EIO); }
        result.reconcile()?;
        Ok(result)
    }

    fn reconcile(&mut self) -> Result<(), Errno> {
        self.reservation.resize(self.values.capacity().checked_mul(core::mem::size_of::<Value>())
            .and_then(|bytes| bytes.checked_mul(2)).ok_or(Errno::ENOMEM)?)
    }

    pub(crate) fn reserve_with(
        &mut self,
        capacity: usize,
        allocate: impl FnOnce(&mut Vec<Value>) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        if capacity <= self.values.capacity() { return Ok(()); }
        let bytes = capacity.checked_mul(core::mem::size_of::<Value>())
            .and_then(|bytes| bytes.checked_mul(2)).ok_or(Errno::ENOMEM)?;
        let mut replacement = self.reservation.budget().reserve(bytes)?;
        let mut values = Vec::new();
        allocate(&mut values)?;
        if !values.is_empty() || values.capacity() < capacity { return Err(Errno::EIO); }
        let actual = values.capacity().checked_mul(core::mem::size_of::<Value>())
            .and_then(|bytes| bytes.checked_mul(2)).ok_or(Errno::ENOMEM)?;
        replacement.resize(actual)?;
        values.append(&mut self.values);
        self.values = values;
        self.reservation = replacement;
        Ok(())
    }

    /// Admit the backing being copied in the temporary I/O pool and publish
    /// it only if its final capacity can replace the live backing.
    pub(crate) fn grow_via_staging(&mut self, capacity: usize) -> Result<(), Errno> {
        if capacity <= self.values.capacity() { return Ok(()); }
        let StagedIoBuffer { mut values, mut reservation } = StagedIoBuffer::try_with_capacity(capacity)?;
        IO_MEMORY.exchange(&mut [&mut reservation], &mut [&mut self.reservation])?;
        values.append(&mut self.values);
        self.values = values;
        self.reservation = reservation;
        Ok(())
    }

    pub(crate) fn capacity(&self) -> usize { self.values.capacity() }
    pub fn as_slice(&self) -> &[Value] { &self.values }
    pub(crate) fn clear(&mut self) { self.values.clear(); }
    pub fn truncate(&mut self, length: usize) { self.values.truncate(length); }
    pub(crate) fn pop(&mut self) -> Option<Value> { self.values.pop() }
    pub(crate) fn remove(&mut self, index: usize) -> Value { self.values.remove(index) }
    pub(crate) fn swap_remove(&mut self, index: usize) -> Value { self.values.swap_remove(index) }
    pub(crate) fn retain(&mut self, keep: impl FnMut(&Value) -> bool) { self.values.retain(keep); }
    pub(crate) fn retain_mut(&mut self, keep: impl FnMut(&mut Value) -> bool) { self.values.retain_mut(keep); }

    pub fn push(&mut self, value: Value) {
        assert!(self.values.len() < self.values.capacity(), "I/O buffer publication lacks admitted capacity");
        self.values.push(value);
    }

    pub fn try_push(&mut self, value: Value) -> Result<(), Errno> {
        if self.values.len() == self.values.capacity() {
            let capacity = self.values.capacity().checked_mul(2).ok_or(Errno::ENOMEM)?.max(4);
            self.reserve_with(capacity, |values| {
                values.try_reserve_exact(capacity).map_err(|_| Errno::ENOMEM)
            })?;
        }
        self.push(value);
        Ok(())
    }

    pub(crate) fn insert(&mut self, index: usize, value: Value) {
        assert!(self.values.len() < self.values.capacity(), "I/O buffer insertion lacks admitted capacity");
        self.values.insert(index, value);
    }
}

impl<Value: Copy> IoBuffer<Value> {
    pub fn try_filled(length: usize, value: Value) -> Result<Self, Errno> {
        let mut buffer = Self::try_with_capacity(length)?;
        buffer.resize(length, value);
        Ok(buffer)
    }

    pub fn copy_from(values: &[Value]) -> Result<Self, Errno> {
        let mut buffer = Self::try_with_capacity(values.len())?;
        buffer.extend_from_slice(values);
        Ok(buffer)
    }

    pub(crate) fn resize(&mut self, length: usize, value: Value) {
        assert!(length <= self.values.capacity(), "I/O buffer resize lacks admitted capacity");
        self.values.resize(length, value);
    }

    pub fn extend_from_slice(&mut self, values: &[Value]) {
        assert!(values.len() <= self.values.capacity() - self.values.len(), "I/O buffer extension lacks admitted capacity");
        self.values.extend_from_slice(values);
    }
}

impl<Value> Deref for IoBuffer<Value> {
    type Target = [Value];
    fn deref(&self) -> &[Value] { &self.values }
}

impl<Value> DerefMut for IoBuffer<Value> {
    fn deref_mut(&mut self) -> &mut [Value] { &mut self.values }
}

impl<Value> AsRef<[Value]> for IoBuffer<Value> {
    fn as_ref(&self) -> &[Value] { &self.values }
}

impl<Value: core::fmt::Debug> core::fmt::Debug for IoBuffer<Value> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { self.values.fmt(formatter) }
}

impl<Value: PartialEq, Other: AsRef<[Value]> + ?Sized> PartialEq<Other> for IoBuffer<Value> {
    fn eq(&self, other: &Other) -> bool { self.values == other.as_ref() }
}

impl<Value: Eq> Eq for IoBuffer<Value> {}

impl core::fmt::Write for IoBuffer<u8> {
    fn write_str(&mut self, value: &str) -> core::fmt::Result {
        self.try_reserve(value.len()).map_err(|_| core::fmt::Error)?;
        self.extend_from_slice(value.as_bytes());
        Ok(())
    }
}

impl IoBuffer<u8> {
    pub(crate) fn try_write_fmt(&mut self, arguments: core::fmt::Arguments<'_>) -> Result<(), Errno> {
        core::fmt::write(self, arguments).map_err(|_| Errno::ENOMEM)
    }

    pub(crate) fn formatted(arguments: core::fmt::Arguments<'_>) -> Result<Self, Errno> {
        let mut output = Self::new();
        output.try_write_fmt(arguments)?;
        Ok(output)
    }
}

#[cfg(test)]
impl<Value: Clone> Clone for IoBuffer<Value> {
    fn clone(&self) -> Self {
        let mut cloned = Self::try_with_capacity(self.len()).unwrap();
        for value in self { cloned.push(value.clone()); }
        cloned
    }
}

pub struct IoIntoIter<Value> {
    values: IntoIter<Value>,
    _reservation: MetadataReservation<'static>,
}

impl<Value> Iterator for IoIntoIter<Value> {
    type Item = Value;
    fn next(&mut self) -> Option<Value> { self.values.next() }
    fn size_hint(&self) -> (usize, Option<usize>) { self.values.size_hint() }
}

impl<Value> ExactSizeIterator for IoIntoIter<Value> {}

impl<Value> DoubleEndedIterator for IoIntoIter<Value> {
    fn next_back(&mut self) -> Option<Value> { self.values.next_back() }
}

impl<Value> IntoIterator for IoBuffer<Value> {
    type Item = Value;
    type IntoIter = IoIntoIter<Value>;
    fn into_iter(self) -> Self::IntoIter {
        IoIntoIter { values: self.values.into_iter(), _reservation: self.reservation }
    }
}

impl<'a, Value> IntoIterator for &'a IoBuffer<Value> {
    type Item = &'a Value;
    type IntoIter = core::slice::Iter<'a, Value>;
    fn into_iter(self) -> Self::IntoIter { self.values.iter() }
}

impl<'a, Value> IntoIterator for &'a mut IoBuffer<Value> {
    type Item = &'a mut Value;
    type IntoIter = core::slice::IterMut<'a, Value>;
    fn into_iter(self) -> Self::IntoIter { self.values.iter_mut() }
}

pub struct IoDeque<Value> {
    values: VecDeque<Value>,
    reservation: MetadataReservation<'static>,
}

impl<Value> IoDeque<Value> {
    pub const fn new() -> Self {
        Self { values: VecDeque::new(), reservation: IO_MEMORY.empty() }
    }

    pub fn try_reserve(&mut self, additional: usize) -> Result<(), Errno> {
        let length = self.values.len().checked_add(additional).ok_or(Errno::ENOMEM)?;
        if length <= self.values.capacity() { return Ok(()); }
        let capacity = length.max(self.values.capacity().saturating_mul(2)).max(4);
        self.reserve_capacity(capacity).or_else(|_| self.reserve_capacity(length))
    }

    fn reserve_capacity(&mut self, capacity: usize) -> Result<(), Errno> {
        let bytes = capacity.checked_mul(core::mem::size_of::<Value>()).ok_or(Errno::ENOMEM)?;
        let mut reservation = reserve_payload(bytes, false)?;
        let mut values = VecDeque::new();
        values.try_reserve_exact(capacity).map_err(|_| Errno::ENOMEM)?;
        let actual = values.capacity().checked_mul(core::mem::size_of::<Value>())
            .and_then(|bytes| bytes.checked_mul(2)).ok_or(Errno::ENOMEM)?;
        reservation.resize(actual)?;
        values.append(&mut self.values);
        self.values = values;
        self.reservation = reservation;
        Ok(())
    }

    pub fn push_back(&mut self, value: Value) {
        assert!(self.values.len() < self.values.capacity(), "I/O queue publication lacks admitted capacity");
        self.values.push_back(value);
    }

    pub fn pop_front(&mut self) -> Option<Value> { self.values.pop_front() }
    pub(crate) fn remove(&mut self, index: usize) -> Option<Value> { self.values.remove(index) }
    pub fn clear(&mut self) { self.values.clear(); }
}

impl<Value> Default for IoDeque<Value> { fn default() -> Self { Self::new() } }

impl<Value: core::fmt::Debug> core::fmt::Debug for IoDeque<Value> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { self.values.fmt(formatter) }
}

impl<Value: Copy> IoDeque<Value> {
    pub(crate) fn extend_from_slice(&mut self, values: &[Value]) {
        assert!(values.len() <= self.values.capacity() - self.values.len(), "I/O queue extension lacks admitted capacity");
        self.values.extend(values.iter().copied());
    }

    pub(crate) fn try_clone_with_headroom(&self, additional: usize) -> Result<Self, Errno> {
        let mut cloned = Self::new();
        cloned.try_reserve(self.len().checked_add(additional).ok_or(Errno::ENOMEM)?)?;
        for value in self.values.iter().copied() { cloned.push_back(value); }
        Ok(cloned)
    }
}

impl<Value> Deref for IoDeque<Value> {
    type Target = VecDeque<Value>;
    fn deref(&self) -> &Self::Target { &self.values }
}

impl<'a, Value> IntoIterator for &'a mut IoDeque<Value> {
    type Item = &'a mut Value;
    type IntoIter = alloc::collections::vec_deque::IterMut<'a, Value>;
    fn into_iter(self) -> Self::IntoIter { self.values.iter_mut() }
}

pub struct IoDequeIntoIter<Value> {
    values: alloc::collections::vec_deque::IntoIter<Value>,
    _reservation: MetadataReservation<'static>,
}

impl<Value> Iterator for IoDequeIntoIter<Value> {
    type Item = Value;
    fn next(&mut self) -> Option<Value> { self.values.next() }
    fn size_hint(&self) -> (usize, Option<usize>) { self.values.size_hint() }
}

impl<Value> IntoIterator for IoDeque<Value> {
    type Item = Value;
    type IntoIter = IoDequeIntoIter<Value>;
    fn into_iter(self) -> Self::IntoIter {
        IoDequeIntoIter { values: self.values.into_iter(), _reservation: self.reservation }
    }
}

#[cfg(test)]
pub(crate) struct IoBudgetGuard(usize);

#[cfg(test)]
pub(crate) fn test_budget(limit: usize) -> IoBudgetGuard {
    let previous = IO_MEMORY.usage().1;
    IO_MEMORY.set_limit(limit).unwrap();
    IoBudgetGuard(previous)
}

#[cfg(test)]
impl Drop for IoBudgetGuard {
    fn drop(&mut self) { IO_MEMORY.set_limit(self.0).unwrap(); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_replacement_commits_without_additional_live_credit() {
        let baseline = IO_MEMORY.usage().0;
        let temporary = IO_MEMORY.temporary_usage();
        let mut target = Some(IoBuffer::copy_from(b"original").unwrap());
        let incoming = StagedIoBuffer::try_filled(8, b'N').unwrap();
        let held = IO_MEMORY.usage().0;
        assert_eq!(IO_MEMORY.temporary_usage(), temporary + 16);
        {
            let _limit = test_budget(held);
            let prepared = incoming.prepare_replacing(&mut target).unwrap();
            assert_eq!(prepared.original(), Some(&b"original"[..]));
            assert_eq!(prepared.latest(), b"NNNNNNNN");
            assert_eq!(IO_MEMORY.usage().0, held);
            prepared.commit();
            assert_eq!(IO_MEMORY.usage().0, held);
        }
        assert_eq!(target.as_deref(), Some(&b"NNNNNNNN"[..]));
        assert_eq!(IO_MEMORY.temporary_usage(), temporary);
        drop(target);
        assert_eq!(IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn replacement_rollback_keeps_shrink_headroom_across_growing_peer() {
        let baseline = IO_MEMORY.usage().0;
        let temporary = IO_MEMORY.temporary_usage();
        let mut large = Some(IoBuffer::copy_from(b"12345678").unwrap());
        let mut small = Some(IoBuffer::copy_from(b"abcd").unwrap());
        let held = IO_MEMORY.usage().0;
        let shrinking = StagedIoBuffer::try_filled(4, b'S').unwrap()
            .prepare_replacing(&mut large).unwrap();
        // Shrinking cannot expose rollback headroom for this growing peer.
        assert_eq!(IO_MEMORY.usage().0, held);
        let growing = StagedIoBuffer::try_filled(8, b'G').unwrap()
            .prepare_replacing(&mut small).unwrap();
        let prepared = IO_MEMORY.usage().0;
        {
            let _limit = test_budget(prepared);
            drop(shrinking); // Deliberately not reverse preparation order.
            assert_eq!(IO_MEMORY.usage().0, prepared);
            drop(growing);
        }
        assert_eq!(large.as_deref(), Some(&b"12345678"[..]));
        assert_eq!(small.as_deref(), Some(&b"abcd"[..]));
        assert_eq!(IO_MEMORY.usage().0, held);
        assert_eq!(IO_MEMORY.temporary_usage(), temporary);
        drop((large, small));
        assert_eq!(IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn mixed_replacement_commit_and_drop_orders_preserve_live_custody() {
        let baseline = IO_MEMORY.usage().0;
        let temporary = IO_MEMORY.temporary_usage();
        for commit_shrink in [false, true] {
            let mut large = Some(IoBuffer::copy_from(b"12345678").unwrap());
            let mut small = Some(IoBuffer::copy_from(b"abcd").unwrap());
            let shrinking = StagedIoBuffer::try_filled(4, b'S').unwrap()
                .prepare_replacing(&mut large).unwrap();
            let growing = StagedIoBuffer::try_filled(8, b'G').unwrap()
                .prepare_replacing(&mut small).unwrap();
            let held = IO_MEMORY.usage().0;
            {
                let _limit = test_budget(held);
                if commit_shrink {
                    shrinking.commit();
                    drop(growing);
                } else {
                    growing.commit();
                    drop(shrinking);
                }
            }
            if commit_shrink {
                assert_eq!(large.as_deref(), Some(&b"SSSS"[..]));
                assert_eq!(small.as_deref(), Some(&b"abcd"[..]));
                assert_eq!(IO_MEMORY.usage().0, baseline + 16);
            } else {
                assert_eq!(large.as_deref(), Some(&b"12345678"[..]));
                assert_eq!(small.as_deref(), Some(&b"GGGGGGGG"[..]));
                assert_eq!(IO_MEMORY.usage().0, baseline + 32);
            }
            assert_eq!(IO_MEMORY.temporary_usage(), temporary);
            drop((large, small));
            assert_eq!(IO_MEMORY.usage().0, baseline);
        }
    }

    #[test]
    fn new_target_replacement_requires_live_admission_and_rolls_back_to_none() {
        let baseline = IO_MEMORY.usage().0;
        let temporary = IO_MEMORY.temporary_usage();
        let mut target = None;
        let prepared = StagedIoBuffer::try_filled(8, b'N').unwrap()
            .prepare_replacing(&mut target).unwrap();
        assert_eq!(prepared.original(), None);
        assert_eq!(IO_MEMORY.usage().0, baseline + 16);
        drop(prepared);
        assert!(target.is_none());
        assert_eq!(IO_MEMORY.usage().0, baseline);
        assert_eq!(IO_MEMORY.temporary_usage(), temporary);
        StagedIoBuffer::try_filled(8, b'N').unwrap()
            .prepare_replacing(&mut target).unwrap().commit();
        assert_eq!(target.as_deref(), Some(&b"NNNNNNNN"[..]));
        drop(target);
        assert_eq!(IO_MEMORY.usage().0, baseline);
        assert_eq!(IO_MEMORY.temporary_usage(), temporary);
    }

    #[test]
    fn later_replacement_refusal_restores_earlier_snapshot_and_all_credits() {
        let baseline = IO_MEMORY.usage().0;
        let temporary = IO_MEMORY.temporary_usage();
        let mut first = Some(IoBuffer::copy_from(b"original").unwrap());
        let mut second = Some(IoBuffer::copy_from(b"x").unwrap());
        let held = IO_MEMORY.usage().0;
        {
            let _limit = test_budget(held);
            let prepared = StagedIoBuffer::try_filled(8, b'A').unwrap()
                .prepare_replacing(&mut first).unwrap();
            assert!(matches!(StagedIoBuffer::try_filled(8, b'B').unwrap()
                .prepare_replacing(&mut second), Err(Errno::ENOMEM)));
            drop(prepared);
            assert_eq!(IO_MEMORY.usage().0, held);
            assert_eq!(IO_MEMORY.temporary_usage(), temporary);
        }
        assert_eq!(first.as_deref(), Some(&b"original"[..]));
        assert_eq!(second.as_deref(), Some(&b"x"[..]));
        drop((first, second));
        assert_eq!(IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn growing_replacement_drop_cannot_spend_later_temporary_staging_headroom() {
        let baseline = IO_MEMORY.usage().0;
        let temporary = IO_MEMORY.temporary_usage();
        assert_eq!(temporary, 0);
        let mut target = Some(IoBuffer::copy_from(b"x").unwrap());
        let prepared = StagedIoBuffer::try_filled(4, b'N').unwrap()
            .prepare_replacing(&mut target).unwrap();
        let held = IO_MEMORY.usage().0;
        assert_eq!(IO_MEMORY.temporary_usage(), 8);
        {
            let _limit = test_budget(held);
            let mut refused = None;
            let later = StagedIoBuffer::try_filled(1, b'R').unwrap();
            let available = 2 * held - IO_MEMORY.temporary_usage();
            let filler = StagedIoBuffer::<u8>::try_with_capacity(available / 2).unwrap();
            assert_eq!(IO_MEMORY.temporary_usage(), 2 * held);
            assert!(matches!(later.prepare_replacing(&mut refused), Err(Errno::ENOMEM)));
            assert!(refused.is_none());
            let refill = StagedIoBuffer::try_filled(1, b'F').unwrap();
            assert_eq!(IO_MEMORY.temporary_usage(), 2 * held);
            // Keep later staging alive while rolling back the larger incoming
            // snapshot. Promoting its surplus early would now trap in Drop.
            drop(prepared);
            assert_eq!(IO_MEMORY.usage().0, baseline + 2);
            assert_eq!(IO_MEMORY.temporary_usage(), 2 * held - 8);
            drop((filler, refill));
            assert_eq!(IO_MEMORY.temporary_usage(), temporary);
        }
        assert_eq!(target.as_deref(), Some(&b"x"[..]));
        drop(target);
        assert_eq!(IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn staged_capacity_refusal_preserves_existing_temporary_bound() {
        let live = IO_MEMORY.usage().0;
        let temporary = IO_MEMORY.temporary_usage();
        let limit = live.max(temporary.div_ceil(2));
        let _limit = test_budget(limit);
        assert!(matches!(StagedIoBuffer::<u8>::try_with_capacity(limit + 1), Err(Errno::ENOMEM)));
        assert_eq!(IO_MEMORY.usage().0, live);
        assert_eq!(IO_MEMORY.temporary_usage(), temporary);
    }

    #[test]
    fn filled_buffer_refuses_before_publication_and_owns_retained_capacity() {
        let baseline = IO_MEMORY.usage().0;
        {
            let _limit = test_budget(baseline);
            assert!(matches!(IoBuffer::try_filled(4096, 7u8), Err(Errno::ENOMEM)));
        }
        assert_eq!(IO_MEMORY.usage().0, baseline);
        let buffer = IoBuffer::try_filled(4096, 7u8).unwrap();
        assert_eq!(buffer.len(), 4096);
        assert!(buffer.iter().all(|byte| *byte == 7));
        assert!(IO_MEMORY.usage().0 >= baseline + 8192);
        drop(buffer);
        assert_eq!(IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn fallible_push_preserves_move_only_owners_and_retries_after_reclaim() {
        use alloc::rc::Rc;
        use core::cell::Cell;
        struct Owner(Rc<Cell<usize>>);
        impl Drop for Owner {
            fn drop(&mut self) { self.0.set(self.0.get() + 1); }
        }
        let baseline = IO_MEMORY.usage().0;
        let dropped = Rc::new(Cell::new(0));
        let mut values = IoBuffer::new();
        {
            let _limit = test_budget(baseline);
            assert_eq!(values.try_push(Owner(dropped.clone())), Err(Errno::ENOMEM));
            assert!(values.is_empty());
            assert_eq!(dropped.get(), 1);
        }
        for _ in 0..4 { values.try_push(Owner(dropped.clone())).unwrap(); }
        let retained = IO_MEMORY.usage().0;
        {
            let _limit = test_budget(retained);
            assert_eq!(values.try_push(Owner(dropped.clone())), Err(Errno::ENOMEM));
            assert_eq!(values.len(), 4);
            assert_eq!(IO_MEMORY.usage().0, retained);
            assert_eq!(dropped.get(), 2);
        }
        values.try_push(Owner(dropped.clone())).unwrap();
        assert_eq!(values.len(), 5);
        drop(values);
        assert_eq!(dropped.get(), 7);
        assert_eq!(IO_MEMORY.usage().0, baseline);
    }

    fn buffer(capacity: usize) -> Result<IoBuffer<u64>, Errno> {
        IoBuffer::allocate(capacity, false, |values| values.try_reserve_exact(capacity).map_err(|_| Errno::ENOMEM))
    }

    #[test]
    fn deque_wrap_growth_refusal_exact_fallback_and_consumption_retain_credit() {
        let baseline = IO_MEMORY.usage().0;
        let mut values = IoDeque::new();
        values.try_reserve(4).unwrap();
        for value in 0u64..4 { values.push_back(value); }
        assert_eq!(values.pop_front(), Some(0));
        assert_eq!(values.pop_front(), Some(1));
        values.push_back(4);
        values.push_back(5);
        let old_credit = IO_MEMORY.usage().0 - baseline;
        let replacement_credit = 2 * 5 * core::mem::size_of::<u64>();
        {
            let _limit = test_budget(baseline + replacement_credit);
            assert_eq!(values.try_reserve(1), Err(Errno::ENOMEM));
            assert!(values.iter().copied().eq([2, 3, 4, 5]));
            assert_eq!(IO_MEMORY.usage().0, baseline + old_credit);
        }
        {
            let _limit = test_budget(baseline + old_credit + replacement_credit);
            values.try_reserve(1).unwrap();
            values.push_back(6);
            assert!(values.iter().copied().eq([2, 3, 4, 5, 6]));
            let held = IO_MEMORY.usage().0;
            let mut iterator = values.into_iter();
            for expected in 2..7 { assert_eq!(iterator.next(), Some(expected)); }
            assert_eq!(iterator.next(), None);
            assert_eq!(IO_MEMORY.usage().0, held);
            drop(iterator);
            assert_eq!(IO_MEMORY.usage().0, baseline);
        }
    }

    #[test]
    fn ownership_and_consuming_iterator_retain_actual_capacity_credit() {
        let baseline = IO_MEMORY.usage().0;
        let mut values = buffer(8).unwrap();
        let charge = values.capacity() * core::mem::size_of::<u64>() * 2;
        values.push(7);
        values.push(9);
        assert_eq!(IO_MEMORY.usage().0, baseline + charge);
        let mut iterator = values.into_iter();
        assert_eq!(iterator.next(), Some(7));
        assert_eq!(IO_MEMORY.usage().0, baseline + charge);
        assert_eq!(iterator.next(), Some(9));
        assert_eq!(iterator.next(), None);
        assert_eq!(IO_MEMORY.usage().0, baseline + charge);
        drop(iterator);
        assert_eq!(IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn quota_and_overflow_refuse_before_allocator_and_failed_allocations_release_credit() {
        let baseline = IO_MEMORY.usage().0;
        {
            let _limit = test_budget(baseline);
            assert_eq!(IoBuffer::<u64>::allocate(1, false, |_| panic!("allocator called after denied admission")), Err(Errno::ENOMEM));
        }
        assert_eq!(IoBuffer::<u64>::allocate(usize::MAX, false, |_| panic!("allocator called after overflow")), Err(Errno::ENOMEM));
        assert_eq!(IoBuffer::<u64>::allocate(8, false, |_| Err(Errno::ENOMEM)), Err(Errno::ENOMEM));
        assert_eq!(IO_MEMORY.usage().0, baseline);
        {
            let _limit = test_budget(baseline + 16);
            assert_eq!(IoBuffer::<u64>::allocate(1, false, |values| {
                values.try_reserve_exact(2).map_err(|_| Errno::ENOMEM)
            }), Err(Errno::ENOMEM));
        }
        assert_eq!(IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn growth_charges_both_buffers_and_preserves_original_on_every_refusal() {
        let baseline = IO_MEMORY.usage().0;
        let mut values = buffer(8).unwrap();
        values.extend_from_slice(&[11, 13]);
        let old = IO_MEMORY.usage().0;
        {
            let _limit = test_budget(old + 16 * 16 - 1);
            assert_eq!(values.reserve_with(16, |_| panic!("growth allocator called after denied admission")), Err(Errno::ENOMEM));
            assert_eq!(&*values, &[11, 13]);
            assert_eq!(IO_MEMORY.usage().0, old);
        }
        assert_eq!(values.reserve_with(16, |_| Err(Errno::ENOMEM)), Err(Errno::ENOMEM));
        assert_eq!(&*values, &[11, 13]);
        {
            let _limit = test_budget(old + 16 * 16);
            assert_eq!(values.reserve_with(16, |replacement| {
                replacement.try_reserve_exact(17).map_err(|_| Errno::ENOMEM)
            }), Err(Errno::ENOMEM));
            assert_eq!(&*values, &[11, 13]);
            assert_eq!(IO_MEMORY.usage().0, old);
        }
        values.reserve_with(16, |replacement| replacement.try_reserve_exact(16).map_err(|_| Errno::ENOMEM)).unwrap();
        assert_eq!(&*values, &[11, 13]);
        assert_eq!(IO_MEMORY.usage().0, baseline + values.capacity() * 16);
        drop(values);
        assert_eq!(IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn ordinary_exhaustion_cannot_spend_writeback_headroom() {
        let baseline = IO_MEMORY.usage().0;
        let writeback_before = WRITEBACK_MEMORY.usage().0;
        let _limit = test_budget(baseline);
        assert_eq!(buffer(1), Err(Errno::ENOMEM));
        let values = IoBuffer::<u8>::allocate(4096, true, |values| values.try_reserve_exact(4096).map_err(|_| Errno::ENOMEM)).unwrap();
        assert_eq!(IO_MEMORY.usage().0, baseline);
        assert_eq!(WRITEBACK_MEMORY.usage().0, writeback_before + values.capacity() * 2);
        drop(values);
        assert_eq!(WRITEBACK_MEMORY.usage().0, writeback_before);
    }

    #[test]
    fn move_only_growth_preserves_owners_on_refusal_and_moves_without_cloning() {
        struct Owner {
            allocation: alloc::boxed::Box<u64>,
            drops: alloc::rc::Rc<core::cell::Cell<usize>>,
        }
        impl Drop for Owner {
            fn drop(&mut self) { self.drops.set(self.drops.get() + 1); }
        }
        let baseline = IO_MEMORY.usage().0;
        let drops = alloc::rc::Rc::new(core::cell::Cell::new(0));
        let mut values = IoBuffer::new();
        values.reserve_with(1, |values| values.try_reserve_exact(1).map_err(|_| Errno::ENOMEM)).unwrap();
        values.push(Owner { allocation: alloc::boxed::Box::new(19), drops: drops.clone() });
        let address = &*values[0].allocation as *const u64;
        let old = IO_MEMORY.usage().0;
        let charge = 2 * 2 * core::mem::size_of::<Owner>();
        {
            let _limit = test_budget(old + charge - 1);
            assert_eq!(values.reserve_with(2, |_| panic!("allocation after refused ownership admission")), Err(Errno::ENOMEM));
        }
        assert_eq!(values.reserve_with(2, |_| Err(Errno::ENOMEM)), Err(Errno::ENOMEM));
        {
            let _limit = test_budget(old + charge);
            assert_eq!(values.reserve_with(2, |replacement| {
                replacement.try_reserve_exact(3).map_err(|_| Errno::ENOMEM)
            }), Err(Errno::ENOMEM));
        }
        assert_eq!(values.len(), 1);
        assert_eq!(&*values[0].allocation as *const u64, address);
        assert_eq!(drops.get(), 0);
        assert_eq!(IO_MEMORY.usage().0, old);
        values.reserve_with(2, |replacement| replacement.try_reserve_exact(2).map_err(|_| Errno::ENOMEM)).unwrap();
        assert_eq!(&*values[0].allocation as *const u64, address);
        assert_eq!(drops.get(), 0);
        assert_eq!(IO_MEMORY.usage().0, baseline + values.capacity() * core::mem::size_of::<Owner>() * 2);
        drop(values);
        assert_eq!(drops.get(), 1);
        assert_eq!(IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn growth_rejects_populated_replacement_without_mutating_original() {
        let baseline = IO_MEMORY.usage().0;
        let mut values = buffer(1).unwrap();
        values.push(23);
        let old = IO_MEMORY.usage().0;
        assert_eq!(values.reserve_with(2, |replacement| {
            replacement.try_reserve_exact(2).map_err(|_| Errno::ENOMEM)?;
            replacement.push(29);
            Ok(())
        }), Err(Errno::EIO));
        assert_eq!(&*values, &[23]);
        assert_eq!(IO_MEMORY.usage().0, old);
        drop(values);
        assert_eq!(IO_MEMORY.usage().0, baseline);
    }
}
