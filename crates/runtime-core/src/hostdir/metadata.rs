//! What guests have set on the files of host directories: mode, owner and
//! times, and the device numbers guests see.
//!
//! A host reports its own facts about a file. A guest `chmod` or `chown` does
//! not reach the host's file, whose mode and owner belong to whoever started
//! the computer, so the kernel keeps what the guest set and lays it over what
//! the host reports. Files are identified by what the host reports for them,
//! so every name and every open handle of one file agrees.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::cell::RefCell;

use wasm_posix_shared::WasmStat;
use wasm_posix_shared::mode::{S_IFMT, S_IFREG, S_ISGID, S_ISUID};

const PERMISSION_BITS: u32 = 0o7777;
const SET_ID_BITS: u32 = S_ISUID | S_ISGID;

/// Device numbers of host file systems, in the order guests first see them.
/// The kernel's own file systems use other ranges.
const HOST_DEV_BASE: u64 = 0x7500_0000;

type Time = (i64, u32);
type FileKey = (u64, u64);

/// Times a guest set. The host's file system cannot always store them
/// exactly, so the kernel keeps them until the host's own times show that the
/// file was used or changed since.
struct SetTimes {
    accessed: Option<Time>,
    modified: Option<Time>,
    native_accessed: Time,
    native_modified: Time,
    native_changed: Time,
}

#[derive(Default)]
struct Entry {
    mode: Option<u32>,
    owner: Option<(u32, u32)>,
    times: Option<SetTimes>,
    /// When the guest changed the file's status, if the host's file system
    /// did not record that itself.
    changed: Option<Time>,
}

struct Metadata {
    files: BTreeMap<FileKey, Entry>,
    devices: Vec<u64>,
}

impl Metadata {
    const fn new() -> Self {
        Metadata { files: BTreeMap::new(), devices: Vec::new() }
    }

    fn device(&mut self, native: u64) -> u64 {
        let index = self.devices.iter().position(|&known| known == native).unwrap_or_else(|| {
            self.devices.push(native);
            self.devices.len() - 1
        });
        HOST_DEV_BASE + index as u64
    }

    /// The host's facts as a guest sees them.
    fn present(&mut self, mut stat: WasmStat) -> WasmStat {
        stat.st_dev = self.device(stat.st_dev);
        let is_file = stat.st_mode & S_IFMT == S_IFREG;
        if is_file && stat.st_mode & SET_ID_BITS != 0 {
            // A write must be able to clear bits the host's own file has.
            let entry = self.files.entry(key(&stat)).or_default();
            entry.mode.get_or_insert(stat.st_mode & PERMISSION_BITS);
        }
        let Some(entry) = self.files.get_mut(&key(&stat)) else {
            return stat;
        };
        if let Some(mode) = entry.mode {
            stat.st_mode = (stat.st_mode & !PERMISSION_BITS) | mode;
        }
        if let Some((uid, gid)) = entry.owner {
            stat.st_uid = uid;
            stat.st_gid = gid;
        }
        if let Some(times) = &mut entry.times {
            if times.native_changed != changed(&stat) {
                entry.times = None;
            } else {
                if times.native_accessed != accessed(&stat) {
                    times.accessed = None;
                }
                if times.native_modified != modified(&stat) {
                    times.modified = None;
                }
                if let Some(time) = times.accessed {
                    (stat.st_atime_sec, stat.st_atime_nsec) = time;
                }
                if let Some(time) = times.modified {
                    (stat.st_mtime_sec, stat.st_mtime_nsec) = time;
                }
            }
        }
        if let Some(time) = entry.changed.filter(|&time| time > changed(&stat)) {
            (stat.st_ctime_sec, stat.st_ctime_nsec) = time;
        }
        stat
    }

    /// The entry of the file `native` describes, for a status change.
    /// `recorded` says whether the host's file system gave the file a new
    /// change time for it, which `native` then has; `now` is used otherwise.
    fn change(&mut self, native: &WasmStat, recorded: bool, now: Time) -> &mut Entry {
        let dev = self.device(native.st_dev);
        let entry = self.files.entry((dev, native.st_ino)).or_default();
        if recorded {
            // The change time moved for this change, not because somebody else
            // used the file, so times a guest set still hold.
            if let Some(times) = &mut entry.times {
                times.native_changed = changed(native);
            }
        } else {
            entry.changed = Some(now);
        }
        entry
    }
}

