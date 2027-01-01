//! Kernel-side resolution of foreign-mount paths into (directory handle, one
//! path component) pairs.
//!
//! # The contract this module exists to enforce
//!
//! **The host resolves at most one path component, relative to a directory
//! handle it previously issued. It never receives a guest path, a mount prefix,
//! a `..`, or a symlink chain.**
//!
//! Before this module, a host was asked to reimplement a POSIX filesystem
//! namespace in its own language — mount-prefix routing, symlink resolution,
//! `..` handling, and permission semantics — and to keep that reimplementation
//! consistent with the kernel's. That was the single largest concept in the
//! host contract and every host had to implement it. The kernel had already
//! walked the path component by component before handing the whole spelling
//! back to the host, which then walked it again.
//!
//! What remains for a host is one operation, one directory handle it already
//! holds, and one path component — the shape of the POSIX `*at` family, which a
//! host author already knows.
//!
//! # Why the final component cannot be a handle
//!
//! `mkdir`, `unlink`, `rename`, `link`, and `symlink` name an entry that does
//! not yet exist or is about to stop existing; there is no handle for it.
//! `lstat`, `lchown`, and a `AT_SYMLINK_NOFOLLOW` `utimensat` name an entry the
//! host must *not* open, because opening a symlink follows it. No host API
//! escapes this — Node has `fs.mkdirSync(path)`, not `mkdirat(fd, name)`, and
//! even OPFS's `getDirectoryHandle(name, {create:true})` takes a name. POSIX
//! concedes the same point: the `*at` family exists precisely because the final
//! component is irreducible.
//!
//! So the honest target is not "no names" but **no name resolution**: one
//! component, never a path.
//!
//! # Reachability
//!
//! Every path operation runs `tmpfs::claims_path` then `rootfs::claims_path`
//! before it can reach the host, and `rootfs::owns_path` excludes only paths
//! under a registered foreign prefix. So this module is reached *only* for a
//! path under a foreign mount whose root handle the host published through
//! `kernel_rootfs_set_foreign_mount_roots`. A host that exposes no directory
//! capability — which is every browser host once `/` is overlay-owned — never
//! has any of these imports called.
//!
//! # Cost
//!
//! Resolving a foreign path walks its components with `host_openat` rather than
//! handing one string to a host that walks it itself. The host was already
//! re-walking the whole path on every call (longest-prefix mount routing, then
//! a backend that re-splits the string), so the work is not new; it moves into
//! Rust, where the walk is typed and shared by every host. Intermediate
//! directory handles are opened and closed around each operation; see
//! [`with_parent`] for the ownership rule.
//!
//! The kernel's pathname resolution looks up every component of a path in
//! turn. Its walk keeps the directory each step reached open ([`HostWalk`],
//! [`lstat_from`]), so each component costs one lookup in its parent rather
//! than a walk from the mount root, and a path d components deep costs O(d)
//! host calls rather than O(d^2).

extern crate alloc;

mod metadata;
mod versions;

pub use versions::content_version;

use alloc::vec::Vec;
use kandelo_shared::flags::{
    O_ACCMODE, O_CREAT, O_EXCL, O_NOFOLLOW, O_NONBLOCK, O_RDONLY, O_TRUNC, O_WRONLY,
};
use kandelo_shared::computer_request_wire::{CHANGED, REMOVED};
use kandelo_shared::mode::{S_IFDIR, S_IFIFO, S_IFLNK, S_IFMT, S_IFREG, S_IFSOCK};
use kandelo_shared::{Errno, WasmStat};

use crate::process::HostIO;
use crate::rootfs::HostMount;

/// `O_DIRECTORY | O_NOFOLLOW`, the flags every intermediate step of a walk uses.
///
/// `O_DIRECTORY` because a non-directory in the middle of a path is `ENOTDIR`.
/// `O_NOFOLLOW` because the kernel has already resolved every symlink in the
/// canonical path it hands us: if a component is *still* a symlink, the tree
/// changed underneath the walk, and `ELOOP` is the truthful answer rather than
/// a silently re-followed link the kernel never authorised.
pub const WALK_FLAGS: u32 = kandelo_shared::flags::O_DIRECTORY | kandelo_shared::flags::O_NOFOLLOW;

/// A directory handle held during a walk, plus whether this walk opened it.
///
/// A mount root is borrowed — it belongs to the host's mount table and outlives
/// every walk — so closing it would retire the mount. Every handle a walk opens
/// itself is owned and must be closed exactly once.
struct DirRef {
    handle: i64,
    owned: bool,
}

impl DirRef {
    fn borrowed(handle: i64) -> Self {
        DirRef {
            handle,
            owned: false,
        }
    }

    /// Release the handle if this walk opened it. Takes `host` explicitly
    /// rather than implementing `Drop`, because closing needs the host and a
    /// `&mut dyn HostIO` cannot be captured by a destructor.
    fn release(self, host: &mut dyn HostIO) {
        if self.owned {
            // A failed close leaves nothing the kernel can do and must not mask
            // the operation's own result.
            let _ = host.host_close(self.handle);
        }
    }
}

/// The mount that owns `path`, and the length of the mount's prefix. Two paths
/// are on one mount when their root handles agree.
fn mount_of(path: &[u8]) -> Result<(HostMount, usize), Errno> {
    // A foreign mount beneath an overlay-owned `/` wins on longest prefix.
    // Failing that, a host that serves `/` itself anchors every path at its
    // root handle — the whole path is then components below that root.
    match crate::rootfs::foreign_mount_root(path) {
        Some(found) => Ok(found),
        None => Ok((crate::rootfs::host_root().ok_or(Errno::ENOSYS)?, 0)),
    }
}

