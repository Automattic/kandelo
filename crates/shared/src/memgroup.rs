//! `kandelo.memgroup.v1`: a guest's interface to kernel-owned memory groups.
//!
//! `__kandelo_memgroup_v1(arg, size, op)` carries one `repr(C)` record per
//! op, staged by the kernel through the request's InOut descriptor. `size`
//! must equal the op's record size. A non-negative return is the op's
//! result; an error is a negative errno and does not set the caller's
//! `errno`.
//!
//! Sizes are bytes. The engine's allocation unit never appears here: the
//! kernel rounds a requested budget up to its granule and reports the size
//! it reserved.
//!
//! The C header `<kandelo/memgroup.h>` is generated from this module by
//! `cargo xtask program-extensions`.

/// Create a group. Returns a group descriptor carrying every right.
pub const MEMGROUP_OP_CREATE: i32 = 1;
/// Open an existing group by name or id. Returns a group descriptor
/// carrying the granted rights.
pub const MEMGROUP_OP_OPEN: i32 = 2;
/// Set or clear the caller's exec memory group.
pub const MEMGROUP_OP_SET_EXEC: i32 = 3;
/// Read a group's attributes and counts.
pub const MEMGROUP_OP_STAT: i32 = 4;
/// Seal a group and send `SIGKILL` to every member.
pub const MEMGROUP_OP_KILL: i32 = 5;

/// Longest group name, in bytes, not counting the terminating NUL.
pub const MEMGROUP_NAME_MAX: usize = 31;
/// Size of a name field: `MEMGROUP_NAME_MAX` bytes and a NUL.
pub const MEMGROUP_NAME_BYTES: usize = 32;

/// Group attribute: the machine's GPU device serves this group. At most
/// one live group holds it.
pub const MEMGROUP_GPU: u32 = 1 << 0;
/// Group attribute: `fork` shares each private page between parent and
/// child until one of them writes it, instead of copying every private
/// page. Without it a grouped `fork` copies, as an ordinary one does.
/// Programs cannot tell the two apart except by memory use, and by when an
/// exhausted group refuses memory: at `fork` without the attribute, or at
/// the first write to a shared page with it.
pub const MEMGROUP_COPY_ON_WRITE: u32 = 1 << 1;
/// Every group attribute bit v1 defines; any other bit is `EINVAL`.
pub const MEMGROUP_FLAGS: u32 = MEMGROUP_GPU | MEMGROUP_COPY_ON_WRITE;

/// Descriptor flag: set `FD_CLOEXEC` on the returned descriptor.
pub const MEMGROUP_CLOEXEC: u32 = 1 << 0;
/// Every descriptor flag bit v1 defines; any other bit is `EINVAL`.
pub const MEMGROUP_FD_FLAGS: u32 = MEMGROUP_CLOEXEC;

/// `MemgroupCreate::options`: if a live group already has the requested
/// name, open it instead of failing with `EEXIST`, as `open(O_CREAT)` does
/// without `O_EXCL`. The descriptor then carries the rights the group's mode
/// grants the caller, which must include the join right. The existing
/// group's attributes are not compared and do not change. It needs a name.
///
/// Several launchers can each be the first to need a shared group (a
/// compositor, or the first program started from a dock). This makes
/// "create it unless it is there" one kernel decision instead of a race
/// between an `OPEN` and a `CREATE`.
pub const MEMGROUP_JOIN_EXISTING: u32 = 1 << 0;
/// Every create option bit v1 defines; any other bit is `EINVAL`.
pub const MEMGROUP_CREATE_OPTIONS: u32 = MEMGROUP_JOIN_EXISTING;