fn key(guest: &WasmStat) -> FileKey {
    (guest.st_dev, guest.st_ino)
}
fn accessed(stat: &WasmStat) -> Time {
    (stat.st_atime_sec, stat.st_atime_nsec)
}
fn modified(stat: &WasmStat) -> Time {
    (stat.st_mtime_sec, stat.st_mtime_nsec)
}
fn changed(stat: &WasmStat) -> Time {
    (stat.st_ctime_sec, stat.st_ctime_nsec)
}

// SAFETY: only a kernel entry that reached the host gets here, and those run
// one at a time in the kernel's own Worker.
#[cfg(not(test))]
struct Global(RefCell<Metadata>);
#[cfg(not(test))]
unsafe impl Sync for Global {}
#[cfg(not(test))]
static METADATA: Global = Global(RefCell::new(Metadata::new()));
#[cfg(test)]
std::thread_local! {
    static METADATA: RefCell<Metadata> = const { RefCell::new(Metadata::new()) };
}

fn with<R>(operation: impl FnOnce(&mut Metadata) -> R) -> R {
    #[cfg(test)]
    {
        METADATA.with(|metadata| operation(&mut metadata.borrow_mut()))
    }
    #[cfg(not(test))]
    {
        operation(&mut METADATA.0.borrow_mut())
    }
}

/// The host's facts about a file as a guest sees them.
pub(super) fn present(native: WasmStat) -> WasmStat {
    with(|metadata| metadata.present(native))
}

/// A guest made the file `native` describes. Its change time is when the
/// host made it.
pub(super) fn created(native: &WasmStat, mode: u32, uid: u32, gid: u32) {
    with(|metadata| {
        let dev = metadata.device(native.st_dev);
        metadata.files.insert(
            (dev, native.st_ino),
            Entry {
                mode: Some(mode & PERMISSION_BITS),
                owner: Some((uid, gid)),
                ..Entry::default()
            },
        );
    });
}

pub(super) fn set_mode(native: &WasmStat, mode: u32, recorded: bool, now: Time) {
    with(|metadata| metadata.change(native, recorded, now).mode = Some(mode & PERMISSION_BITS));
}

/// Set the owner, which clears the set-ID bits of a regular file.
pub(super) fn set_owner(native: &WasmStat, uid: u32, gid: u32, recorded: bool, now: Time) {
    with(|metadata| {
        let entry = metadata.change(native, recorded, now);
        entry.owner = Some((uid, gid));
        let mode = entry.mode.unwrap_or(native.st_mode & PERMISSION_BITS);
        if native.st_mode & S_IFMT == S_IFREG && mode & SET_ID_BITS != 0 {
            entry.mode = Some(mode & !SET_ID_BITS);
        }
    });
}

/// Keep the times a guest set. `native` is what the host reports once it
/// stored them as well as it can.
pub(super) fn set_times(native: &WasmStat, access: Time, modification: Time) {
    with(|metadata| {
        metadata.change(native, true, (0, 0)).times = Some(SetTimes {
            accessed: Some(access),
            modified: Some(modification),
            native_accessed: accessed(native),
            native_modified: modified(native),
            native_changed: changed(native),
        });
    });
}

/// A guest changed the contents of the file `(dev, ino)`, numbered as guests
/// see it. That clears the set-ID bits. POSIX lets a system clear both for
/// any regular file, and Kandelo has no other meaning for `S_ISGID` on a file
/// nobody may execute.
pub(super) fn content_changed(dev: u64, ino: u64) {
    with(|metadata| {
        if let Some(mode) = metadata.files.get_mut(&(dev, ino)).and_then(|entry| entry.mode.as_mut()) {
            *mode &= !SET_ID_BITS;
        }
    });
}

/// The last name of the file `native` describes is gone.
pub(super) fn forget(native: &WasmStat) {
    with(|metadata| {
        let dev = metadata.device(native.st_dev);
        metadata.files.remove(&(dev, native.st_ino));
    });
}

/// Whether a guest set anything on any host file.
pub(super) fn is_empty() -> bool {
    with(|metadata| metadata.files.is_empty())
}

#[cfg(test)]
mod tests;