/// Fail with `EROFS` when `path` is on a read-only mount.
///
/// WHY here: the host's own directory can be writable, so nothing else stops
/// the change. Every change by path in this module asks first. A change through
/// a descriptor asks with the path of its description: a file can be renamed,
/// but not to another mount.
pub fn check_writable(path: &[u8]) -> Result<(), Errno> {
    if mount_of(path)?.0.read_only { Err(Errno::EROFS) } else { Ok(()) }
}

/// [`check_writable`] for a path that the kernel itself may serve.
pub fn is_read_only(path: &[u8]) -> bool {
    !crate::tmpfs::claims_path(path)
        && !crate::rootfs::claims_path(path)
        && check_writable(path) == Err(Errno::EROFS)
}

/// Split a canonical absolute path into the foreign mount that owns it and the
/// components below that mount's root.
///
/// Returns `Err(ENOSYS)` when the path is not under a foreign mount with a
/// published root handle. That is the truthful answer for the two ways it can
/// happen: the caller reached a host filesystem operation for a path no host
/// filesystem owns, or the host declared a mount but exposed no directory
/// capability for it. Neither is a reason to fall back to name resolution.
fn locate(path: &[u8]) -> Result<(i64, Vec<&[u8]>), Errno> {
    let (mount, prefix_len) = mount_of(path)?;
    let components = path[prefix_len..]
        .split(|&b| b == b'/')
        .filter(|c| !c.is_empty())
        .collect();
    Ok((mount.handle, components))
}

/// Run `f` against the directory holding `path`'s final component.
///
/// Walks from the owning mount's root through every component but the last,
/// opening each with [`WALK_FLAGS`], then calls `f(host, dir_handle, name)`.
/// Every handle the walk opened is closed before returning, on both the success
/// and the error path, so a failing operation cannot leak a host descriptor.
///
/// A path that *is* a mount root has no final component to name. It resolves to
/// `(root, ".")`, which is what POSIX `*at` calls mean by a directory naming
/// itself, and is what lets `stat` of a mount point answer from the mount
/// rather than from the directory that contains it.
fn with_parent<T>(
    host: &mut dyn HostIO,
    path: &[u8],
    f: impl FnOnce(&mut dyn HostIO, i64, &[u8]) -> Result<T, Errno>,
) -> Result<T, Errno> {
    let (root, components) = locate(path)?;
    let Some((last, parents)) = components.split_last() else {
        // The path is the mount root itself.
        return f(host, root, b".");
    };
    let mut dir = DirRef::borrowed(root);
    for component in parents {
        match host.host_open_step(dir.handle, component) {
            Ok(next) => {
                dir.release(host);
                dir = DirRef {
                    handle: next,
                    owned: true,
                };
            }
            Err(err) => {
                dir.release(host);
                return Err(err);
            }
        }
    }
    let result = f(host, dir.handle, last);
    dir.release(host);
    result
}

/// Run `f` against the directories holding two paths' final components.
///
/// `rename` and `link` are the only operations that name two entries. Both
/// change the mount, and both must present them to the host in one call: performing them as two steps
/// would lose the atomicity the host filesystem provides. Both walks are
/// unwound whatever the outcome.
fn with_parent2<T>(
    host: &mut dyn HostIO,
    old_path: &[u8],
    new_path: &[u8],
    f: impl FnOnce(&mut dyn HostIO, i64, &[u8], i64, &[u8]) -> Result<T, Errno>,
) -> Result<T, Errno> {
    // Two mounts are two file systems, even where the native system keeps both
    // directories on one disk and could link across them.
    if mount_of(old_path)?.0.handle != mount_of(new_path)?.0.handle {
        return Err(Errno::EXDEV);
    }
    check_writable(new_path)?;
    with_parent(host, old_path, |host, old_dir, old_name| {
        // `old_name` borrows the caller's path buffer, which outlives the inner
        // walk, so the two walks nest without copying either component.
        with_parent(host, new_path, |host, new_dir, new_name| {
            f(host, old_dir, old_name, new_dir, new_name)
        })
    })
}

// ---------------------------------------------------------------------------
// Path-shaped operations, handle-only underneath
//
// Each function keeps the path-shaped signature its callers in `syscalls.rs`
// already use, and performs the walk internally. The host sees only
// `(directory handle, one component)`.
// ---------------------------------------------------------------------------

/// `open(2)` on a foreign mount.
pub fn open(host: &mut dyn HostIO, path: &[u8], flags: u32, mode: u32) -> Result<i64, Errno> {
    open_or_create(host, path, flags, mode, flags & O_CREAT != 0).map(|(handle, _)| handle)
}

/// How often one open may find that the name appeared or went away between
/// its two attempts.
const OPEN_RACES: usize = 16;

/// `open(2)` on a foreign mount, and whether it created the file. `missing`
/// says whether the caller expects the name to be absent.
///
/// WHY: only `O_EXCL` tells which open made a file, and the new file's mode
/// and owner must not land on one somebody else just made. So a create is an
/// exclusive one, and an open of what exists never creates. The host does not
/// truncate by itself: the kernel owns the mode bits that go with a change of
/// contents. `O_APPEND` only tells the host to expect [`HostIO::host_append`];
/// `host_pwrite` still writes where it is told.
pub fn open_or_create(
    host: &mut dyn HostIO,
    path: &[u8],
    flags: u32,
    mode: u32,
    missing: bool,
) -> Result<(i64, bool), Errno> {
    let mut flags = flags;
    if check_writable(path).is_err_and(|error| error == Errno::EROFS) {
        let creates = flags & O_CREAT != 0;
        if creates && !missing && flags & O_EXCL != 0 {
            return Err(Errno::EEXIST);
        }
        if creates && missing || flags & O_ACCMODE != O_RDONLY || flags & O_TRUNC != 0 {
            return Err(Errno::EROFS);
        }
        // It was there when the caller looked. If it has gone, it is not made.
        flags &= !O_CREAT;
    }
    with_parent(host, path, |host, dir, name| open_in(host, dir, name, flags, mode, missing))
}