/// Right to start a program in the group (`SET_EXEC`). The mode's `x` bit.
pub const MEMGROUP_RIGHT_JOIN: u32 = 1;
/// Right to stop the group (`KILL`). The mode's `w` bit.
pub const MEMGROUP_RIGHT_ADMIN: u32 = 2;
/// Right to list members and `STAT` through a descriptor. The mode's `r`
/// bit.
pub const MEMGROUP_RIGHT_READ: u32 = 4;
/// Every right v1 defines.
pub const MEMGROUP_RIGHTS: u32 =
    MEMGROUP_RIGHT_JOIN | MEMGROUP_RIGHT_ADMIN | MEMGROUP_RIGHT_READ;

/// `MemgroupStat::state`: accepting new members.
pub const MEMGROUP_STATE_OPEN: u32 = 0;
/// `MemgroupStat::state`: refusing new members; current ones still run.
pub const MEMGROUP_STATE_SEALED: u32 = 1;
/// `MemgroupStat::state`: no members remain, but shared objects still hold
/// its memory.
pub const MEMGROUP_STATE_DRAINING: u32 = 2;

/// `MemgroupSetExec::fd` and `MemgroupStat::fd`: no descriptor. For
/// `SET_EXEC` it clears the exec memory group; for `STAT` it names the
/// group of the caller's own image.
pub const MEMGROUP_NO_FD: i32 = -1;

/// The budget `kandelo-memgroup` requests when its caller names none. The
/// kernel never applies it itself.
pub const MEMGROUP_DEFAULT_MEMORY_BYTES: u64 = 64 * 1024 * 1024;

/// `MEMGROUP_OP_CREATE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct MemgroupCreate {
    /// Memory budget in bytes; rounded up to the kernel's granule. Zero is
    /// `EINVAL`: a caller with no preference passes
    /// `MEMGROUP_DEFAULT_MEMORY_BYTES`.
    pub memory_bytes: u64,
    /// Most member processes at once. Zero means no quota of its own.
    pub maximum_processes: u32,
    /// Most member tasks at once (every thread, and pending or retiring
    /// executions). Zero means no quota of its own.
    pub maximum_tasks: u32,
    /// `MEMGROUP_GPU` and `MEMGROUP_COPY_ON_WRITE`.
    pub flags: u32,
    /// Permission bits, `0700` style. Only the low nine bits are used.
    pub mode: u32,
    /// `MEMGROUP_CLOEXEC`.
    pub fd_flags: u32,
    /// `MEMGROUP_JOIN_EXISTING`.
    pub options: u32,
    /// NUL-terminated name, or empty for an unnamed group.
    pub name: [u8; MEMGROUP_NAME_BYTES],
}

/// `MEMGROUP_OP_OPEN`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct MemgroupOpen {
    /// The group's id, used when `name` is empty.
    pub id: u32,
    /// Requested `MEMGROUP_RIGHT_*` bits; at least one.
    pub rights: u32,
    /// `MEMGROUP_CLOEXEC`.
    pub fd_flags: u32,
    /// Must be zero.
    pub reserved: u32,
    /// NUL-terminated name, or empty to open by `id`.
    pub name: [u8; MEMGROUP_NAME_BYTES],
}

/// `MEMGROUP_OP_SET_EXEC`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct MemgroupSetExec {
    /// A group descriptor with the join right, or `MEMGROUP_NO_FD`.
    pub fd: i32,
    /// Must be zero.
    pub reserved: u32,
}

/// `MEMGROUP_OP_STAT`. Every field after `fd` is output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct MemgroupStat {
    /// A group descriptor with the read right, or `MEMGROUP_NO_FD` for the
    /// group of the caller's own image.
    pub fd: i32,
    pub id: u32,
    /// `MEMGROUP_STATE_*`.
    pub state: u32,
    /// `MEMGROUP_GPU` and `MEMGROUP_COPY_ON_WRITE`.
    pub flags: u32,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// The rights `fd` carries; every right for `MEMGROUP_NO_FD`.
    pub rights: u32,
    /// The reserved budget in bytes, after rounding.
    pub memory_bytes: u64,
    /// Bytes of the budget currently allocated to members and shared
    /// objects.
    pub allocated_bytes: u64,
    pub processes: u32,
    /// Zero when the group has no process quota of its own.
    pub maximum_processes: u32,
    pub tasks: u32,
    /// Zero when the group has no task quota of its own.
    pub maximum_tasks: u32,
    pub name: [u8; MEMGROUP_NAME_BYTES],
}

