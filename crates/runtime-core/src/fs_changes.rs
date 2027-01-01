//! Changes of files, for whoever watches a directory
//! (`computer_request_wire::KIND_WATCH`).
//!
//! These are hints to look again, not a record of what happened. If there are
//! too many to keep, the watched directory itself has changed.
use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;
#[cfg(not(test))]
use core::cell::UnsafeCell;

use wasm_posix_shared::device_notice_wire::KIND_COMPUTER_REQUEST;
use wasm_posix_shared::computer_request_wire::{CHANGED, REMOVED};
use wasm_posix_shared::platform_limits::PATH_MAX_BYTES;
use wasm_posix_shared::{Errno, WasmStat};

const MAX_WATCHES: usize = 16;
const MAX_EVENTS: usize = 256;

/// One request to watch.
struct Watch {
    prefix: Vec<u8>,
    events: VecDeque<(u8, Vec<u8>)>,
    /// Whoever asked has had every change, and waits for a notice.
    waits: bool,
}

/// By the numbers of the requests.
type Watches = BTreeMap<u32, Watch>;

#[cfg(not(test))]
struct Shared(UnsafeCell<Watches>);
// SAFETY: the kernel is entered by one caller at a time.
#[cfg(not(test))]
unsafe impl Sync for Shared {}
#[cfg(not(test))]
static WATCHES: Shared = Shared(UnsafeCell::new(BTreeMap::new()));

// Native unit tests run in parallel, and each has files of its own.
#[cfg(test)]
std::thread_local! {
    static TEST_WATCHES: core::cell::RefCell<Watches> = const { core::cell::RefCell::new(BTreeMap::new()) };
}

fn with<R>(f: impl FnOnce(&mut Watches) -> R) -> R {
    #[cfg(test)]
    return TEST_WATCHES.with(|watches| f(&mut watches.borrow_mut()));
    // SAFETY: see `Shared`. No `f` here leaves this module.
    #[cfg(not(test))]
    f(unsafe { &mut *WATCHES.0.get() })
}

fn within(prefix: &[u8], path: &[u8]) -> bool {
    path == prefix
        || (path.starts_with(prefix) && (prefix == b"/" || path.get(prefix.len()) == Some(&b'/')))
}

impl Watch {
    fn new(prefix: &[u8]) -> Result<Self, Errno> {
        let canonical = prefix == b"/"
            || (prefix.first() == Some(&b'/')
                && !prefix.contains(&0)
                && prefix[1..].split(|byte| *byte == b'/').all(|name| !matches!(name, b"" | b"." | b"..")));
        if !canonical || prefix.len() > PATH_MAX_BYTES {
            return Err(Errno::EINVAL);
        }
        Ok(Self { prefix: prefix.to_vec(), events: VecDeque::new(), waits: false })
    }

    fn add(&mut self, kind: u8, path: &[u8]) {
        if let Some(event) = self.events.iter_mut().find(|(_, known)| known == path) {
            event.0 = kind;
        } else if self.events.len() == MAX_EVENTS {
            self.look_again();
        } else {
            self.events.push_back((kind, path.to_vec()));
        }
    }

    /// Anything under the prefix may have changed.
    fn look_again(&mut self) {
        self.events.clear();
        self.events.push_back((CHANGED, self.prefix.clone()));
    }

    fn take(&mut self, out: &mut [u8]) -> Result<usize, Errno> {
        let mut used = 0;
        while let Some((kind, path)) = self.events.front() {
            let end = used + 5 + path.len();
            let Some(record) = out.get_mut(used..end) else {
                if used == 0 {
                    return Err(Errno::EOVERFLOW);
                }
                break;
            };
            record[0] = *kind;
            record[1..5].copy_from_slice(&(path.len() as u32).to_le_bytes());
            record[5..].copy_from_slice(path);
            used = end;
            self.events.pop_front();
        }
        Ok(used)
    }
}