/// A pipe or socket of the host cannot be opened. The host's own open would
/// wait for whoever has the other end, in the thread that serves every
/// program. Look before the open: even one that does not wait would end the
/// wait of a program on the host at the other end.
pub fn refuse_special(host: &mut dyn HostIO, path: &[u8], stat: &WasmStat) -> Result<(), Errno> {
    let kind = match stat.st_mode & S_IFMT {
        S_IFIFO => "a named pipe",
        S_IFSOCK => "a socket",
        _ => return Ok(()),
    };
    crate::kmsg::klog(host, crate::kmsg::KlogSite::HostSpecialFileRefused, format_args!(
        "{} is {kind} of the host, which programs cannot open", path.escape_ascii()));
    Err(Errno::ENXIO)
}

fn open_in(
    host: &mut dyn HostIO,
    dir: i64,
    name: &[u8],
    flags: u32,
    mode: u32,
    missing: bool,
) -> Result<(i64, bool), Errno> {
    let existing = flags & !(O_CREAT | O_EXCL | O_TRUNC);
    let mut create = flags & O_CREAT != 0 && (missing || flags & O_EXCL != 0);
    let mut raced = Errno::ENOENT;
    for _ in 0..OPEN_RACES {
        let attempt = if create {
            host.host_openat(dir, name, existing | O_CREAT | O_EXCL, mode)
        } else {
            // A pipe may have taken the name after `refuse_special` looked, and
            // a device may wait for its line.
            host.host_openat(dir, name, existing | O_NONBLOCK, 0)
        };
        match attempt {
            Err(Errno::EEXIST) if create && flags & O_EXCL == 0 => {
                raced = Errno::EEXIST;
                create = false;
            }
            Err(Errno::ENOENT) if !create && flags & O_CREAT != 0 => {
                raced = Errno::ENOENT;
                create = true;
            }
            Err(error) => return Err(error),
            Ok(handle) => {
                if !create && flags & O_TRUNC != 0 {
                    if let Err(error) = truncate_opened(host, dir, name, handle, flags) {
                        let _ = host.host_close(handle);
                        return Err(error);
                    }
                }
                return Ok((handle, create));
            }
        }
    }
    Err(raced)
}

/// Empty the regular file just opened as `handle`. One opened for reading
/// needs a second handle that may write, for the same file.
fn truncate_opened(
    host: &mut dyn HostIO,
    dir: i64,
    name: &[u8],
    handle: i64,
    flags: u32,
) -> Result<(), Errno> {
    let stat = host.host_fstat(handle)?;
    if stat.st_mode & S_IFMT != S_IFREG {
        return Ok(());
    }
    if flags & O_ACCMODE != O_RDONLY {
        return ftruncate(host, handle, 0);
    }
    let writable = host.host_openat(dir, name, O_WRONLY | O_NOFOLLOW | O_NONBLOCK, 0)?;
    let result = host.host_fstat(writable).and_then(|other| {
        if (other.st_dev, other.st_ino) != (stat.st_dev, stat.st_ino) {
            return Err(Errno::EIO);
        }
        ftruncate(host, writable, 0)
    });
    let _ = host.host_close(writable);
    result
}

/// `open(2)` with `O_DIRECTORY`, for directory iteration.
///
/// There is no separate `opendir` import: a directory stream is an open handle
/// like any other, read with `host_readdir` and released with `host_close`.
/// Collapsing it removes a whole host-owned handle namespace — hosts used to
/// maintain a directory-cursor table disjoint from their file table, and the
/// kernel had to remember which close to call for which handle.
pub fn opendir(host: &mut dyn HostIO, path: &[u8]) -> Result<i64, Errno> {
    with_parent(host, path, |host, dir, name| {
        host.host_openat(
            dir,
            name,
            kandelo_shared::flags::O_DIRECTORY,
            0,
        )
    })
}

/// `stat(2)`: metadata with the final symlink followed.
pub fn stat(host: &mut dyn HostIO, path: &[u8]) -> Result<WasmStat, Errno> {
    with_parent(host, path, |host, dir, name| host.host_fstatat(dir, name, 0)).map(metadata::present)
}

/// `lstat(2)`: metadata without following the final symlink.
pub fn lstat(host: &mut dyn HostIO, path: &[u8]) -> Result<WasmStat, Errno> {
    with_parent(host, path, |host, dir, name| {
        host.host_fstatat(dir, name, kandelo_shared::flags::AT_SYMLINK_NOFOLLOW)
    })
    .map(metadata::present)
}

/// `fstat(2)` on a handle of a host file or directory.
pub fn fstat(host: &mut dyn HostIO, handle: i64) -> Result<WasmStat, Errno> {
    host.host_fstat(handle).map(|native| metadata::present_open(handle, native))
}

/// The host closed `handle`. Every close of a host handle reports it here.
pub fn closed(handle: i64) {
    metadata::closed(handle);
}

/// `fstat(2)` on the handle of a file just created for a guest with this mode
/// and owner.
pub fn fstat_created(
    host: &mut dyn HostIO,
    handle: i64,
    mode: u32,
    uid: u32,
    gid: u32,
) -> Result<WasmStat, Errno> {
    let native = host.host_fstat(handle)?;
    metadata::created(&native, mode, uid, gid);
    Ok(metadata::present_open(handle, native))
}