/// `MEMGROUP_OP_KILL`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct MemgroupKill {
    /// A group descriptor with the admin right.
    pub fd: i32,
    /// Must be zero.
    pub reserved: u32,
}

/// The exact record size an op requires.
pub fn op_arg_size(op: i32) -> Option<usize> {
    use core::mem::size_of;
    match op {
        MEMGROUP_OP_CREATE => Some(size_of::<MemgroupCreate>()),
        MEMGROUP_OP_OPEN => Some(size_of::<MemgroupOpen>()),
        MEMGROUP_OP_SET_EXEC => Some(size_of::<MemgroupSetExec>()),
        MEMGROUP_OP_STAT => Some(size_of::<MemgroupStat>()),
        MEMGROUP_OP_KILL => Some(size_of::<MemgroupKill>()),
        _ => None,
    }
}

/// Every op, for generated tables.
pub const OPS: &[(&str, i32)] = &[
    ("CREATE", MEMGROUP_OP_CREATE),
    ("OPEN", MEMGROUP_OP_OPEN),
    ("SET_EXEC", MEMGROUP_OP_SET_EXEC),
    ("STAT", MEMGROUP_OP_STAT),
    ("KILL", MEMGROUP_OP_KILL),
];

/// Whether `name` is a valid group name: one to `MEMGROUP_NAME_MAX` bytes
/// of `[A-Za-z0-9._-]`, not starting with `.` or `-`, and not all digits
/// (a number names a group by id).
pub fn valid_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name.len() <= MEMGROUP_NAME_MAX
        && !matches!(name[0], b'.' | b'-')
        && name.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !name.iter().all(u8::is_ascii_digit)
}

/// The bytes of a NUL-terminated name field, or `None` when it has no NUL.
pub fn name_bytes(field: &[u8; MEMGROUP_NAME_BYTES]) -> Option<&[u8]> {
    field.iter().position(|&b| b == 0).map(|len| &field[..len])
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, size_of};

    #[test]
    fn record_layouts_are_fixed() {
        assert_eq!((size_of::<MemgroupCreate>(), align_of::<MemgroupCreate>()), (64, 8));
        assert_eq!((size_of::<MemgroupOpen>(), align_of::<MemgroupOpen>()), (48, 4));
        assert_eq!((size_of::<MemgroupSetExec>(), align_of::<MemgroupSetExec>()), (8, 4));
        assert_eq!((size_of::<MemgroupStat>(), align_of::<MemgroupStat>()), (96, 8));
        assert_eq!((size_of::<MemgroupKill>(), align_of::<MemgroupKill>()), (8, 4));
        for (_, op) in OPS {
            assert!(op_arg_size(*op).is_some());
        }
        assert_eq!(op_arg_size(0), None);
    }

    #[test]
    fn names_follow_the_documented_alphabet() {
        assert!(valid_name(b"desktop"));
        assert!(valid_name(b"build-2.x_y"));
        assert!(valid_name(&[b'a'; MEMGROUP_NAME_MAX]));
        assert!(!valid_name(b""));
        assert!(!valid_name(&[b'a'; MEMGROUP_NAME_MAX + 1]));
        assert!(!valid_name(b"12"));
        assert!(!valid_name(b".hidden"));
        assert!(!valid_name(b"-flag"));
        assert!(!valid_name(b"a b"));
        assert!(!valid_name(b"a/b"));
        let mut field = [0u8; MEMGROUP_NAME_BYTES];
        field[..3].copy_from_slice(b"abc");
        assert_eq!(name_bytes(&field), Some(&b"abc"[..]));
        assert_eq!(name_bytes(&[b'a'; MEMGROUP_NAME_BYTES]), None);
    }
}