/// Keep the changes of `prefix` and what is under it for request `id`.
pub fn watch(id: u32, prefix: &[u8]) -> Result<(), Errno> {
    let new = Watch::new(prefix)?;
    with(|watches| {
        if watches.len() == MAX_WATCHES {
            return Err(Errno::ENOSPC);
        }
        watches.insert(id, new);
        Ok(())
    })
}

/// Take the changes that request `id` does not know yet, as many as `out` has
/// room for. A notice follows `EAGAIN` when there is one.
pub fn take(id: u32, out: &mut [u8]) -> Result<usize, Errno> {
    with(|watches| {
        let watch = watches.get_mut(&id).ok_or(Errno::ESRCH)?;
        let count = watch.take(out)?;
        watch.waits = count == 0;
        if watch.waits { Err(Errno::EAGAIN) } else { Ok(count) }
    })
}

pub fn end(id: u32) {
    with(|watches| watches.remove(&id));
}

fn nobody_watches() -> bool {
    with(|watches| watches.is_empty())
}

/// Tell each watch that `concerns` picks.
fn tell(concerns: impl Fn(&Watch) -> bool, add: impl Fn(&mut Watch)) {
    with(|watches| {
        for (id, watch) in watches.iter_mut().filter(|(_, watch)| concerns(watch)) {
            add(watch);
            if core::mem::take(&mut watch.waits) {
                crate::device_notice::push_once(KIND_COMPUTER_REQUEST, *id);
            }
        }
    });
}

/// `path` is new or has changed ([`CHANGED`]), or is gone ([`REMOVED`]).
pub fn publish(kind: u8, path: &[u8]) {
    debug_assert!(matches!(kind, CHANGED | REMOVED));
    tell(|watch| within(&watch.prefix, path), |watch| watch.add(kind, path));
}

/// An OFD keeps the name used to open it, while its inode can be renamed or
/// replaced at that name. Never turn a stale name into a precise close hint.
pub fn publish_close(path: &[u8], handle: i64) {
    if nobody_watches() {
        return;
    }
    // WHY: perform metadata work only for active subscriptions. An old name
    // outside the watched directories can now name an inode moved into one;
    // checking only the old prefix would lose that final write.
    let still_names_inode = if crate::rootfs::is_rootfs_file_handle(handle) {
        close_name_status(crate::rootfs::fstat(handle), || crate::rootfs::lstat(path))
    } else if crate::tmpfs::is_tmpfs_file_handle(handle) {
        close_name_status(crate::tmpfs::fstat(handle), || crate::tmpfs::lstat(path))
    } else {
        Some(true)
    };
    match still_names_inode {
        Some(true) => publish(CHANGED, path),
        Some(false) => tell(|_| true, Watch::look_again),
        // Writes to a now-unlinked inode change no directory entry. Its earlier
        // unlink already notified consumers; do not refresh unrelated tool dirs.
        None => {}
    }
}