/// Where a path walk stands on a foreign mount after it looked up a
/// directory: the mount's root handle, and a host handle for that directory
/// (`opened`) or, until a step needs it, for the directory that holds it.
/// Opening it only when the walk goes on through it means a walk never opens
/// its final directory. Valid only within the walk that produced it, which
/// owns the handle through a [`HostWalk`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostCursor {
    mount_root: i64,
    dir: i64,
    opened: bool,
}

/// The directory handles one path walk opened, closed when it ends.
///
/// WHY: a walk that looks up each component with [`lstat`] reopens every
/// ancestor from the mount root, so a path d components below the root costs
/// O(d^2) host calls. Holding the directory each step reached lets the next
/// step look up one name in it instead. The handles are scoped to one walk,
/// as the [`with_parent`] handles are scoped to one operation, so the walk
/// sees the tree as a component-by-component walk would.
pub struct HostWalk {
    owned: Vec<i64>,
    open_directories: bool,
    /// The path the walk looks up next, and that path's last name followed
    /// by the names the walk will look up after it, joined by `/`
    /// ([`set_lookahead`](Self::set_lookahead)).
    lookahead_path: Vec<u8>,
    lookahead: Vec<u8>,
    lookahead_count: usize,
    /// What one [`HostIO::host_lstat_components`] call found for names the
    /// walk has not reached yet.
    prefetch: Option<Prefetch>,
    /// The host answered `ENOSYS`: look names up one call at a time.
    batch_unsupported: bool,
}

/// The most names one [`HostIO::host_lstat_components`] call looks up.
const LOOKAHEAD_NAMES: usize = 32;

/// Answers a [`HostIO::host_lstat_components`] call gave ahead of the walk.
///
/// WHY an entry is used only for its exact path on its own mount: the
/// kernel decides from its own state alone (mount table, tmpfs and rootfs
/// claims, devfs, procfs, FIFOs) which filesystem serves a path, and only a
/// lookup that reaches the host branch of the walk takes an entry. A name
/// something else serves leaves its entry unused and drops the rest, so a
/// prefetched answer is only ever the answer to the question the walk would
/// have asked the host next. A wasted entry cost the host one `lstat`.
struct Prefetch {
    mount_root: i64,
    entries: Vec<PrefetchEntry>,
    next: usize,
}

struct PrefetchEntry {
    path: Vec<u8>,
    result: Result<WasmStat, Errno>,
    cursor: Option<HostCursor>,
}

impl HostWalk {
    /// A walk that keeps the directories it reaches, so its cursors can
    /// serve the next step.
    pub fn new() -> Self {
        HostWalk {
            owned: Vec::new(),
            open_directories: true,
            lookahead_path: Vec::new(),
            lookahead: Vec::new(),
            lookahead_count: 0,
            prefetch: None,
            batch_unsupported: false,
        }
    }

    /// A single lookup: it keeps nothing and returns no cursor, so it needs
    /// no [`release`](Self::release).
    pub fn single() -> Self {
        HostWalk {
            owned: Vec::new(),
            open_directories: false,
            lookahead_path: Vec::new(),
            lookahead: Vec::new(),
            lookahead_count: 0,
            prefetch: None,
            batch_unsupported: true,
        }
    }

    /// Open `name` in `dir` as one intermediate step of a walk, with
    /// [`WALK_FLAGS`] as [`with_parent`] does, and keep the handle.
    fn open(&mut self, host: &mut dyn HostIO, dir: i64, name: &[u8]) -> Result<i64, Errno> {
        let opened = host.host_open_step(dir, name)?;
        self.owned.push(opened);
        Ok(opened)
    }

    /// Open every component of `parents` in turn, from `root`.
    fn open_path(&mut self, host: &mut dyn HostIO, root: i64, parents: &[&[u8]]) -> Result<i64, Errno> {
        let mut dir = root;
        for component in parents {
            dir = self.open(host, dir, component)?;
        }
        Ok(dir)
    }

    /// The directory `parents` names below `root`, reached from `parent`, the
    /// walk's cursor for it. Without a usable cursor, or if the tree changed
    /// under it, this walks from the mount root: that walk reports what the
    /// path now is.
    fn reach(
        &mut self,
        host: &mut dyn HostIO,
        root: i64,
        parents: &[&[u8]],
        parent: Option<HostCursor>,
    ) -> Result<i64, Errno> {
        let reached = match parent.filter(|parent| parent.mount_root == root) {
            Some(HostCursor { dir, opened: true, .. }) => Some(dir),
            Some(HostCursor { dir, opened: false, .. }) => {
                parents.last().and_then(|&name| self.open(host, dir, name).ok())
            }
            None => None,
        };
        match reached {
            Some(dir) => Ok(dir),
            None => self.open_path(host, root, parents),
        }
    }

    /// Close every handle this walk opened except those `keep` names.
    pub fn retain(&mut self, host: &mut dyn HostIO, keep: &[Option<HostCursor>]) {
        let prefetch = &self.prefetch;
        self.owned.retain(|&handle| {
            if keep.iter().flatten().any(|cursor| cursor.dir == handle) {
                return true;
            }
            // A prefetched answer the walk has not reached yet still holds
            // its directory.
            if prefetch.as_ref().is_some_and(|prefetch| {
                prefetch.entries[prefetch.next..]
                    .iter()
                    .any(|entry| entry.cursor.is_some_and(|cursor| cursor.dir == handle))
            }) {
                return true;
            }
            // A failed close leaves nothing the kernel can do.
            let _ = host.host_close(handle);
            false
        });
    }

