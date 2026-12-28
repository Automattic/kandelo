use core::ops::{Deref, DerefMut};

/// A vector with room for `N` items and no allocation.
pub struct List<T, const N: usize> {
    len: usize,
    items: [T; N],
}

impl<T: Copy, const N: usize> List<T, N> {
    pub const fn new(empty: T) -> Self {
        Self { len: 0, items: [empty; N] }
    }

    /// Whether there was room.
    #[must_use]
    pub fn insert(&mut self, at: usize, item: T) -> bool {
        if self.len == N || at > self.len {
            return false;
        }
        self.items.copy_within(at..self.len, at + 1);
        self.items[at] = item;
        self.len += 1;
        true
    }

    pub fn remove(&mut self, at: usize) {
        if at < self.len {
            self.items.copy_within(at + 1..self.len, at);
            self.len -= 1;
        }
    }

    pub const fn is_full(&self) -> bool {
        self.len == N
    }
}

impl<T, const N: usize> Deref for List<T, N> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.items[..self.len]
    }
}

impl<T, const N: usize> DerefMut for List<T, N> {
    fn deref_mut(&mut self) -> &mut [T] {
        &mut self.items[..self.len]
    }
}
