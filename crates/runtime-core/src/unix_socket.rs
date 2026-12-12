//! Bound AF_UNIX names and pathname socket metadata.
//!
//! A name refers to the socket endpoint itself. Fork, dup, and descriptor
//! transfer can keep that endpoint alive independently of the binding process.

extern crate alloc;

use alloc::vec::Vec;
use core::cell::UnsafeCell;
use wasm_posix_shared::Errno;
use crate::io_buffer::{IoBuffer, IO_MEMORY};
use crate::metadata_budget::MetadataBytes;
use crate::prepared_map::{PreparedEntry, PreparedMap};

pub(crate) struct PreparedUnixName(PreparedEntry<Vec<u8>, Option<u64>>);

impl PreparedUnixName {
    fn new(prefix: &[u8], suffix: &[u8], value: Option<u64>) -> Result<Self, Errno> {
        let length = prefix.len().checked_add(suffix.len()).ok_or(Errno::ENOMEM)?;
        let reservation = PreparedEntry::<Vec<u8>, Option<u64>>::reserve_in(&IO_MEMORY, length)?;
        let mut path = Vec::new();
        path.try_reserve_exact(length).map_err(|_| Errno::ENOMEM)?;
        path.extend_from_slice(prefix);
        path.extend_from_slice(suffix);
        Ok(Self(PreparedEntry::new_reserved_in(&IO_MEMORY, path, value, reservation)?))
    }
}

pub(crate) struct PreparedUnixRename {
    moves: IoBuffer<(MetadataBytes<'static>, PreparedUnixName)>,
    displaced: Option<MetadataBytes<'static>>,
}

/// Global registry mapping resolved paths to listening Unix sockets.
pub struct UnixSocketRegistry {
    pathname_generation: u64,
    entries: PreparedMap<Vec<u8>, Option<u64>>,
}

impl UnixSocketRegistry {
    pub(crate) fn pathname_generation(&self) -> u64 { self.pathname_generation }

    fn note_pathname_change(&mut self) {
        self.pathname_generation = self.pathname_generation.saturating_add(1);
    }

    pub const fn new() -> Self {
        UnixSocketRegistry {
            pathname_generation: 0,
            entries: PreparedMap::new(),
        }
    }

    /// Register a bound Unix socket at the given path.
    /// Returns false if the path is already in use.
    #[cfg(test)]
    pub fn register(&mut self, path: Vec<u8>, endpoint_id: u64) -> bool {
        match self.prepare_registration(&path, endpoint_id) {
            Ok(prepared) => self.publish_registration(prepared),
            Err(Errno::EADDRINUSE) => false,
            Err(error) => panic!("Unix socket fixture registration failed: {error:?}"),
        }
    }

    pub(crate) fn prepare_registration(&self, path: &[u8], endpoint_id: u64) -> Result<PreparedUnixName, Errno> {
        if self.entries.contains_key(path) {
            return Err(Errno::EADDRINUSE);
        }
        PreparedUnixName::new(path, &[], Some(endpoint_id))
    }

    pub(crate) fn publish_registration(&mut self, prepared: PreparedUnixName) -> bool {
        if self.entries.contains_key(prepared.0.key()) { return false; }
        let is_pathname = prepared.0.key().first() == Some(&b'/');
        self.entries.insert_prepared(prepared.0);
        if is_pathname { self.note_pathname_change(); }
        true
    }

    /// Remove the last live endpoint's name. A pathname still identifies
    /// its VFS node until unlink; an abstract name is immediately reusable.
    pub(crate) fn retire_endpoint(&mut self, endpoint_id: u64) {
        self.entries.retain(|path, endpoint| {
            if *endpoint != Some(endpoint_id) {
                return true;
            }
            *endpoint = None;
            path.first() != Some(&0)
        });
    }

    /// Re-key filesystem-backed socket metadata after a successful VFS
    /// rename. Replacing an existing destination removes that destination's
    /// old name, exactly as the filesystem operation did.
    #[cfg(test)]
    pub fn rename_path(&mut self, oldpath: &[u8], newpath: &[u8]) -> bool {
        let prepared = self.prepare_rename(oldpath, newpath).unwrap();
        self.publish_rename(prepared)
    }