fn close_name_status(
    open: Result<WasmStat, Errno>,
    named: impl FnOnce() -> Result<WasmStat, Errno>,
) -> Option<bool> {
    match open {
        Ok(open) if open.st_nlink == 0 => None,
        Ok(open) => Some(named().is_ok_and(|named| open.st_dev == named.st_dev && open.st_ino == named.st_ino)),
        Err(_) => Some(false),
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    fn file_stat(ino: u64, nlink: u32) -> WasmStat {
        WasmStat {
            st_dev: 2, st_ino: ino, st_mode: 0, st_nlink: nlink,
            st_uid: 0, st_gid: 0, st_size: 0, st_atime_sec: 0,
            st_atime_nsec: 0, st_mtime_sec: 0, st_mtime_nsec: 0,
            st_ctime_sec: 0, st_ctime_nsec: 0, _pad: 0, st_rdev: 0,
            st_blksize: 0,
            st_blocks: 0,
        }
    }
    fn taken(id: u32, room: usize) -> Result<Vec<(u8, Vec<u8>)>, Errno> {
        let mut out = alloc::vec![0; room];
        let count = take(id, &mut out)?;
        let mut left = &out[..count];
        let mut events = Vec::new();
        while !left.is_empty() {
            let length = u32::from_le_bytes(left[1..5].try_into().unwrap()) as usize;
            events.push((left[0], left[5..5 + length].to_vec()));
            left = &left[5 + length..];
        }
        Ok(events)
    }

    fn notices() -> Vec<u32> {
        crate::device_notice::take(usize::MAX).iter().map(|notice| notice.id).collect()
    }

    #[test]
    fn a_watch_hears_once_of_each_path_under_its_prefix() {
        watch(1, b"/etc/mcp").unwrap();
        watch(2, b"/").unwrap();
        publish(CHANGED, b"/etc/mcp-old/a");
        publish(CHANGED, b"/etc/mcp/a");
        publish(REMOVED, b"/etc/mcp/a");
        assert_eq!(taken(1, 64).unwrap(), [(REMOVED, b"/etc/mcp/a".to_vec())]);
        assert_eq!(taken(1, 64), Err(Errno::EAGAIN));
        assert_eq!(taken(2, 64).unwrap().len(), 2, "each has its own");
        end(1);
        assert_eq!(taken(1, 64), Err(Errno::ESRCH));
        end(2);
        assert!(nobody_watches());
    }

    #[test]
    fn a_notice_follows_only_when_somebody_waits() {
        watch(1, b"/etc").unwrap();
        publish(CHANGED, b"/etc/a");
        assert_eq!(notices(), [0; 0], "it has not asked yet");
        publish(CHANGED, b"/etc/b");
        assert_eq!(taken(1, 11).unwrap().len(), 1, "there is room for one");
        assert_eq!(taken(1, 11).unwrap().len(), 1);
        assert_eq!(taken(1, 11), Err(Errno::EAGAIN));
        publish(CHANGED, b"/elsewhere");
        assert_eq!(notices(), [0; 0]);
        publish(CHANGED, b"/etc/c");
        publish(CHANGED, b"/etc/d");
        assert_eq!(notices(), [1]);
        assert_eq!(taken(1, 5), Err(Errno::EOVERFLOW));
        assert_eq!(taken(1, 64).unwrap().len(), 2, "nothing is lost for lack of room");
        end(1);
    }

    #[test]
    fn too_many_changes_become_one_of_the_prefix() {
        watch(1, b"/etc/mcp").unwrap();
        watch(2, b"/home").unwrap();
        publish(CHANGED, b"/home/a");
        for i in 0..=MAX_EVENTS {
            publish(REMOVED, alloc::format!("/etc/mcp/{i}").as_bytes());
        }
        assert_eq!(taken(1, 64).unwrap(), [(CHANGED, b"/etc/mcp".to_vec())]);
        assert_eq!(taken(2, 64).unwrap(), [(CHANGED, b"/home/a".to_vec())], "of no other watch");
        end(1);
        end(2);
    }

    #[test]
    fn a_prefix_has_one_spelling_and_watches_are_bounded() {
        for path in [b"".as_slice(), b"relative", b"/etc/../mcp", b"/etc/mcp/", b"/etc//mcp", b"//", b"/a\0b"] {
            assert_eq!(watch(0, path), Err(Errno::EINVAL));
        }
        assert_eq!(watch(0, &[b"/".as_slice(), &[b'a'; PATH_MAX_BYTES]].concat()), Err(Errno::EINVAL));
        for id in 0..MAX_WATCHES as u32 {
            watch(id, b"/same").unwrap();
        }
        assert_eq!(watch(99, b"/extra"), Err(Errno::ENOSPC));
        for id in 0..MAX_WATCHES as u32 {
            end(id);
        }
    }
    #[test]
    fn closing_an_unlinked_inode_never_looks_up_its_old_name() {
        let open = file_stat(7, 0);
        assert_eq!(close_name_status(Ok(open), || panic!("unnamed inode has no path to inspect")), None);
    }
    #[test]
    fn an_existing_name_must_still_refer_to_the_same_inode() {
        let open = file_stat(7, 1);
        let named = file_stat(8, 1);
        assert_eq!(close_name_status(Ok(open), || Ok(named)), Some(false));
    }
}
