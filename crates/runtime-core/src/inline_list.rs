//! A list whose storage is part of the value.
//!
//! For short lists with a fixed bound on a path that runs for every system
//! call, where allocating from the kernel heap and charging the I/O budget
//! would cost more than the work the list serves.

use core::mem::MaybeUninit;
use core::ops::Deref;

/// Up to `CAPACITY` values, held inline.
pub struct InlineList<Value, const CAPACITY: usize> {
    /// The first `length` values are initialized.
    values: [MaybeUninit<Value>; CAPACITY],
    length: usize,
}

impl<Value, const CAPACITY: usize> InlineList<Value, CAPACITY> {
    pub const fn new() -> Self {
        Self { values: [const { MaybeUninit::uninit() }; CAPACITY], length: 0 }
    }

    /// Append `value`, or give it back when the list is full.
    pub fn try_push(&mut self, value: Value) -> Result<(), Value> {
        match self.values.get_mut(self.length) {
            Some(slot) => {
                slot.write(value);
                self.length += 1;
                Ok(())
            }
            None => Err(value),
        }
    }
}

impl<Value: Copy, const CAPACITY: usize> InlineList<Value, CAPACITY> {
    /// A copy of `source`, or `None` when it does not fit.
    pub fn copy_from(source: &[Value]) -> Option<Self> {
        let mut list = Self::new();
        list.values.get_mut(..source.len())?.write_copy_of_slice(source);
        list.length = source.len();
        Some(list)
    }
}

impl<Value, const CAPACITY: usize> Default for InlineList<Value, CAPACITY> {
    fn default() -> Self { Self::new() }
}

impl<Value, const CAPACITY: usize> Deref for InlineList<Value, CAPACITY> {
    type Target = [Value];
    fn deref(&self) -> &[Value] {
        // SAFETY: `length` never exceeds CAPACITY, and the first `length`
        // values are initialized.
        unsafe { core::slice::from_raw_parts(self.values.as_ptr().cast(), self.length) }
    }
}

impl<'a, Value, const CAPACITY: usize> IntoIterator for &'a InlineList<Value, CAPACITY> {
    type Item = &'a Value;
    type IntoIter = core::slice::Iter<'a, Value>;
    fn into_iter(self) -> Self::IntoIter { self.iter() }
}

impl<Value, const CAPACITY: usize> Drop for InlineList<Value, CAPACITY> {
    fn drop(&mut self) {
        let initialized = core::ptr::slice_from_raw_parts_mut(self.values.as_mut_ptr().cast::<Value>(), self.length);
        // SAFETY: as for `deref`; nothing reads the values afterwards.
        unsafe { core::ptr::drop_in_place(initialized) };
    }
}

impl<Value: core::fmt::Debug, const CAPACITY: usize> core::fmt::Debug for InlineList<Value, CAPACITY> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { (**self).fmt(formatter) }
}

impl<Value: PartialEq, const CAPACITY: usize> PartialEq for InlineList<Value, CAPACITY> {
    fn eq(&self, other: &Self) -> bool { **self == **other }
}

impl<Value: Eq, const CAPACITY: usize> Eq for InlineList<Value, CAPACITY> {}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::rc::Rc;

    #[test]
    fn a_full_list_gives_the_value_back() {
        let mut list = InlineList::<u8, 2>::new();
        assert_eq!(list.try_push(1), Ok(()));
        assert_eq!(list.try_push(2), Ok(()));
        assert_eq!(list.try_push(3), Err(3));
        assert_eq!(&*list, &[1, 2]);
    }

    #[test]
    fn copy_from_takes_what_fits() {
        assert_eq!(InlineList::<u8, 3>::copy_from(&[]).as_deref(), Some(&[][..]));
        assert_eq!(InlineList::<u8, 3>::copy_from(&[1, 2, 3]).as_deref(), Some(&[1, 2, 3][..]));
        assert!(InlineList::<u8, 3>::copy_from(&[1, 2, 3, 4]).is_none());
    }

    #[test]
    fn dropping_a_list_drops_only_its_values() {
        let value = Rc::new(());
        let mut list = InlineList::<Rc<()>, 4>::new();
        list.try_push(value.clone()).unwrap();
        list.try_push(value.clone()).unwrap();
        assert_eq!(Rc::strong_count(&value), 3);
        drop(list);
        assert_eq!(Rc::strong_count(&value), 1);
    }
}