    pub(crate) fn prepare_rename(&self, oldpath: &[u8], newpath: &[u8]) -> Result<PreparedUnixRename, Errno> {
        let mut moves = IoBuffer::new();
        if oldpath == newpath { return Ok(PreparedUnixRename { moves, displaced: None }); }
        let suffix_for = |path: &[u8]| {
            path == oldpath || (path.starts_with(oldpath) && path.get(oldpath.len()) == Some(&b'/'))
        };
        let count = self.entries.keys().filter(|path| suffix_for(path)).count();
        moves.try_reserve_exact(count)?;
        for (path, entry) in &self.entries {
            if !suffix_for(path) { continue; }
            let old = MetadataBytes::copy_from(&IO_MEMORY, path)?;
            let new = PreparedUnixName::new(newpath, &path[oldpath.len()..], *entry)?;
            moves.push((old, new));
        }
        let displaced = if count == 0 && self.entries.contains_key(newpath) {
            Some(MetadataBytes::copy_from(&IO_MEMORY, newpath)?)
        } else { None };
        Ok(PreparedUnixRename { moves, displaced })
    }

    pub(crate) fn publish_rename(&mut self, mut prepared: PreparedUnixRename) -> bool {
        let changed = !prepared.moves.is_empty() || prepared.displaced.is_some();
        for (old, new) in &mut prepared.moves {
            *new.0.value_mut() = self.entries.remove(old.as_ref()).expect("prepared Unix socket source disappeared");
        }
        for (_, entry) in prepared.moves { self.entries.insert_prepared(entry.0); }
        if let Some(path) = prepared.displaced { self.entries.remove(path.as_ref()); }
        if changed { self.note_pathname_change(); }
        changed
    }

    /// Look up a Unix socket by path.
    pub(crate) fn lookup(&self, path: &[u8]) -> Option<u64> {
        self.entries.get(path).copied().flatten()
    }

    /// Remove a Unix socket registration by path.
    pub fn unregister(&mut self, path: &[u8]) -> bool {
        let removed = self.entries.remove(path).is_some();
        if removed && path.first() == Some(&b'/') { self.note_pathname_change(); }
        removed
    }

    /// Remove every registration at or below `prefix`: a directory tree the
    /// kernel removes on its own.
    pub fn unregister_under(&mut self, prefix: &[u8]) {
        let before = self.entries.len();
        self.entries.retain(|path, _| !crate::fifo::contains_path(path, prefix));
        if self.entries.len() != before { self.note_pathname_change(); }
    }

