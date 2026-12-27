//! Versions of the contents of host files.
//!
//! The kernel sees every change to a file it stores itself. Other programs of
//! the machine it runs on can change a host file, so the kernel tells its
//! contents apart as `make` and Git do: by the file's identity, size and
//! times. The change time decides, because no program can set it.
//!
//! WHY: a compiled program or library is kept per file version. Without one,
//! every launch of a program from a host directory compiled it, and every
//! library it uses, again.

use alloc::collections::BTreeMap;
use core::cell::RefCell;
use core::num::NonZeroU64;

use wasm_posix_shared::WasmStat;
use wasm_posix_shared::clock::CLOCK_REALTIME;
use wasm_posix_shared::mode::{S_IFMT, S_IFREG};

use crate::process::HostIO;

/// File systems store times with steps of up to two seconds. A file that
/// changed longer ago than that gets a new change time from its next change;
/// a file that changed later has no version yet.
const SETTLED_SECONDS: i64 = 2;

/// Forgetting a version costs another compilation, nothing more.
const REMEMBERED: usize = 4096;

type Time = (i64, u32);

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Contents {
    file: (u64, u64),
    size: u64,
    modified: Time,
    changed: Time,
}

type Versions = BTreeMap<Contents, NonZeroU64>;

// SAFETY: only a kernel entry that reached the host gets here, and those run
// one at a time in the kernel's own Worker.
#[cfg(not(test))]
struct Global(RefCell<Versions>);
#[cfg(not(test))]
unsafe impl Sync for Global {}
#[cfg(not(test))]
static VERSIONS: Global = Global(RefCell::new(BTreeMap::new()));
#[cfg(test)]
std::thread_local! {
    static VERSIONS: RefCell<Versions> = const { RefCell::new(BTreeMap::new()) };
}

fn with<R>(operation: impl FnOnce(&mut Versions) -> R) -> R {
    #[cfg(test)]
    {
        VERSIONS.with(|versions| operation(&mut versions.borrow_mut()))
    }
    #[cfg(not(test))]
    {
        operation(&mut VERSIONS.0.borrow_mut())
    }
}

/// The version of the contents of the regular file that `stat` describes, as
/// a guest sees it. None for a file that has just changed.
pub fn content_version(host: &mut dyn HostIO, stat: &WasmStat) -> Option<NonZeroU64> {
    if stat.st_mode & S_IFMT != S_IFREG || stat.st_ino == 0 {
        return None;
    }
    let now = host.host_clock_gettime(CLOCK_REALTIME).ok()?.0;
    if stat.st_ctime_sec.checked_add(SETTLED_SECONDS)? >= now {
        return None;
    }
    let contents = Contents {
        file: (stat.st_dev, stat.st_ino),
        size: stat.st_size,
        modified: (stat.st_mtime_sec, stat.st_mtime_nsec),
        changed: (stat.st_ctime_sec, stat.st_ctime_nsec),
    };
    with(|versions| {
        if let Some(&version) = versions.get(&contents) {
            return Some(version);
        }
        let version = crate::exec_target::allocate_exec_content_id()?;
        if versions.len() >= REMEMBERED {
            versions.clear();
        }
        versions.insert(contents, version);
        Some(version)
    })
}

#[cfg(test)]
mod tests;