    /// Close every handle this walk opened.
    pub fn release(mut self, host: &mut dyn HostIO) {
        self.prefetch = None;
        self.retain(host, &[]);
    }

    /// Whether the walk should tell this walk which names come next: it
    /// looks names up on a host and holds no prefetched answers.
    pub fn wants_lookahead(&self) -> bool {
        self.open_directories && !self.batch_unsupported && self.prefetch.is_none()
    }

    /// Tell the walk that its next lookup is `path`, whose last name is
    /// `name`. [`add_lookahead`](Self::add_lookahead) then names the lookups
    /// that follow it.
    pub fn set_lookahead(&mut self, path: &[u8], name: &[u8]) {
        self.lookahead_path.clear();
        self.lookahead_path.extend_from_slice(path);
        self.lookahead.clear();
        self.lookahead.extend_from_slice(name);
        self.lookahead_count = 1;
    }

    /// Add the next name the walk will look up, returning whether it wants
    /// more. Names stop at the first `.` or `..`, which a host never
    /// receives.
    pub fn add_lookahead(&mut self, name: &[u8]) -> bool {
        if self.lookahead_count == 0
            || self.lookahead_count == LOOKAHEAD_NAMES
            || matches!(name, b"" | b"." | b"..")
        {
            return false;
        }
        self.lookahead.push(b'/');
        self.lookahead.extend_from_slice(name);
        self.lookahead_count += 1;
        true
    }

    /// The prefetched answer for `path` on the mount `root`, if it is the
    /// next one. Any other lookup drops the rest: the walk has left the run
    /// of names it prefetched.
    fn take_prefetched(
        &mut self,
        root: i64,
        path: &[u8],
    ) -> Option<Result<(WasmStat, Option<HostCursor>), Errno>> {
        let prefetch = self.prefetch.as_mut()?;
        let answer = match prefetch.entries.get(prefetch.next) {
            Some(entry) if prefetch.mount_root == root && entry.path == path => {
                prefetch.next += 1;
                Some(entry.result.map(|stat| (stat, entry.cursor)))
            }
            _ => None,
        };
        if answer.is_none() || prefetch.next == prefetch.entries.len() {
            self.prefetch = None;
        }
        answer
    }

    /// Look up `path` and the lookahead names after it with one host call,
    /// keep the answers for the steps that follow, and return `path`'s.
    /// `None` leaves the lookup to the one-name-at-a-time walk: there is no
    /// lookahead for `path`, the host cannot batch, or the host stopped
    /// before `path` because an ancestor changed.
    fn prefetch_run(
        &mut self,
        host: &mut dyn HostIO,
        root: i64,
        path: &[u8],
        components: &[&[u8]],
        parent: Option<HostCursor>,
    ) -> Option<Result<(WasmStat, Option<HostCursor>), Errno>> {
        let count = core::mem::take(&mut self.lookahead_count);
        // One name is one lookup either way.
        if self.batch_unsupported || count < 2 || self.lookahead_path.as_slice() != path {
            return None;
        }
        self.lookahead_path.clear();
        let lookahead = core::mem::take(&mut self.lookahead);
        // Start from the directory the walk holds: `path`'s parent, its
        // grandparent (the host then looks the parent up again on the way),
        // or the mount root.
        let last = components.len() - 1;
        let (dir, first) = match parent.filter(|parent| parent.mount_root == root) {
            Some(HostCursor { dir, opened: true, .. }) => (dir, last),
            Some(HostCursor { dir, opened: false, .. }) if last > 0 => (dir, last - 1),
            _ => (root, 0),
        };
        let ancestors = last - first;
        if ancestors >= LOOKAHEAD_NAMES {
            return None;
        }
        let mut names = Vec::with_capacity(path.len() + lookahead.len());
        for name in &components[first..last] {
            names.extend_from_slice(name);
            names.push(b'/');
        }
        // Each entry's path, and the names the host is sent, end before the
        // first name this mount does not serve.
        let mut paths: Vec<Vec<u8>> = Vec::new();
        for name in lookahead.split(|&byte| byte == b'/') {
            let candidate = match paths.last() {
                None => path.to_vec(),
                Some(previous) => {
                    let mut candidate = previous.clone();
                    candidate.push(b'/');
                    candidate.extend_from_slice(name);
                    if !served_by_mount(&candidate, root) {
                        break;
                    }
                    candidate
                }
            };
            if ancestors + paths.len() == LOOKAHEAD_NAMES {
                break;
            }
            if !paths.is_empty() {
                names.push(b'/');
            }
            names.extend_from_slice(name);
            paths.push(candidate);
        }
        let mut stats = alloc::vec![zero_stat(); ancestors + paths.len()];
        let walked = match host.host_lstat_components(dir, &names, &mut stats) {
            Ok(walked) => walked,
            Err(Errno::ENOSYS) => {
                self.batch_unsupported = true;
                return None;
            }
            Err(_) => return None,
        };
        if let Some(anchor) = walked.anchor {
            self.owned.push(anchor);
        }
        let count = walked.count.min(stats.len());
        // The anchor holds the last name looked up, so it is that name's
        // cursor as a lookup one name at a time leaves it (`opened: false`)
        // and the cursor of the directory before it (`opened: true`).
        let cursor_at = |at: usize| {
            let anchor = walked.anchor?;
            let opened = if at + 1 == count {
                false
            } else if at + 2 == count {
                true
            } else {
                return None;
            };
            Some(HostCursor { mount_root: root, dir: anchor, opened })
        };
        let mut entries = Vec::with_capacity(paths.len() + 1);
        for (index, entry_path) in paths.into_iter().enumerate() {
            let at = ancestors + index;
            let result = if at < count {
                Ok(metadata::present(stats[at]))
            } else if at == count {
                match walked.stopped {
                    Some(error) => Err(error),
                    None => break,
                }
            } else {
                break;
            };
            let cursor = match &result {
                Ok(stat) if is_directory(stat) => cursor_at(at),
                _ => None,
            };
            entries.push(PrefetchEntry {
                path: entry_path,
                result,
                cursor,
            });
        }
        if entries.is_empty() {
            return None;
        }
        self.prefetch = Some(Prefetch {
            mount_root: root,
            entries,
            next: 0,
        });
        self.take_prefetched(root, path)
    }
}