    /// Check if a path is registered (for stat/lstat).
    pub fn contains(&self, path: &[u8]) -> bool {
        self.entries.contains_key(path)
    }
}

/// Wrapper for static global storage.
pub struct GlobalUnixSocketRegistry(pub UnsafeCell<UnixSocketRegistry>);

/// SAFETY: Access is serialized — the kernel services one syscall at a time.
unsafe impl Sync for GlobalUnixSocketRegistry {}

pub static UNIX_SOCKET_REGISTRY: GlobalUnixSocketRegistry =
    GlobalUnixSocketRegistry(UnsafeCell::new(UnixSocketRegistry::new()));

/// Get a mutable reference to the global Unix socket registry.
///
/// # Safety
/// Caller must ensure no other references exist. Safe in single-threaded kernel.
pub unsafe fn global_unix_socket_registry() -> &'static mut UnixSocketRegistry {
    unsafe { &mut *UNIX_SOCKET_REGISTRY.0.get() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_rename_prepares_prefix_moves_and_publishes_without_allocation() {
        let mut registry = UnixSocketRegistry::new();
        assert!(registry.register(b"/old/one".to_vec(), 31));
        assert!(registry.register(b"/old/two".to_vec(), 32));
        assert!(registry.register(b"/oldish/three".to_vec(), 33));
        assert!(registry.register(b"/new/one".to_vec(), 34));
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        {
            let _limit = crate::io_buffer::test_budget(baseline);
            assert!(matches!(registry.prepare_registration(b"/next", 35), Err(Errno::ENOMEM)));
            assert!(matches!(registry.prepare_rename(b"/old", b"/new"), Err(Errno::ENOMEM)));
        }
        crate::prepared_map::fail_after_allocations(1);
        let result = registry.prepare_rename(b"/old", b"/new");
        crate::prepared_map::fail_after_allocations(usize::MAX);
        assert!(matches!(result, Err(Errno::ENOMEM)));
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
        assert_eq!(registry.lookup(b"/old/one"), Some(31));
        assert_eq!(registry.lookup(b"/new/one"), Some(34));
        let prepared = registry.prepare_rename(b"/old", b"/new").unwrap();
        {
            let _limit = crate::io_buffer::test_budget(crate::io_buffer::IO_MEMORY.usage().0);
            assert!(registry.publish_rename(prepared));
        }
        assert!(registry.lookup(b"/old/one").is_none());
        assert!(registry.lookup(b"/old/two").is_none());
        assert_eq!(registry.lookup(b"/new/one"), Some(31));
        assert_eq!(registry.lookup(b"/new/two"), Some(32));
        assert_eq!(registry.lookup(b"/oldish/three"), Some(33));
        registry.retire_endpoint(31);
        assert!(registry.contains(b"/new/one"));
        assert_eq!(registry.lookup(b"/new/one"), None);
    }

    #[test]
    fn test_register_and_lookup() {
        let mut reg = UnixSocketRegistry::new();
        assert!(reg.register(b"/tmp/test.sock".to_vec(), 1));
        assert_eq!(reg.lookup(b"/tmp/test.sock"), Some(1));
    }

    #[test]
    fn test_duplicate_register_fails() {
        let mut reg = UnixSocketRegistry::new();
        assert!(reg.register(b"/tmp/test.sock".to_vec(), 1));
        assert!(!reg.register(b"/tmp/test.sock".to_vec(), 2));
    }

    #[test]
    fn test_unregister() {
        let mut reg = UnixSocketRegistry::new();
        reg.register(b"/tmp/test.sock".to_vec(), 1);
        assert!(reg.unregister(b"/tmp/test.sock"));
        assert!(reg.lookup(b"/tmp/test.sock").is_none());
    }

    #[test]
    fn rename_rekeys_path_and_owner_cleanup_finds_new_name() {
        let mut reg = UnixSocketRegistry::new();
        assert!(reg.register(b"/tmp/old.sock".to_vec(), 1));

        assert!(reg.rename_path(b"/tmp/old.sock", b"/tmp/new.sock"));
        assert!(reg.lookup(b"/tmp/old.sock").is_none());
        assert!(reg.lookup(b"/tmp/new.sock").is_some());

        reg.retire_endpoint(1);
        assert!(reg.lookup(b"/tmp/new.sock").is_none());
        assert!(reg.contains(b"/tmp/new.sock"));
    }

    #[test]
    fn rename_overwrites_stale_destination_registration() {
        let mut reg = UnixSocketRegistry::new();
        assert!(reg.register(b"/tmp/source.sock".to_vec(), 1));
        assert!(reg.register(b"/tmp/destination.sock".to_vec(), 2));

        assert!(reg.rename_path(b"/tmp/source.sock", b"/tmp/destination.sock"));
        assert_eq!(reg.lookup(b"/tmp/destination.sock"), Some(1));
    }

    #[test]
    fn test_pathname_metadata_remains_until_unlink() {
        let mut reg = UnixSocketRegistry::new();
        reg.register(b"/tmp/stale.sock".to_vec(), 1);
        reg.retire_endpoint(1);
        assert!(reg.contains(b"/tmp/stale.sock"));
        assert!(reg.lookup(b"/tmp/stale.sock").is_none());
        assert!(reg.unregister(b"/tmp/stale.sock"));
        assert!(!reg.contains(b"/tmp/stale.sock"));
    }

    #[test]
    fn test_contains() {
        let mut reg = UnixSocketRegistry::new();
        assert!(!reg.contains(b"/tmp/test.sock"));
        reg.register(b"/tmp/test.sock".to_vec(), 1);
        assert!(reg.contains(b"/tmp/test.sock"));
    }

    #[test]
    fn test_reregister_after_unregister() {
        let mut reg = UnixSocketRegistry::new();
        reg.register(b"/tmp/test.sock".to_vec(), 1);
        reg.unregister(b"/tmp/test.sock");
        assert!(reg.register(b"/tmp/test.sock".to_vec(), 2));
        assert_eq!(reg.lookup(b"/tmp/test.sock"), Some(2));
    }

    #[test]
    fn abstract_name_is_reusable_after_retirement() {
        let mut reg = UnixSocketRegistry::new();
        assert!(reg.register(b"\0abstract".to_vec(), 10));
        reg.retire_endpoint(10);
        assert!(!reg.contains(b"\0abstract"));
        assert!(reg.register(b"\0abstract".to_vec(), 20));
    }

    #[test]
    fn retirement_follows_exact_endpoint_across_rename_and_reuse() {
        let mut reg = UnixSocketRegistry::new();
        assert!(reg.register(b"/tmp/original.sock".to_vec(), 10));
        assert!(reg.rename_path(b"/tmp/original.sock", b"/tmp/renamed.sock"));
        assert!(reg.register(b"/tmp/original.sock".to_vec(), 30));

        reg.retire_endpoint(10);
        assert!(reg.contains(b"/tmp/renamed.sock"));
        assert_eq!(reg.lookup(b"/tmp/renamed.sock"), None);
        assert_eq!(reg.lookup(b"/tmp/original.sock"), Some(30));
    }
}
