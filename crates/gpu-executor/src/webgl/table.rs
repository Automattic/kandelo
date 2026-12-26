//! A small map from numbers.

use alloc::vec::Vec;

/// Values by number, in number order.
///
/// WHY not `BTreeMap`: this renderer keeps more than a dozen kinds of object by
/// number, and each `BTreeMap` of a kind of its own adds several KB to a module
/// browsers download. Most tables hold a handful of objects, and a frame looks
/// them up far more often than it makes one.
pub struct Table<T>(Vec<(u32, T)>);

impl<T> Default for Table<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Table<T> {
    pub const fn new() -> Self {
        Table(Vec::new())
    }

    fn at(&self, key: u32) -> Result<usize, usize> {
        self.0.binary_search_by_key(&key, |entry| entry.0)
    }

    pub fn contains(&self, key: u32) -> bool {
        self.at(key).is_ok()
    }

    pub fn get(&self, key: u32) -> Option<&T> {
        Some(&self.0[self.at(key).ok()?].1)
    }

    pub fn get_mut(&mut self, key: u32) -> Option<&mut T> {
        let at = self.at(key).ok()?;
        Some(&mut self.0[at].1)
    }

    /// Keep `value` as `key`'s, in place of any before it.
    pub fn insert(&mut self, key: u32, value: T) {
        match self.at(key) {
            Ok(at) => self.0[at].1 = value,
            Err(at) => self.0.insert(at, (key, value)),
        }
    }

    pub fn remove(&mut self, key: u32) -> Option<T> {
        Some(self.0.remove(self.at(key).ok()?).1)
    }

    pub fn iter(&self) -> impl Iterator<Item = (u32, &T)> {
        self.0.iter().map(|entry| (entry.0, &entry.1))
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.0.iter_mut().map(|entry| &mut entry.1)
    }

    pub fn into_values(self) -> impl Iterator<Item = T> {
        self.0.into_iter().map(|entry| entry.1)
    }

    pub fn retain(&mut self, mut keep: impl FnMut(u32, &T) -> bool) {
        self.0.retain(|entry| keep(entry.0, &entry.1));
    }
}