fn is_directory(stat: &WasmStat) -> bool {
    stat.st_mode & S_IFMT == S_IFDIR
}

fn zero_stat() -> WasmStat {
    WasmStat {
        st_dev: 0,
        st_ino: 0,
        st_mode: 0,
        st_nlink: 0,
        st_uid: 0,
        st_gid: 0,
        st_size: 0,
        st_atime_sec: 0,
        st_atime_nsec: 0,
        st_mtime_sec: 0,
        st_mtime_nsec: 0,
        st_ctime_sec: 0,
        st_ctime_nsec: 0,
        _pad: 0,
        st_rdev: 0,
        st_blksize: 0,
        st_blocks: 0,
    }
}

/// Whether the walk would ask the host mount `root` about `path`: no
/// nearer foreign mount, tmpfs or rootfs claims it. A name this misjudges
/// costs one wasted host `lstat`, never a wrong answer (see [`Prefetch`]).
fn served_by_mount(path: &[u8], root: i64) -> bool {
    !crate::tmpfs::claims_path(path)
        && !crate::rootfs::claims_path(path)
        && locate(path).is_ok_and(|(owner, _)| owner == root)
}

/// `lstat(2)` for a walk that visits a path's ancestors first, returning
/// where the walk stands. With `parent`, the cursor the walk returned for
/// the parent of `path` on the same mount, this is one lookup in that
/// directory rather than a walk from the mount root. A cursor for another
/// mount is ignored, and a step without one walks from the mount root, as a
/// step after `..` must.
pub fn lstat_from(
    host: &mut dyn HostIO,
    path: &[u8],
    parent: Option<HostCursor>,
    walk: &mut HostWalk,
) -> Result<(WasmStat, Option<HostCursor>), Errno> {
    if !walk.open_directories {
        return lstat(host, path).map(|stat| (stat, None));
    }
    let (root, components) = locate(path)?;
    if let Some(answer) = walk.take_prefetched(root, path) {
        return answer;
    }
    if !components.is_empty() {
        if let Some(answer) = walk.prefetch_run(host, root, path, &components, parent) {
            return answer;
        }
    }
    let Some((&name, parents)) = components.split_last() else {
        // The path is the mount root itself, already open as its own cursor.
        let stat = metadata::present(host.host_fstatat(root, b".", kandelo_shared::flags::AT_SYMLINK_NOFOLLOW)?);
        let cursor = (stat.st_mode & S_IFMT == S_IFDIR).then_some(HostCursor {
            mount_root: root,
            dir: root,
            opened: true,
        });
        return Ok((stat, cursor));
    };
    let dir = walk.reach(host, root, parents, parent)?;
    let stat = metadata::present(host.host_fstatat(dir, name, kandelo_shared::flags::AT_SYMLINK_NOFOLLOW)?);
    let cursor = (stat.st_mode & S_IFMT == S_IFDIR).then_some(HostCursor {
        mount_root: root,
        dir,
        opened: false,
    });
    Ok((stat, cursor))
}

/// `mkdir(2)`, for a guest with this user and group.
pub fn mkdir(host: &mut dyn HostIO, path: &[u8], mode: u32, uid: u32, gid: u32) -> Result<(), Errno> {
    check_writable(path)?;
    with_parent(host, path, |host, dir, name| {
        host.host_mkdirat(dir, name, mode)?;
        let native = host.host_fstatat(dir, name, kandelo_shared::flags::AT_SYMLINK_NOFOLLOW)?;
        metadata::created(&native, mode, uid, gid);
        Ok(())
    })
}

/// Remove an entry, and with a file's last name what guests set on it.
fn remove(host: &mut dyn HostIO, dir: i64, name: &[u8], flags: u32) -> Result<(), Errno> {
    let entry = if metadata::is_empty() {
        None
    } else {
        host.host_fstatat(dir, name, kandelo_shared::flags::AT_SYMLINK_NOFOLLOW).ok()
    };
    host.host_unlinkat(dir, name, flags)?;
    if let Some(entry) = entry.filter(|entry| is_directory(entry) || entry.st_nlink <= 1) {
        metadata::forget_name(&entry);
    }
    Ok(())
}

/// `rmdir(2)`, which is `unlinkat` with `AT_REMOVEDIR` — the same host
/// operation `unlink` uses, distinguished by the flag POSIX defines for it.
pub fn rmdir(host: &mut dyn HostIO, path: &[u8]) -> Result<(), Errno> {
    check_writable(path)?;
    with_parent(host, path, |host, dir, name| {
        remove(host, dir, name, kandelo_shared::flags::AT_REMOVEDIR)
    })
}

/// `unlink(2)`.
pub fn unlink(host: &mut dyn HostIO, path: &[u8]) -> Result<(), Errno> {
    check_writable(path)?;
    with_parent(host, path, |host, dir, name| {
        remove(host, dir, name, 0)
    })?;
    crate::fs_changes::publish(REMOVED, path);
    Ok(())
}

/// `rename(2)`. Both entries are presented in one host call so the host
/// filesystem's atomicity is preserved.
pub fn rename(host: &mut dyn HostIO, old_path: &[u8], new_path: &[u8]) -> Result<(), Errno> {
    with_parent2(host, old_path, new_path, |host, od, on, nd, nn| {
        let nofollow = kandelo_shared::flags::AT_SYMLINK_NOFOLLOW;
        let replaced = if metadata::is_empty() { None } else { host.host_fstatat(nd, nn, nofollow).ok() };
        // Both names may already be the same file, which the rename keeps.
        let replaced = replaced.filter(|replaced| {
            host.host_fstatat(od, on, nofollow)
                .is_ok_and(|moved| (moved.st_dev, moved.st_ino) != (replaced.st_dev, replaced.st_ino))
        });
        host.host_renameat(od, on, nd, nn)?;
        if let Some(replaced) = replaced.filter(|entry| is_directory(entry) || entry.st_nlink <= 1) {
            metadata::forget_name(&replaced);
        }
        Ok(())
    })?;
    crate::fs_changes::publish(REMOVED, old_path);
    crate::fs_changes::publish(CHANGED, new_path);
    Ok(())
}

/// `link(2)`. `flags` is always 0 here: the kernel resolves the existing path
/// itself, so `AT_SYMLINK_FOLLOW` has already been applied or withheld by the
/// caller's own resolution.
pub fn link(host: &mut dyn HostIO, old_path: &[u8], new_path: &[u8]) -> Result<(), Errno> {
    with_parent2(host, old_path, new_path, |host, od, on, nd, nn| {
        host.host_linkat(od, on, nd, nn, 0)
    })
}

/// `symlink(2)`. The target is opaque data the host stores verbatim — it is
/// never resolved by the host — while the link path names an entry to create.
pub fn symlink(host: &mut dyn HostIO, target: &[u8], link_path: &[u8]) -> Result<(), Errno> {
    check_writable(link_path)?;
    with_parent(host, link_path, |host, dir, name| {
        host.host_symlinkat(target, dir, name)
    })
}

/// [`readlink`] of a symlink a walk stopped at. `parent` is the walk's cursor
/// for the directory that holds it.
pub fn readlink_from(
    host: &mut dyn HostIO,
    path: &[u8],
    parent: Option<HostCursor>,
    walk: &mut HostWalk,
    buf: &mut [u8],
) -> Result<usize, Errno> {
    let (root, components) = locate(path)?;
    let (&name, parents) = components.split_last().ok_or(Errno::EINVAL)?;
    let dir = walk.reach(host, root, parents, parent)?;
    host.host_readlinkat(dir, name, buf)
}

/// `readlink(2)`.
pub fn readlink(host: &mut dyn HostIO, path: &[u8], buf: &mut [u8]) -> Result<usize, Errno> {
    with_parent(host, path, |host, dir, name| {
        host.host_readlinkat(dir, name, buf)
    })
}

/// The time of a status change the host did not record, or a placeholder.
fn change_time(host: &mut dyn HostIO, recorded: bool) -> Result<(i64, u32), Errno> {
    if recorded {
        return Ok((0, 0));
    }
    let (sec, nsec) = host.host_clock_gettime(kandelo_shared::clock::CLOCK_REALTIME)?;
    Ok((sec, u32::try_from(nsec).map_err(|_| Errno::EINVAL)?))
}

/// `chmod(2)`.
///
/// This is `fchmodat`, not an open followed by `fchmod`. Opening a file in
/// order to change its mode is not equivalent: `open(O_RDONLY)` fails with
/// `EACCES` on a file the caller owns but cannot read — which `chmod` must
/// still permit — and blocks indefinitely on a FIFO with no writer. Both are
/// real POSIX behaviours that no shipped package need exercise for them to be
/// required.
pub fn chmod(host: &mut dyn HostIO, path: &[u8], mode: u32) -> Result<(), Errno> {
    check_writable(path)?;
    with_parent(host, path, |host, dir, name| {
        let recorded = host.host_fchmodat(dir, name, mode)?;
        let native = host.host_fstatat(dir, name, 0)?;
        let now = change_time(host, recorded)?;
        metadata::set_mode(&native, mode, recorded, now);
        Ok(())
    })
}

/// `fchmod(2)`.
pub fn fchmod(host: &mut dyn HostIO, handle: i64, mode: u32) -> Result<(), Errno> {
    let recorded = host.host_fchmod(handle, mode)?;
    let native = host.host_fstat(handle)?;
    let now = change_time(host, recorded)?;
    metadata::set_mode(&native, mode, recorded, now);
    Ok(())
}

/// `chown(2)`: follows a final symlink. `uid` and `gid` are the new owner.
pub fn chown(host: &mut dyn HostIO, path: &[u8], uid: u32, gid: u32) -> Result<(), Errno> {
    change_owner(host, path, uid, gid, 0)
}

/// `lchown(2)`: does not follow a final symlink.
pub fn lchown(host: &mut dyn HostIO, path: &[u8], uid: u32, gid: u32) -> Result<(), Errno> {
    change_owner(host, path, uid, gid, kandelo_shared::flags::AT_SYMLINK_NOFOLLOW)
}

fn change_owner(host: &mut dyn HostIO, path: &[u8], uid: u32, gid: u32, flags: u32) -> Result<(), Errno> {
    check_writable(path)?;
    with_parent(host, path, |host, dir, name| {
        let native = host.host_fstatat(dir, name, flags)?;
        // The host has nothing to change but the change time. A mode change
        // follows a symlink, so a symlink's own time is the kernel's.
        let (native, recorded) = if native.st_mode & S_IFMT == S_IFLNK {
            (native, false)
        } else {
            let mode = metadata::present(native).st_mode & 0o7777;
            let recorded = host.host_fchmodat(dir, name, mode)?;
            (host.host_fstatat(dir, name, flags)?, recorded)
        };
        let now = change_time(host, recorded)?;
        metadata::set_owner(&native, uid, gid, recorded, now);
        Ok(())
    })
}

/// `fchown(2)`.
pub fn fchown(host: &mut dyn HostIO, handle: i64, uid: u32, gid: u32) -> Result<(), Errno> {
    let mode = fstat(host, handle)?.st_mode & 0o7777;
    let recorded = host.host_fchmod(handle, mode)?;
    let native = host.host_fstat(handle)?;
    let now = change_time(host, recorded)?;
    metadata::set_owner(&native, uid, gid, recorded, now);
    Ok(())
}

/// Set both times of an entry. `flags` carries `AT_SYMLINK_NOFOLLOW` when
/// they belong to a symlink rather than to its target.
pub fn set_times(
    host: &mut dyn HostIO,
    path: &[u8],
    accessed: (i64, u32),
    modified: (i64, u32),
    flags: u32,
) -> Result<(), Errno> {
    check_writable(path)?;
    with_parent(host, path, |host, dir, name| {
        host.host_utimensat(
            dir, name, accessed.0, accessed.1.into(), modified.0, modified.1.into(), flags,
        )?;
        let native = host.host_fstatat(dir, name, flags)?;
        metadata::set_times(&native, accessed, modified);
        Ok(())
    })
}

/// `futimens(2)`. `path` is a name the file had when it was opened. It only
/// says which mount the file is on.
pub fn futimens(
    host: &mut dyn HostIO,
    handle: i64,
    path: &[u8],
    accessed: (i64, u32),
    modified: (i64, u32),
) -> Result<(), Errno> {
    check_writable(path)?;
    host.host_futimens(handle, accessed.0, accessed.1.into(), modified.0, modified.1.into())?;
    let native = host.host_fstat(handle)?;
    metadata::set_times(&native, accessed, modified);
    Ok(())
}

/// `ftruncate(2)`.
pub fn ftruncate(host: &mut dyn HostIO, handle: i64, length: i64) -> Result<(), Errno> {
    let before = fstat(host, handle)?;
    host.host_ftruncate(handle, length)?;
    if u64::try_from(length) != Ok(before.st_size) {
        metadata::content_changed(before.st_dev, before.st_ino);
        crate::kernel_file_mapping::host_file_truncated(before.st_dev, before.st_ino, length as u64);
    }
    Ok(())
}

/// A guest wrote `count` bytes to the open host file `file`.
pub fn wrote(file: Option<crate::lock::FileId>, count: usize) {
    if let (Some(crate::lock::FileId::Host { dev, ino }), 1..) = (file, count) {
        metadata::content_changed(dev, ino);
        crate::kernel_file_mapping::host_file_changed(dev, ino);
    }
}

/// What a guest stored to its mapping of the host file `(dev, ino)` reached
/// the file. The mapping knows its own stores, so its generation stays.
pub(crate) fn mapping_wrote(dev: u64, ino: u64) {
    metadata::content_changed(dev, ino);
}

/// Give a mounted directory the mode and owner its mount asks for.
pub fn set_root_attributes(
    host: &mut dyn HostIO,
    handle: i64,
    mode: u32,
    uid: u32,
    gid: u32,
) -> Result<(), Errno> {
    let native = host.host_fstat(handle)?;
    metadata::created(&native, mode, uid, gid);
    Ok(())
}

/// Open the directory holding `path`'s final component, for the queries whose
/// answer is a property of the *filesystem* rather than of the named file:
/// `statfs` and `pathconf`.
///
/// Those two used to take a path of their own, which meant a second full host
/// walk to learn something the containing directory already knows. Answering
/// them from the parent directory handle is both more truthful — it is the same
/// filesystem by construction — and side-effect free, where opening the named
/// file could block on a FIFO or disturb a device.
pub fn with_containing_dir<T>(
    host: &mut dyn HostIO,
    path: &[u8],
    f: impl FnOnce(&mut dyn HostIO, i64) -> Result<T, Errno>,
) -> Result<T, Errno> {
    let (root, components) = locate(path)?;
    // Every component including the last: the containing directory of `path`'s
    // *filesystem* question is the deepest directory on the way to it, and for a
    // path naming a directory that is the directory itself.
    let (last, parents) = match components.split_last() {
        Some(split) => split,
        None => return f(host, root),
    };
    let mut dir = DirRef::borrowed(root);
    for component in parents {
        match host.host_open_step(dir.handle, component) {
            Ok(next) => {
                dir.release(host);
                dir = DirRef {
                    handle: next,
                    owned: true,
                };
            }
            Err(err) => {
                // An intermediate component that is missing or not a directory
                // is a real failure of the path, not something to answer from a
                // shallower directory.
                dir.release(host);
                return Err(err);
            }
        }
    }
    // The final component may legitimately not be a directory — `statfs` of a
    // regular file is well-formed — so descend into it only if it is one, and
    // otherwise answer from its parent, which is on the same filesystem.
    if let Ok(next) = host.host_open_step(dir.handle, last) {
        dir.release(host);
        dir = DirRef {
            handle: next,
            owned: true,
        };
    }
    let result = f(host, dir.handle);
    dir.release(host);
    result
}

#[cfg(test)]
mod tests;
