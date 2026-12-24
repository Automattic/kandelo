//! Procfs implementation — synthetic /proc filesystem.
//!
//! All proc data lives in the kernel (ProcessTable, FdTable, OfdTable,
//! MemoryManager), so procfs is implemented entirely in Rust. Path matching,
//! content generation, stat synthesis, and directory iteration are handled here.
//! Syscall functions in syscalls.rs call into procfs:: at the same points they
//! check for virtual devices and synthetic files.

extern crate alloc;

use alloc::vec::Vec;
use wasm_posix_shared::mode::{S_IFDIR, S_IFLNK, S_IFREG};
use wasm_posix_shared::{Errno, WasmStat};

use crate::lock::{FileId, KernelFileKind};
use crate::process::Process;

pub(crate) const PROCFS_DEV: u64 = 0x50;

/// Sentinel host_handle for procfs directory OFDs.
pub const PROCFS_DIR_HANDLE: i64 = -150;

/// Sentinel host_handle base for procfs content buffers.
/// Actual handle = -(PROCFS_BUF_BASE + buf_idx).
pub const PROCFS_BUF_BASE: i64 = 200;

/// Check if a host_handle is a procfs buffer handle.
#[inline]
pub fn is_procfs_buf_handle(h: i64) -> bool {
    h <= -PROCFS_BUF_BASE && h > -crate::descriptor_backing::SYNTHETIC_REGULAR_HANDLE_BASE
}

/// Decode a procfs buffer index from a host_handle.
#[inline]
pub fn procfs_buf_idx(h: i64) -> usize {
    (-(h + PROCFS_BUF_BASE)) as usize
}

/// Encode a procfs buffer index as a host_handle.
#[inline]
pub fn procfs_buf_handle(idx: usize) -> i64 {
    debug_assert!(
        idx < (crate::descriptor_backing::SYNTHETIC_REGULAR_HANDLE_BASE - PROCFS_BUF_BASE) as usize
    );
    -(PROCFS_BUF_BASE + idx as i64)
}

// ── Entry types ─────────────────────────────────────────────────────────────

/// A parsed procfs path entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcfsEntry {
    Root,                 // /proc
    Mounts,               // /proc/mounts
    SelfLink,             // /proc/self (symlink → /proc/<pid>)
    ThreadSelfLink,       // /proc/thread-self (symlink)
    PidDir(u32),          // /proc/<pid>
    PidMounts(u32),       // /proc/<pid>/mounts
    PidMountinfo(u32),    // /proc/<pid>/mountinfo
    FdDir(u32),           // /proc/<pid>/fd
    FdLink(u32, i32),     // /proc/<pid>/fd/<N> (symlink)
    FdInfoDir(u32),       // /proc/<pid>/fdinfo
    FdInfo(u32, i32),     // /proc/<pid>/fdinfo/<N>
    MachineStat,          // /proc/stat
    Stat(u32),            // /proc/<pid>/stat
    Statm(u32),           // /proc/<pid>/statm
    Status(u32),          // /proc/<pid>/status
    Cmdline(u32),         // /proc/<pid>/cmdline
    Comm(u32),            // /proc/<pid>/comm
    Environ(u32),         // /proc/<pid>/environ
    Maps(u32),            // /proc/<pid>/maps
    Cwd(u32),             // /proc/<pid>/cwd (symlink)
    Exe(u32),             // /proc/<pid>/exe (symlink)
    Root_(u32),           // /proc/<pid>/root (symlink)
    NetDir(Option<u32>),  // /proc/net or /proc/<pid>/net
    NetTcp(Option<u32>),  // /proc/net/tcp or /proc/<pid>/net/tcp
    NetUnix(Option<u32>), // /proc/net/unix or /proc/<pid>/net/unix
    NetIfInet6(Option<u32>), // /proc/net/if_inet6 or /proc/<pid>/net/if_inet6
    // Kandelo-specific kernel state. Namespaced under its own directory so it
    // can never collide with a name Linux later gives a procfs file, and so a
    // reader can tell at a glance which files are Kandelo's own.
    KandeloDir,             // /proc/kandelo
    KandeloWritebackLosses, // /proc/kandelo/writeback_losses
    KandeloFilesystemMemory,
    KandeloSharedMappingFailures, // /proc/kandelo/shared_mapping_failures
    // Memory groups, keyed by the kernel's group id (`crate::memgroup`).
    KandeloMemgroupsDir,          // /proc/kandelo/memgroups
    KandeloMemgroupsMachine,      // /proc/kandelo/memgroups/machine
    KandeloMemgroupDir(u32),      // /proc/kandelo/memgroups/<id>
    KandeloMemgroupStatus(u32),   // /proc/kandelo/memgroups/<id>/status
    KandeloMemgroupProcs(u32),    // /proc/kandelo/memgroups/<id>/procs
    MemGroup(u32),                // /proc/<pid>/memgroup
}

impl ProcfsEntry {
    /// Is this entry a symlink?
    pub fn is_symlink(&self) -> bool {
        matches!(
            self,
            ProcfsEntry::SelfLink
                | ProcfsEntry::ThreadSelfLink
                | ProcfsEntry::FdLink(_, _)
                | ProcfsEntry::Cwd(_)
                | ProcfsEntry::Exe(_)
                | ProcfsEntry::Root_(_)
        )
    }

    /// Is this entry a directory?
    pub fn is_dir(&self) -> bool {
        matches!(
            self,
            ProcfsEntry::Root
                | ProcfsEntry::PidDir(_)
                | ProcfsEntry::FdDir(_)
                | ProcfsEntry::FdInfoDir(_)
                | ProcfsEntry::NetDir(_)
                | ProcfsEntry::KandeloDir
                | ProcfsEntry::KandeloMemgroupsDir
                | ProcfsEntry::KandeloMemgroupDir(_)
        )
    }
}

/// Render the kernel-owned mounts from the same scratch registry that routes
/// filesystem operations. Host directory mounts are not yet enumerated here.
/// Both procfs formats and `/etc/mtab` consume this one view.
pub fn generate_mounts(mountinfo: bool) -> Result<crate::IoBuffer<u8>, Errno> {
    let mut content = crate::IoBuffer::try_with_capacity(1024)?;
    let mut entry = |id: usize, parent: usize, dev: u64, path: &[u8], source: &str,
                     kind: &str, options: &str| -> Result<(), Errno> {
        let path = core::str::from_utf8(path).map_err(|_| Errno::EIO)?;
        if mountinfo {
            // Use the same device encoding as stat and the guest libc so
            // readers can join mountinfo records to stat().st_dev.
            let major = crate::device_id::major(dev);
            let minor = crate::device_id::minor(dev);
            // nosuid/nodev/noexec belong to the mount, not the superblock.
            let super_options = if options.starts_with("ro") { "ro" } else { "rw" };
            content.try_write_fmt(format_args!(
                "{id} {parent} {major}:{minor} / {path} {options} - {kind} {source} {super_options}\n"))
        } else {
            content.try_write_fmt(format_args!("{source} {path} {kind} {options} 0 0\n"))
        }
    };
    entry(1, 0, crate::rootfs::ROOTFS_DEV, b"/", "kandelo-root", "kandelo-vfs",
          if crate::rootfs::is_nosuid() { "rw,nosuid" } else { "rw" })?;
    entry(2, 1, PROCFS_DEV, b"/proc", "proc", "proc", "rw,nosuid,nodev,noexec")?;
    entry(3, 1, crate::devfs::DEVFS_DEV, b"/dev", "devfs", "devfs", "rw,nosuid")?;
    entry(4, 1, crate::sysfs::ST_DEV, b"/sys", "sysfs", "sysfs", "ro,nosuid,nodev,noexec")?;
    for (index, (path, dev, kind)) in crate::tmpfs::mounts().enumerate() {
        // /dev/shm and exchange sit beneath other mounts, not directly on /.
        let parent = crate::tmpfs::mounts().enumerate()
            .filter(|(_, (prefix, _, _))| path.len() > prefix.len()
                && path.starts_with(prefix) && path[prefix.len()] == b'/')
            .max_by_key(|(_, (prefix, _, _))| prefix.len())
            .map(|(index, _)| 5 + index)
            .unwrap_or(if path.starts_with(b"/dev/") { 3 } else { 1 });
        entry(5 + index, parent, dev, path, kind, kind, "rw,nosuid")?;
    }
    Ok(content)
}

/// Return the process scope of an entry, if it is under `/proc/<pid>`.
///
/// `Option` is intentional: PID 0 is a process-scoped path that must be
/// validated and rejected, not a sentinel for a global procfs entry.
pub fn entry_pid(entry: &ProcfsEntry) -> Option<u32> {
    match entry {
        ProcfsEntry::PidDir(pid)
        | ProcfsEntry::PidMounts(pid)
        | ProcfsEntry::PidMountinfo(pid)
        | ProcfsEntry::FdDir(pid)
        | ProcfsEntry::FdInfoDir(pid)
        | ProcfsEntry::Stat(pid)
        | ProcfsEntry::Statm(pid)
        | ProcfsEntry::Status(pid)
        | ProcfsEntry::Cmdline(pid)
        | ProcfsEntry::Comm(pid)
        | ProcfsEntry::Environ(pid)
        | ProcfsEntry::Maps(pid)
        | ProcfsEntry::MemGroup(pid)
        | ProcfsEntry::Cwd(pid)
        | ProcfsEntry::Exe(pid)
        | ProcfsEntry::Root_(pid) => Some(*pid),
        ProcfsEntry::FdLink(pid, _) | ProcfsEntry::FdInfo(pid, _) => Some(*pid),
        ProcfsEntry::NetDir(pid)
        | ProcfsEntry::NetTcp(pid)
        | ProcfsEntry::NetUnix(pid)
        | ProcfsEntry::NetIfInet6(pid) => *pid,
        ProcfsEntry::Root
        | ProcfsEntry::Mounts
        | ProcfsEntry::SelfLink
        | ProcfsEntry::ThreadSelfLink
        | ProcfsEntry::KandeloDir
        | ProcfsEntry::KandeloWritebackLosses
        | ProcfsEntry::KandeloFilesystemMemory
        | ProcfsEntry::KandeloSharedMappingFailures
        | ProcfsEntry::KandeloMemgroupsDir
        | ProcfsEntry::KandeloMemgroupsMachine
        | ProcfsEntry::KandeloMemgroupDir(_)
        | ProcfsEntry::KandeloMemgroupStatus(_)
        | ProcfsEntry::KandeloMemgroupProcs(_)
        | ProcfsEntry::MachineStat => None,
    }
}

/// The memory group an entry is about, if it is under
/// `/proc/kandelo/memgroups/<id>`.
pub fn entry_memory_group(entry: &ProcfsEntry) -> Option<u32> {
    match entry {
        ProcfsEntry::KandeloMemgroupDir(group)
        | ProcfsEntry::KandeloMemgroupStatus(group)
        | ProcfsEntry::KandeloMemgroupProcs(group) => Some(*group),
        _ => None,
    }
}

// ── Path matching ───────────────────────────────────────────────────────────

/// Parse an ASCII byte slice as a u32.
fn parse_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let mut val: u32 = 0;
    for &b in bytes {
        if b < b'0' || b > b'9' {
            return None;
        }
        val = val.checked_mul(10)?.checked_add((b - b'0') as u32)?;
    }
    Some(val)
}

/// Parse an ASCII byte slice as an i32.
fn parse_i32(bytes: &[u8]) -> Option<i32> {
    parse_u32(bytes).map(|v| v as i32)
}

/// Match a resolved absolute path against procfs entries.
/// Resolves `/proc/self/...` → `/proc/<current_pid>/...`.
pub fn match_procfs(path: &[u8], current_pid: u32) -> Option<ProcfsEntry> {
    if !path.starts_with(b"/proc") {
        return None;
    }

    let rest = &path[5..]; // after "/proc"

    // /proc or /proc/
    if rest.is_empty() || rest == b"/" {
        return Some(ProcfsEntry::Root);
    }

    // Must have a leading /
    if rest[0] != b'/' {
        return None;
    }
    let rest = &rest[1..]; // after "/proc/"

    if rest == b"mounts" {
        return Some(ProcfsEntry::Mounts);
    }
    if rest == b"stat" {
        return Some(ProcfsEntry::MachineStat);
    }

    if rest == b"kandelo" || rest == b"kandelo/" {
        return Some(ProcfsEntry::KandeloDir);
    }
    if rest == b"kandelo/writeback_losses" {
        return Some(ProcfsEntry::KandeloWritebackLosses);
    }
    if rest == b"kandelo/fs_memory" {
        return Some(ProcfsEntry::KandeloFilesystemMemory);
    }
    if rest == b"kandelo/shared_mapping_failures" {
        return Some(ProcfsEntry::KandeloSharedMappingFailures);
    }
    if rest == b"kandelo/memgroups" || rest == b"kandelo/memgroups/" {
        return Some(ProcfsEntry::KandeloMemgroupsDir);
    }
    if rest == b"kandelo/memgroups/machine" {
        return Some(ProcfsEntry::KandeloMemgroupsMachine);
    }
    if let Some(under) = rest.strip_prefix(b"kandelo/memgroups/") {
        let end = under.iter().position(|&b| b == b'/').unwrap_or(under.len());
        // Ids are minted from 1; a leading zero is not how one is written.
        let group = parse_u32(&under[..end]).filter(|group| *group != 0 && under[0] != b'0')?;
        return match &under[end..] {
            b"" | b"/" => Some(ProcfsEntry::KandeloMemgroupDir(group)),
            b"/status" => Some(ProcfsEntry::KandeloMemgroupStatus(group)),
            b"/procs" => Some(ProcfsEntry::KandeloMemgroupProcs(group)),
            _ => None,
        };
    }
    if rest.starts_with(b"kandelo/") {
        // A named directory whose contents are a closed set: an unknown name
        // under it is ENOENT, not a pid parse.
        return None;
    }

    // /proc/self/... → resolve to current pid
    // /proc/thread-self/... → resolve to current pid (simplified)
    let (pid, remainder) = if rest.starts_with(b"self") {
        let after = &rest[4..];
        if after.is_empty() {
            return Some(ProcfsEntry::SelfLink);
        }
        if after[0] != b'/' {
            // e.g. /proc/selfxyz — not a match, try numeric
            match_pid_path(rest)
        } else {
            (current_pid, &after[1..])
        }
    } else if rest.starts_with(b"thread-self") {
        let after = &rest[11..];
        if after.is_empty() {
            return Some(ProcfsEntry::ThreadSelfLink);
        }
        if after[0] != b'/' {
            match_pid_path(rest)
        } else {
            (current_pid, &after[1..])
        }
    } else if rest == b"net" || rest.starts_with(b"net/") {
        return match_net_path(rest, None);
    } else {
        match_pid_path(rest)
    };

    // Now parse remainder under /proc/<pid>/
    match_pid_subpath(pid, remainder)
}

/// Parse `/proc/<pid>[/...]` — returns (pid, remainder after pid/).
fn match_pid_path(rest: &[u8]) -> (u32, &[u8]) {
    // Find end of numeric pid
    let end = rest.iter().position(|&b| b == b'/').unwrap_or(rest.len());
    let pid_bytes = &rest[..end];
    if let Some(pid) = parse_u32(pid_bytes) {
        let remainder = if end < rest.len() {
            &rest[end + 1..]
        } else {
            b""
        };
        (pid, remainder)
    } else {
        // Not a valid pid — return sentinel that won't match anything
        (u32::MAX, b"")
    }
}

/// Match paths under /proc/<pid>/.
fn match_pid_subpath(pid: u32, remainder: &[u8]) -> Option<ProcfsEntry> {
    if pid == u32::MAX {
        return None;
    }
    if remainder.is_empty() {
        return Some(ProcfsEntry::PidDir(pid));
    }

    // Strip trailing slash
    let rem = if remainder.ends_with(b"/") && remainder.len() > 1 {
        &remainder[..remainder.len() - 1]
    } else {
        remainder
    };

    match rem {
        b"stat" => Some(ProcfsEntry::Stat(pid)),
        b"statm" => Some(ProcfsEntry::Statm(pid)),
        b"status" => Some(ProcfsEntry::Status(pid)),
        b"cmdline" => Some(ProcfsEntry::Cmdline(pid)),
        b"comm" => Some(ProcfsEntry::Comm(pid)),
        b"environ" => Some(ProcfsEntry::Environ(pid)),
        b"maps" => Some(ProcfsEntry::Maps(pid)),
        b"memgroup" => Some(ProcfsEntry::MemGroup(pid)),
        b"mounts" => Some(ProcfsEntry::PidMounts(pid)),
        b"mountinfo" => Some(ProcfsEntry::PidMountinfo(pid)),
        b"cwd" => Some(ProcfsEntry::Cwd(pid)),
        b"exe" => Some(ProcfsEntry::Exe(pid)),
        b"root" => Some(ProcfsEntry::Root_(pid)),
        b"fd" => Some(ProcfsEntry::FdDir(pid)),
        b"fdinfo" => Some(ProcfsEntry::FdInfoDir(pid)),
        _ => {
            if rem.starts_with(b"fd/") {
                let fd_str = &rem[3..];
                parse_i32(fd_str).map(|fd| ProcfsEntry::FdLink(pid, fd))
            } else if rem.starts_with(b"fdinfo/") {
                let fd_str = &rem[7..];
                parse_i32(fd_str).map(|fd| ProcfsEntry::FdInfo(pid, fd))
            } else if rem == b"net" || rem.starts_with(b"net/") {
                match_net_path(rem, Some(pid))
            } else {
                None
            }
        }
    }
}

/// Match /proc/net/* paths.
fn match_net_path(rest: &[u8], pid: Option<u32>) -> Option<ProcfsEntry> {
    if rest == b"net" || rest == b"net/" {
        return Some(ProcfsEntry::NetDir(pid));
    }
    if rest.starts_with(b"net/") {
        match &rest[4..] {
            b"tcp" => return Some(ProcfsEntry::NetTcp(pid)),
            b"unix" => return Some(ProcfsEntry::NetUnix(pid)),
            b"if_inet6" => return Some(ProcfsEntry::NetIfInet6(pid)),
            _ => return None,
        }
    }
    None
}

// ── Content generators ──────────────────────────────────────────────────────

/// Generate /proc/<pid>/stat content.
pub fn generate_stat(
    proc: &Process,
    host: Option<&mut dyn crate::process::HostIO>,
) -> Result<crate::IoBuffer<u8>, Errno> {
    let name = process_name(proc);
    let state = match proc.state {
        crate::process::ProcessState::Running => 'R',
        crate::process::ProcessState::Stopped => 'T',
        crate::process::ProcessState::Exited | crate::process::ProcessState::Limbo => 'Z',
    };
    // Without a host to measure the live threads, only the finished ones count.
    let cpu = match host {
        Some(host) => crate::cpu_time::process_cpu(proc, host)?,
        None => proc.cpu.gone,
    };

    // Linux /proc/pid/stat format (simplified):
    // pid (comm) state ppid pgrp session tty_nr tpgid flags
    // minflt cminflt majflt cmajflt utime stime cutime cstime
    // priority nice num_threads itrealvalue starttime vsize rss ...
    //
    // Keep both scheduling fields distinct.  Several user-space tools (ps,
    // procps-compatible libraries, PHP's proc_nice() tests) read the nice
    // value from field 19; field 18 is the scheduler priority.  Kandelo does
    // not have a host CPU scheduler, but exposing the stored POSIX nice value
    // in the Linux-compatible procfs slot is observable process metadata.
    //
    // vsize and rss stay zero: this file must be readable while a grouped
    // image cannot be measured, and the record cannot report a missing
    // quantity. /proc/<pid>/statm and status report them, or an error.
    let priority = 20 + proc.nice;
    crate::IoBuffer::formatted(format_args!(
        "{} ({}) {} {} {} {} 0 0 0 0 0 0 0 {} {} {} {} {} {} {} 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n",
        proc.pid, name, state, proc.ppid, proc.pgid, proc.sid,
        cpu.user_ns / TICK_NS, cpu.system_ns / TICK_NS,
        proc.cpu.children.user_ns / TICK_NS, proc.cpu.children.system_ns / TICK_NS,
        priority, proc.nice, 1 + proc.threads.len(),
    ))
}

struct SupplementaryGroups<'a>(&'a [u32]);

impl core::fmt::Display for SupplementaryGroups<'_> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for (index, group) in self.0.iter().enumerate() {
            if index > 0 { formatter.write_str(" ")?; }
            write!(formatter, "{group}")?;
        }
        Ok(())
    }
}

/// One address-space measurement shared by every procfs view.
///
/// Grouped memory reports the published linear extent and the resident PTE
/// count, in 65536-byte pages. Ordinary linear memory has no guest page
/// table, so a live process has no resident guest frames and reports none;
/// its size is what the kernel's own records cover (`ordinary_pages`), not
/// the linear reservation. A zombie reports neither.
/// A snapshot `EAGAIN` or `EIO` stays an error and is not a zero.
struct ResidentReport { virtual_pages: u32, resident_pages: u32 }

fn pages_kib(pages: u32) -> Result<u32, Errno> {
    // PAGE_BYTES / 1024. Both factors are constants and the product fits.
    pages.checked_mul(64).ok_or(Errno::EOVERFLOW)
}

/// The pages of an ordinary process's linear memory in use: everything below
/// the program break (static data, stacks and heap), and its mappings above.
fn ordinary_pages(proc: &Process) -> u32 {
    let page = u64::from(wasm_posix_shared::process_memory::WASM_PAGE_SIZE);
    let brk = proc.memory.get_brk() as u64;
    let mapped = proc.memory.mappings().iter().filter(|region| region.addr as u64 >= brk)
        .fold(0u64, |total, region| total.saturating_add(region.len as u64));
    u32::try_from(brk.saturating_add(mapped).div_ceil(page)).unwrap_or(u32::MAX)
}

fn report_without_group(proc: &Process) -> ResidentReport {
    let virtual_pages = match proc.state {
        crate::process::ProcessState::Running | crate::process::ProcessState::Stopped => ordinary_pages(proc),
        crate::process::ProcessState::Exited | crate::process::ProcessState::Limbo => 0,
    };
    ResidentReport { virtual_pages, resident_pages: 0 }
}

fn resident_report(
    proc: &Process,
    host: Option<&mut dyn crate::process::HostIO>,
) -> Result<ResidentReport, Errno> {
    #[cfg(not(any(target_arch = "wasm32", target_arch = "wasm64")))]
    {
        let _ = host;
        Ok(report_without_group(proc))
    }
    #[cfg(any(target_arch = "wasm32", target_arch = "wasm64"))]
    {
        wasm_resident_report(proc, host)
    }
}

#[cfg(any(target_arch = "wasm32", target_arch = "wasm64"))]
fn wasm_resident_report(
    proc: &Process,
    host: Option<&mut dyn crate::process::HostIO>,
) -> Result<ResidentReport, Errno> {
    let (pid, generation) = (proc.pid, proc.exec_generation);
    // SAFETY: status text is generated on the serialized kernel entry, the
    // same reborrow procfs already uses for the process table.
    let table = unsafe { &*crate::process_table::GLOBAL_PROCESS_TABLE.0.get() };
    let groups = table.memory_groups_ref();
    let Some(group) = groups.image_group(pid, generation) else {
        return Ok(report_without_group(proc));
    };
    let storage = match groups.storage(group) {
        Ok(storage) => storage,
        Err(Errno::ENOENT) => return Err(Errno::EIO),
        Err(error) => return Err(error),
    };
    let host = host.ok_or(Errno::EIO)?;
    let resource = storage.resource();
    match storage.resident_address_bytes(
        &crate::memory_group::physical::HostMemory { resource, host },
        pid,
        generation,
    ) {
        Ok(pages) => Ok(ResidentReport {
            virtual_pages: pages.virtual_pages,
            resident_pages: pages.resident_pages,
        }),
        // The ledger image exists but its page table is not published yet.
        Err(Errno::ESRCH) => Err(Errno::EAGAIN),
        Err(error) => Err(error),
    }
}

/// Generate /proc/<pid>/statm content: size, resident, shared, text, lib,
/// data and dirty, in pages. Only the first two are measured.
fn generate_statm(report: Result<ResidentReport, Errno>) -> Result<crate::IoBuffer<u8>, Errno> {
    let report = report?;
    crate::IoBuffer::formatted(format_args!(
        "{} {} 0 0 0 0 0\n", report.virtual_pages, report.resident_pages,
    ))
}

/// Nanoseconds in one tick of `sysconf(_SC_CLK_TCK)`, the unit of the CPU
/// times in `/proc/stat` and `/proc/<pid>/stat`.
const TICK_NS: u64 = 1_000_000_000 / 100;

/// Generate /proc/stat content: the processes' CPU time since boot, and as
/// idle the rest of the time the machine's processors had. The kernel does
/// not schedule tasks onto processors, so there are no per-processor lines.
fn generate_machine_stat(
    table: &crate::process_table::ProcessTable,
    host: &mut dyn crate::process::HostIO,
) -> Result<crate::IoBuffer<u8>, Errno> {
    let busy = table.machine_cpu(host)?;
    let uptime = crate::kmsg::machine_uptime_nsec(host).ok_or(Errno::EIO)?;
    let available = uptime.saturating_mul(u64::from(crate::syscalls::online_cpus()));
    let (now, _) = host.host_clock_gettime(wasm_posix_shared::clock::CLOCK_REALTIME)?;
    crate::IoBuffer::formatted(format_args!(
        "cpu  {} 0 {} {} 0 0 0 0 0 0\nbtime {}\n",
        busy.user_ns / TICK_NS,
        busy.system_ns / TICK_NS,
        available.saturating_sub(busy.total_ns()) / TICK_NS,
        now.saturating_sub((uptime / 1_000_000_000) as i64),
    ))
}

/// Generate /proc/<pid>/status content.
pub fn generate_status(proc: &Process) -> Result<crate::IoBuffer<u8>, Errno> {
    generate_status_with(proc, resident_report(proc, None))
}

fn generate_status_with(proc: &Process, report: Result<ResidentReport, Errno>) -> Result<crate::IoBuffer<u8>, Errno> {
    let name = process_name(proc);
    let groups = SupplementaryGroups(proc.supplementary_groups());
    let report = report?;
    let (vm_size, vm_rss) = (pages_kib(report.virtual_pages)?, pages_kib(report.resident_pages)?);

    let state_str = match proc.state {
        crate::process::ProcessState::Running => "R (running)",
        crate::process::ProcessState::Stopped => "T (stopped)",
        crate::process::ProcessState::Exited | crate::process::ProcessState::Limbo => "Z (zombie)",
    };

    crate::IoBuffer::formatted(format_args!(
        "Name:\t{}\n\
         Umask:\t{:04o}\n\
         State:\t{}\n\
         Tgid:\t{}\n\
         Ngid:\t0\n\
         Pid:\t{}\n\
         PPid:\t{}\n\
         TracerPid:\t0\n\
         Uid:\t{}\t{}\t{}\t{}\n\
         Gid:\t{}\t{}\t{}\t{}\n\
         Groups:\t{}\n\
         FDSize:\t{}\n\
         VmSize:\t{vm_size} kB\n\
         VmRSS:\t{vm_rss} kB\n\
         Threads:\t{}\n\
         SigPnd:\t{:016x}\n\
         SigBlk:\t{:016x}\n",
        name,
        proc.umask,
        state_str,
        proc.pid,
        proc.pid,
        proc.ppid,
        proc.real_uid(),
        proc.effective_uid(),
        proc.saved_uid(),
        proc.effective_uid(),
        proc.real_gid(),
        proc.effective_gid(),
        proc.saved_gid(),
        proc.effective_gid(),
        groups,
        count_open_fds(&proc.fd_table),
        1 + proc.threads.len(), // main thread + spawned threads
        proc.pending_for(proc.pid),
        proc.signals.blocked,
    ))
}

/// Generate /proc/<pid>/cmdline content (null-separated argv).
pub fn cmdline_len(proc: &Process) -> Result<usize, Errno> {
    let length = proc.argv.iter().try_fold(proc.argv.len().saturating_sub(1),
        |length, argument| length.checked_add(argument.len()).ok_or(Errno::ENOMEM))?;
    if length == 0 { Ok(0) } else { length.checked_add(1).ok_or(Errno::ENOMEM) }
}

/// Generate /proc/<pid>/comm: the process name and a newline, as Linux
/// gives it. The name is what `PR_SET_NAME` set, or the basename of the
/// path the process last exec'd (`exec_target::finish_commit`), or, for a
/// process that never exec'd, its `argv[0]`'s basename; at most
/// `TASK_COMM_LEN - 1` (15) bytes.
pub fn generate_comm(proc: &Process) -> Result<crate::IoBuffer<u8>, Errno> {
    let name = comm_bytes(process_name(proc).as_bytes());
    let mut buf = crate::IoBuffer::try_with_capacity(name.len() + 1)?;
    buf.extend_from_slice(name);
    buf.push(b'\n');
    Ok(buf)
}

/// Linux's `TASK_COMM_LEN` less its terminator.
pub const COMM_MAX_BYTES: usize = wasm_posix_shared::kernel_scratch_wire::PRCTL_NAME_BYTES as usize - 1;

fn comm_bytes(name: &[u8]) -> &[u8] { &name[..name.len().min(COMM_MAX_BYTES)] }

/// The comm a successful exec of `path` gives a process, as Linux sets it
/// from the exec'd filename (`__set_task_comm(kbasename(filename))`): the
/// final component, truncated to 15 bytes, NUL-padded to the prctl size.
pub fn comm_for_exec_path(path: &[u8]) -> [u8; wasm_posix_shared::kernel_scratch_wire::PRCTL_NAME_BYTES as usize] {
    let base = match path.iter().rposition(|&b| b == b'/') {
        Some(slash) => &path[slash + 1..],
        None => path,
    };
    let mut name = [0u8; wasm_posix_shared::kernel_scratch_wire::PRCTL_NAME_BYTES as usize];
    let base = comm_bytes(base);
    name[..base.len()].copy_from_slice(base);
    name
}

pub fn generate_cmdline(proc: &Process) -> Result<crate::IoBuffer<u8>, Errno> {
    let mut buf = crate::IoBuffer::try_with_capacity(cmdline_len(proc)?)?;
    for (index, arg) in proc.argv.iter().enumerate() {
        buf.extend_from_slice(arg);
        if index + 1 < proc.argv.len() {
            buf.push(0);
        }
    }
    if !buf.is_empty() {
        buf.push(0); // trailing NUL
    }
    Ok(buf)
}

/// Generate /proc/<pid>/environ content (null-separated environ).
pub fn generate_environ(proc: &Process) -> Result<crate::IoBuffer<u8>, Errno> {
    let length = proc.environ.iter().try_fold(0usize, |length, variable|
        length.checked_add(variable.len()).and_then(|length| length.checked_add(1)).ok_or(Errno::ENOMEM))?;
    let mut buf = crate::IoBuffer::try_with_capacity(length)?;
    for var in &proc.environ {
        buf.extend_from_slice(var);
        buf.push(0);
    }
    Ok(buf)
}

/// Generate /proc/<pid>/maps content from the kernel's mapping tables.
pub fn generate_maps(proc: &Process) -> Result<crate::IoBuffer<u8>, Errno> {
    format_maps(proc, |shmid| {
        // SAFETY: the kernel is single-threaded; this is a read of the
        // segment table the shmget/shmctl syscalls own.
        unsafe { crate::ipc::global_ipc_table() }.shm_key(shmid)
    })
}

/// One `/proc/<pid>/maps` line before formatting.
struct MapsLine<'a> {
    start: u64,
    end: u64,
    prot: u32,
    shared: bool,
    offset: u64,
    dev: u64,
    ino: u64,
    name: Option<NameColumn<'a>>,
}

enum NameColumn<'a> {
    Bytes(&'a [u8]),
    Owned(crate::IoBuffer<u8>),
}

/// Format `/proc/<pid>/maps` in Linux's layout (fs/proc/task_mmu.c,
/// `show_vma_header_prefix` and `show_map_vma`):
///
/// ```text
/// start-end perms offset major:minor inode [padding pathname]
/// ```
///
/// Every value comes from kernel state: the process's mmap regions (with the
/// object recorded at `mmap` for a file mapping), its SysV attachments, and
/// its program break. `sysv_key` maps a shmid to the segment's key, or `None`
/// once `IPC_RMID` removed it (Linux then reports key 0, `IPC_PRIVATE`).
///
/// Two regions Linux lists are absent because the kernel does not know them,
/// and they are not invented: the main thread's `[stack]` (the shadow stack
/// lives in the program's data area, whose bounds the kernel is not told)
/// and the program image (Wasm code is not in linear memory, and the data
/// segment below the initial break is not recorded as a region).
pub fn format_maps(proc: &Process, sysv_key: impl Fn(i32) -> Option<i32>) -> Result<crate::IoBuffer<u8>, Errno> {
    use wasm_posix_shared::mmap::MAP_SHARED;

    let mut lines = crate::IoBuffer::try_with_capacity(proc.memory.mappings().len().checked_add(1).ok_or(Errno::ENOMEM)?)?;
    for region in proc.memory.mappings() {
        let start = region.addr as u64;
        let end = start + region.len as u64;
        // WHY: the host attaches a SysV segment through an ordinary
        // MAP_PRIVATE|MAP_ANONYMOUS reservation and supplies the sharing
        // itself, so the attachment table, not the reservation's flags, is
        // what says this region is shared. Linux names it after the
        // segment's key and uses the shmid as its inode.
        if let Some(attachment) = proc.shm_mapping_at(region.addr) {
            let key = sysv_key(attachment.shmid).unwrap_or(0);
            lines.push(MapsLine {
                start,
                end,
                prot: region.prot,
                shared: true,
                offset: 0,
                dev: 0,
                ino: attachment.shmid as u64,
                name: Some(NameColumn::Owned(
                    crate::IoBuffer::formatted(format_args!("/SYSV{:08x} (deleted)", key as u32))?,
                )),
            });
            continue;
        }
        let (offset, dev, ino, name) = match &region.file {
            Some(file) => (
                region.file_offset,
                file.dev,
                file.ino,
                Some(NameColumn::Bytes(&file.name[..])),
            ),
            None => (0, 0, 0, None),
        };
        lines.push(MapsLine {
            start,
            end,
            prot: region.prot,
            shared: region.flags & MAP_SHARED != 0,
            offset,
            dev,
            ino,
            name,
        });
    }

    // The program break's range is the heap Linux labels `[heap]`. Its end
    // is rounded up to Kandelo's 64 KiB page, as Linux rounds `brk` to its
    // page; a break that has not grown has no heap region.
    let layout = proc.memory.layout_metadata();
    let brk = proc.memory.get_brk();
    if brk > layout.initial_brk {
        lines.push(MapsLine {
            start: layout.initial_brk as u64,
            end: (brk as u64).saturating_add(0xFFFF) & !0xFFFF,
            prot: wasm_posix_shared::mmap::PROT_READ | wasm_posix_shared::mmap::PROT_WRITE,
            shared: false,
            offset: 0,
            dev: 0,
            ino: 0,
            name: Some(NameColumn::Bytes(b"[heap]")),
        });
    }
    lines.sort_by_key(|line| line.start);

    // Linux pads the fixed columns to `25 + sizeof(void *) * 6 - 1` bytes
    // before a pathname, then writes one space.
    let name_column = 25 + usize::from(proc.pointer_width.max(4)) * 6 - 1;
    let mut buf = crate::IoBuffer::new();
    for line in &lines {
        write_maps_line(&mut buf, line, name_column)?;
    }
    Ok(buf)
}

fn write_maps_line(buf: &mut crate::IoBuffer<u8>, line: &MapsLine, name_column: usize) -> Result<(), Errno> {
    use alloc::format;
    use wasm_posix_shared::mmap::{PROT_EXEC, PROT_READ, PROT_WRITE};

    let line_start = buf.len();
    let r = if line.prot & PROT_READ != 0 { 'r' } else { '-' };
    let w = if line.prot & PROT_WRITE != 0 { 'w' } else { '-' };
    let x = if line.prot & PROT_EXEC != 0 { 'x' } else { '-' };
    let s = if line.shared { 's' } else { 'p' };
    // dev_t decoded as libc's major()/minor() decode it, so the column
    // matches what a program computes from its own fstat.
    let major = crate::device_id::major(line.dev);
    let minor = crate::device_id::minor(line.dev);
    buf.try_write_fmt(format_args!("{:08x}-{:08x} {}{}{}{} {:08x} {:02x}:{:02x} {} ",
        line.start, line.end, r, w, x, s, line.offset, major, minor, line.ino))?;
    if let Some(name) = &line.name {
        let name: &[u8] = match name {
            NameColumn::Bytes(bytes) => bytes,
            NameColumn::Owned(bytes) => bytes,
        };
        let written = buf.len() - line_start;
        buf.try_reserve(name_column.saturating_sub(written).checked_add(name.len()).and_then(|size| size.checked_add(2)).ok_or(Errno::ENOMEM)?)?;
        if written < name_column {
            buf.resize(buf.len() + (name_column - written), b' ');
        }
        buf.push(b' ');
        buf.extend_from_slice(name);
    }
    buf.try_push(b'\n')?;
    Ok(())
}

/// Generate /proc/<pid>/fdinfo/<fd> content.
pub fn generate_fdinfo(proc: &Process, fd: i32) -> Result<crate::IoBuffer<u8>, Errno> {
    let entry = proc.fd_table.get(fd).map_err(|_| Errno::ENOENT)?;
    let ofd = proc.ofd_table.get(entry.ofd_ref.0).ok_or(Errno::ENOENT)?;
    let offset =
        crate::descriptor_backing::current_offset(ofd.file_type, ofd.host_handle, ofd.offset())
            .map_err(|_| Errno::ENOENT)?;
    crate::IoBuffer::formatted(format_args!(
        "pos:\t{}\nflags:\t{:o}\nmnt_id:\t0\n",
        offset, ofd.status_flags(),
    ))
}

/// Return whether a process currently owns a complete descriptor/OFD pair.
pub fn has_open_fd(proc: &Process, fd: i32) -> bool {
    proc.fd_table
        .get(fd)
        .ok()
        .and_then(|entry| proc.ofd_table.get(entry.ofd_ref.0))
        .is_some()
}

/// Generate /proc/net/tcp content header (simplified).
/// Content can be extended by passing socket info from the process table.
pub fn generate_net_tcp_header() -> Result<crate::IoBuffer<u8>, Errno> {
    crate::IoBuffer::copy_from(b"  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n")
}

/// Generate /proc/net/unix content header (simplified).
pub fn generate_net_unix_header() -> Result<crate::IoBuffer<u8>, Errno> {
    crate::IoBuffer::copy_from(b"Num       RefCount Protocol Flags    Type St Inode Path\n")
}

/// The IPv6 interface inventory shares the loopback address with socket routing.
fn generate_net_if_inet6() -> Result<crate::IoBuffer<u8>, Errno> {
    let interface = crate::netif::LOOPBACK_INTERFACE;
    let address = u128::from_be_bytes(crate::netif::IPV6_LOOPBACK);
    let prefix_length = 128;
    let host_scope = 0x10;
    let permanent_address = 0x80;
    crate::IoBuffer::formatted(format_args!(
        "{address:032x} {:02x} {prefix_length:02x} {host_scope:02x} {permanent_address:02x} {:>8}\n",
        interface.index, interface.name,
    ))
}

// ── Stat synthesis ──────────────────────────────────────────────────────────

/// Synthetic inode for procfs entries.
fn procfs_ino(pid: u32, entry_type: u8) -> u64 {
    0x50_00_0000u64 | ((pid as u64) << 8) | (entry_type as u64)
}

/// The user and group a procfs entry belongs to: the effective IDs of the
/// process it describes, as on Linux. Process lists that run without
/// privileges (`ps`, task managers) read a process's owner from here.
/// Machine-wide entries, and those of a process that is gone, are root's.
fn procfs_owner(proc: &Process, entry: &ProcfsEntry) -> (u32, u32) {
    let owner = |of: &Process| (of.effective_uid(), of.effective_gid());
    match entry_pid(entry) {
        None => (0, 0),
        Some(pid) if pid == proc.pid => owner(proc),
        #[cfg(any(target_arch = "wasm32", target_arch = "wasm64"))]
        Some(pid) => {
            let table = unsafe { &*crate::process_table::GLOBAL_PROCESS_TABLE.0.get() };
            table.get(pid).map_or((0, 0), owner)
        }
        #[cfg(not(any(target_arch = "wasm32", target_arch = "wasm64")))]
        Some(_) => (0, 0),
    }
}

/// Build a synthetic WasmStat for a procfs entry that `proc` looks at.
/// `content_size` is used for regular file st_size (pass 0 for dirs/symlinks).
pub fn procfs_stat(
    proc: &Process,
    entry: &ProcfsEntry,
    content_size: u64,
    follow_symlinks: bool,
) -> WasmStat {
    let (st_uid, st_gid) = procfs_owner(proc, entry);
    if entry.is_symlink() && !follow_symlinks {
        let (pid, etype) = entry_ids(entry);
        return WasmStat {
            st_dev: PROCFS_DEV,
            st_ino: procfs_ino(pid, etype),
            st_mode: S_IFLNK | 0o777,
            st_nlink: 1,
            st_uid,
            st_gid,
            st_size: 0,
            st_atime_sec: 0,
            st_atime_nsec: 0,
            st_mtime_sec: 0,
            st_mtime_nsec: 0,
            st_ctime_sec: 0,
            st_ctime_nsec: 0,
            _pad: 0,
            st_rdev: 0,
            st_blksize: crate::file_metadata::STREAM_IO_SIZE,
            st_blocks: 0,
        };
    }

    if entry.is_dir() {
        let (pid, etype) = entry_ids(entry);
        return WasmStat {
            st_dev: PROCFS_DEV,
            st_ino: procfs_ino(pid, etype),
            st_mode: S_IFDIR | 0o555,
            st_nlink: 2,
            st_uid,
            st_gid,
            st_size: 0,
            st_atime_sec: 0,
            st_atime_nsec: 0,
            st_mtime_sec: 0,
            st_mtime_nsec: 0,
            st_ctime_sec: 0,
            st_ctime_nsec: 0,
            _pad: 0,
            st_rdev: 0,
            st_blksize: crate::file_metadata::STREAM_IO_SIZE,
            st_blocks: 0,
        };
    }

    // Regular file
    let (pid, etype) = entry_ids(entry);
    WasmStat {
        st_dev: PROCFS_DEV,
        st_ino: procfs_ino(pid, etype),
        st_mode: S_IFREG | 0o444,
        st_nlink: 1,
        st_uid,
        st_gid,
        st_size: content_size,
        st_atime_sec: 0,
        st_atime_nsec: 0,
        st_mtime_sec: 0,
        st_mtime_nsec: 0,
        st_ctime_sec: 0,
        st_ctime_nsec: 0,
        _pad: 0,
        st_rdev: 0,
        st_blksize: crate::file_metadata::STREAM_IO_SIZE,
        st_blocks: 0,
    }
}

/// Extract (pid, entry_type_id) for inode generation.
fn entry_ids(entry: &ProcfsEntry) -> (u32, u8) {
    match entry {
        ProcfsEntry::Root => (0, 0),
        ProcfsEntry::Mounts => (0, 1),
        ProcfsEntry::SelfLink => (0, 2),
        ProcfsEntry::ThreadSelfLink => (0, 3),
        ProcfsEntry::PidDir(pid) => (*pid, 4),
        ProcfsEntry::PidMounts(pid) => (*pid, 5),
        ProcfsEntry::PidMountinfo(pid) => (*pid, 6),
        ProcfsEntry::FdDir(pid) => (*pid, 7),
        ProcfsEntry::FdLink(pid, _) => (*pid, 8),
        ProcfsEntry::FdInfoDir(pid) => (*pid, 9),
        ProcfsEntry::FdInfo(pid, _) => (*pid, 10),
        ProcfsEntry::Stat(pid) => (*pid, 11),
        ProcfsEntry::Status(pid) => (*pid, 12),
        ProcfsEntry::Cmdline(pid) => (*pid, 13),
        ProcfsEntry::Environ(pid) => (*pid, 14),
        ProcfsEntry::Maps(pid) => (*pid, 15),
        ProcfsEntry::Cwd(pid) => (*pid, 16),
        ProcfsEntry::Exe(pid) => (*pid, 17),
        ProcfsEntry::Root_(pid) => (*pid, 18),
        ProcfsEntry::NetDir(pid) => (pid.unwrap_or(0), 19),
        ProcfsEntry::NetTcp(pid) => (pid.unwrap_or(0), 20),
        ProcfsEntry::NetUnix(pid) => (pid.unwrap_or(0), 21),
        ProcfsEntry::NetIfInet6(pid) => (pid.unwrap_or(0), 27),
        ProcfsEntry::KandeloDir => (0, 22),
        ProcfsEntry::KandeloWritebackLosses => (0, 23),
        ProcfsEntry::KandeloFilesystemMemory => (0, 24),
        ProcfsEntry::KandeloSharedMappingFailures => (0, 25),
        ProcfsEntry::Comm(pid) => (*pid, 26),
        ProcfsEntry::KandeloMemgroupsDir => (0, 28),
        ProcfsEntry::KandeloMemgroupsMachine => (0, 29),
        // A group id, not a pid: the type id keeps the two apart.
        ProcfsEntry::KandeloMemgroupDir(group) => (*group, 30),
        ProcfsEntry::KandeloMemgroupStatus(group) => (*group, 31),
        ProcfsEntry::KandeloMemgroupProcs(group) => (*group, 32),
        ProcfsEntry::MemGroup(pid) => (*pid, 33),
        ProcfsEntry::MachineStat => (0, 34),
        ProcfsEntry::Statm(pid) => (*pid, 35),
    }
}

/// Stable tagged identity for a regular procfs object. The packed detail is
/// explicit rather than pathname-derived; fdinfo entries include their fd so
/// distinct procfs objects cannot alias merely because their stat category is
/// the same.
pub fn regular_file_object_id(entry: &ProcfsEntry) -> Option<u64> {
    if entry.is_dir() || entry.is_symlink() {
        return None;
    }
    let (pid, kind) = entry_ids(entry);
    let detail = match entry {
        ProcfsEntry::FdInfo(_, fd) => u16::try_from(*fd).ok()?,
        _ => 0,
    };
    Some(((pid as u64) << 24) | ((kind as u64) << 16) | detail as u64)
}

// ── Open handler ────────────────────────────────────────────────────────────

/// Open a procfs entry. Returns the fd number on success.
///
/// - Regular files: generates a refcounted content snapshot
/// - Directories: creates OFD with PROCFS_DIR_HANDLE
/// - Symlinks: returns ELOOP (caller should follow the link)
pub fn procfs_open(
    proc: &mut Process,
    entry: &ProcfsEntry,
    resolved_path: Vec<u8>,
    oflags: u32,
    host: Option<&mut dyn crate::process::HostIO>,
) -> Result<i32, Errno> {
    use crate::ofd::FileType;
    use wasm_posix_shared::fd_flags::{FD_CLOEXEC, FD_CLOFORK};
    use wasm_posix_shared::flags::{
        O_CLOEXEC, O_CLOFORK, O_CREAT, O_DIRECTORY, O_EXCL, O_NOFOLLOW, O_RDWR, O_TRUNC, O_WRONLY,
    };

    // Procfs is read-only
    if oflags & (O_WRONLY | O_RDWR) != 0 {
        return Err(Errno::EACCES);
    }

    let creation_flags =
        O_CREAT | O_EXCL | O_TRUNC | O_CLOEXEC | O_CLOFORK | O_DIRECTORY | O_NOFOLLOW;
    let status_flags = oflags & !creation_flags;
    let mut fd_flags = 0u32;
    if oflags & O_CLOEXEC != 0 {
        fd_flags |= FD_CLOEXEC;
    }
    if oflags & O_CLOFORK != 0 {
        fd_flags |= FD_CLOFORK;
    }

    if entry.is_symlink() {
        // Opening a symlink with O_NOFOLLOW should fail with ELOOP.
        // Otherwise the caller (sys_open) should have followed the link.
        if oflags & O_NOFOLLOW != 0 {
            return Err(Errno::ELOOP);
        }
        // Follow the symlink — let caller handle
        return Err(Errno::ELOOP);
    }

    if entry.is_dir() {
        // Validate that the target pid exists for pid-scoped directories
        if let Some(target_pid) = entry_pid(entry) {
            validate_pid(proc, target_pid)?;
        }
        return proc.open_descriptor(FileType::Directory, status_flags, &resolved_path, fd_flags, |_, description| {
            description.dir_host_handle = PROCFS_DIR_HANDLE;
            Ok(PROCFS_DIR_HANDLE)
        });
    }

    // Regular file: generate one snapshot backing per open file description.
    let object_id = regular_file_object_id(entry).ok_or(Errno::EINVAL)?;
    proc.open_descriptor(FileType::Regular, status_flags, &resolved_path, fd_flags, |proc, description| {
        let content = generate_content(proc, entry, host)?;
        let index = crate::descriptor_backing::with_procfs_bufs(|table| {
            table.try_alloc(crate::descriptor_backing::ProcfsBacking::new(content))
        })?;
        description.file_id = Some(FileId::Kernel { kind: KernelFileKind::ProcFsRegular, object_id });
        Ok(procfs_buf_handle(index))
    })
}

/// Generate content for a procfs regular file entry.
pub(crate) fn generate_content(
    proc: &Process,
    entry: &ProcfsEntry,
    host: Option<&mut dyn crate::process::HostIO>,
) -> Result<crate::IoBuffer<u8>, Errno> {
    match entry {
        ProcfsEntry::Stat(pid)
        | ProcfsEntry::Statm(pid)
        | ProcfsEntry::Status(pid)
        | ProcfsEntry::Cmdline(pid)
        | ProcfsEntry::Comm(pid)
        | ProcfsEntry::Environ(pid)
        | ProcfsEntry::Maps(pid) => {
            validate_pid(proc, *pid)?;
            if *pid == proc.pid {
                match entry {
                    ProcfsEntry::Stat(_) => generate_stat(proc, host),
                    ProcfsEntry::Statm(_) => generate_statm(resident_report(proc, host)),
                    ProcfsEntry::Status(_) => generate_status_with(proc, resident_report(proc, host)),
                    ProcfsEntry::Cmdline(_) => generate_cmdline(proc),
                    ProcfsEntry::Comm(_) => generate_comm(proc),
                    ProcfsEntry::Environ(_) => generate_environ(proc),
                    ProcfsEntry::Maps(_) => generate_maps(proc),
                    _ => unreachable!(),
                }
            } else {
                #[cfg(any(target_arch = "wasm32", target_arch = "wasm64"))]
                {
                    crate::procfs::procfs_generate_for_pid(*pid, entry, host)
                }
                #[cfg(not(any(target_arch = "wasm32", target_arch = "wasm64")))]
                {
                    Err(Errno::ENOENT)
                }
            }
        }
        ProcfsEntry::FdInfo(pid, fd) => {
            validate_pid(proc, *pid)?;
            if *pid == proc.pid {
                generate_fdinfo(proc, *fd)
            } else {
                #[cfg(any(target_arch = "wasm32", target_arch = "wasm64"))]
                {
                    crate::procfs::procfs_generate_for_pid(*pid, entry, host)
                }
                #[cfg(not(any(target_arch = "wasm32", target_arch = "wasm64")))]
                {
                    let _ = (fd, host);
                    Err(Errno::ENOENT)
                }
            }
        }
        ProcfsEntry::Mounts => generate_mounts(false),
        ProcfsEntry::MachineStat => {
            generate_machine_stat(crate::process_table::global_table(), host.ok_or(Errno::EIO)?)
        }
        // Kernel-wide state, not process-scoped: a shared-mapping writeback
        // loss is data corruption in one process that any operator or program
        // may need to see, so there is no pid to validate here.
        ProcfsEntry::KandeloWritebackLosses => {
            crate::writeback_loss::render_writeback_losses()
        }
        ProcfsEntry::KandeloFilesystemMemory => crate::metadata_budget::render_filesystem_memory(),
        ProcfsEntry::KandeloSharedMappingFailures => {
            // Ordinary procfs read allocates the rendered text; recording a
            // failure itself used only fixed kernel-owned numerical state.
            unsafe { crate::memory::global_shared_mapping_table() }.render_failures()
        }
        // Memory groups are kernel-wide state in the group ledger. Budgets
        // and counts are readable by any process, as /proc/<pid>/status is;
        // the member list needs the group's read right.
        ProcfsEntry::KandeloMemgroupsMachine => {
            crate::process_table::global_memory_groups().render_machine()
        }
        ProcfsEntry::KandeloMemgroupStatus(group) => {
            let groups = crate::process_table::global_memory_groups();
            let group = groups.resolve_group(*group)?;
            groups.render_status(group, host)
        }
        ProcfsEntry::KandeloMemgroupProcs(group) => {
            let table = crate::process_table::global_table();
            let group = table.memory_groups_ref().resolve_group(*group)?;
            table.render_memory_group_procs(group, proc)
        }
        ProcfsEntry::MemGroup(pid) => {
            validate_pid(proc, *pid)?;
            let table = crate::process_table::global_table();
            if *pid == proc.pid {
                table.render_process_memory_group(proc)
            } else {
                table.render_process_memory_group(table.get(*pid).ok_or(Errno::ENOENT)?)
            }
        }
        ProcfsEntry::PidMounts(pid) => {
            validate_pid(proc, *pid)?;
            generate_mounts(false)
        }
        ProcfsEntry::PidMountinfo(pid) => {
            validate_pid(proc, *pid)?;
            generate_mounts(true)
        }
        ProcfsEntry::NetTcp(pid) => {
            if let Some(pid) = pid {
                validate_pid(proc, *pid)?;
            }
            generate_net_tcp_header()
        }
        ProcfsEntry::NetUnix(pid) => {
            if let Some(pid) = pid {
                validate_pid(proc, *pid)?;
            }
            generate_net_unix_header()
        }
        ProcfsEntry::NetIfInet6(pid) => {
            if let Some(pid) = pid {
                validate_pid(proc, *pid)?;
            }
            generate_net_if_inet6()
        }
        _ => Err(Errno::ENOENT),
    }
}

/// Validate that a pid is accessible. Self-access always works.
/// Cross-process access delegates to wasm_api helpers.
fn validate_pid(proc: &Process, pid: u32) -> Result<(), Errno> {
    if pid == proc.pid {
        return Ok(());
    }
    // Cross-process: check if pid exists via process table
    #[cfg(any(target_arch = "wasm32", target_arch = "wasm64"))]
    {
        let table = unsafe { &*crate::process_table::GLOBAL_PROCESS_TABLE.0.get() };
        if table.get(pid).is_some_and(|target| target.state != crate::process::ProcessState::Limbo) {
            return Ok(());
        }
    }
    Err(Errno::ENOENT)
}

/// Validate that a parsed procfs entry names an existing process.
///
/// Path parsing alone is not existence: Linux procfs only exposes
/// `/proc/<pid>/...` while that pid has a process-table entry. Callers that
/// service metadata-only operations (stat/access/chdir) must perform the same
/// validation as `procfs_open`, otherwise probes such as
/// `test -r /proc/123/stat` incorrectly succeed for already-reaped pids.
pub fn validate_entry(proc: &Process, entry: &ProcfsEntry) -> Result<(), Errno> {
    if let Some(pid) = entry_pid(entry) {
        validate_pid(proc, pid)?;
    }
    // A group's directory exists exactly while the ledger has the group.
    if let Some(group) = entry_memory_group(entry) {
        crate::process_table::global_memory_groups().resolve_group(group)?;
    }
    if let ProcfsEntry::FdLink(pid, fd) | ProcfsEntry::FdInfo(pid, fd) = entry {
        let exists = if *pid == proc.pid {
            has_open_fd(proc, *fd)
        } else {
            #[cfg(any(target_arch = "wasm32", target_arch = "wasm64"))]
            {
                crate::procfs::procfs_has_fd_for_pid(*pid, *fd)
            }
            #[cfg(not(any(target_arch = "wasm32", target_arch = "wasm64")))]
            {
                false
            }
        };
        if !exists {
            return Err(Errno::ENOENT);
        }
    }
    Ok(())
}

// ── Readlink handler ────────────────────────────────────────────────────────

/// What `/proc/<pid>/exe` reads as: the path the running image was executed
/// through, from the open file the kernel keeps for it (`Process::exe`).
///
/// It used to be `argv[0]`, which is whatever the caller chose to put there
/// (`sh` for a login shell, a bare name for a PATH search) and so named the
/// wrong file, or none. Linux appends ` (deleted)` once the file has no names
/// left; that is reported here where the kernel can see the link count without
/// asking a host (the in-kernel filesystems), and a host-supplied program --
/// which never had a name in the namespace -- carries it from the moment it is
/// attached. `ENOENT` for a process with no executable attached.
fn exe_link_target(proc: &Process) -> Result<crate::IoBuffer<u8>, Errno> {
    let exe = proc.exe.ok_or(Errno::ENOENT)?;
    let ofd = proc.ofd_table.get(exe.0).ok_or(Errno::ENOENT)?;
    let handle = if crate::executable_backing::is_executable_handle(ofd.host_handle) {
        crate::executable_backing::source_handle(ofd.host_handle)?
    } else { ofd.host_handle };
    let unlinked = if crate::rootfs::is_rootfs_file_handle(handle) {
        crate::rootfs::fstat(handle).is_ok_and(|st| st.st_nlink == 0)
    } else if crate::tmpfs::is_tmpfs_file_handle(handle) {
        crate::tmpfs::fstat(handle).is_ok_and(|st| st.st_nlink == 0)
    } else {
        false
    };
    let suffix = if unlinked && !ofd.path.ends_with(EXE_DELETED_SUFFIX) { EXE_DELETED_SUFFIX } else { b"" };
    let length = ofd.path.len().checked_add(suffix.len()).ok_or(Errno::ENOMEM)?;
    let mut target = crate::IoBuffer::try_with_capacity(length)?;
    target.extend_from_slice(&ofd.path);
    target.extend_from_slice(suffix);
    Ok(target)
}

/// Linux's marker on an `exe` link whose file has no names left.
pub const EXE_DELETED_SUFFIX: &[u8] = b" (deleted)";

/// Handle readlink for procfs symlinks.
pub fn procfs_readlink(
    proc: &Process,
    entry: &ProcfsEntry,
    buf: &mut [u8],
) -> Result<usize, Errno> {
    let target = match entry {
        ProcfsEntry::SelfLink => {
            crate::IoBuffer::formatted(format_args!("{}", proc.pid))?
        }
        ProcfsEntry::ThreadSelfLink => {
            crate::IoBuffer::formatted(format_args!("{}/task/{}", proc.pid, proc.pid))?
        }
        ProcfsEntry::FdLink(pid, _)
        | ProcfsEntry::Cwd(pid)
        | ProcfsEntry::Exe(pid)
        | ProcfsEntry::Root_(pid) => {
            if *pid != proc.pid {
                #[cfg(any(target_arch = "wasm32", target_arch = "wasm64"))]
                {
                    return crate::procfs::procfs_readlink_for_pid(*pid, entry, buf)
                        .ok_or(Errno::ENOENT);
                }
                #[cfg(not(any(target_arch = "wasm32", target_arch = "wasm64")))]
                return Err(Errno::ENOENT);
            }
            match entry {
                ProcfsEntry::FdLink(_, fd) => {
                    let fe = proc.fd_table.get(*fd).map_err(|_| Errno::EBADF)?;
                    let ofd = proc.ofd_table.get(fe.ofd_ref.0).ok_or(Errno::EBADF)?;
                    crate::IoBuffer::copy_from(&ofd.path)?
                }
                ProcfsEntry::Cwd(_) => crate::IoBuffer::copy_from(&proc.cwd)?,
                ProcfsEntry::Exe(_) => exe_link_target(proc)?,
                ProcfsEntry::Root_(_) => crate::IoBuffer::copy_from(b"/")?,
                _ => unreachable!(),
            }
        }
        _ => return Err(Errno::EINVAL),
    };

    let n = buf.len().min(target.len());
    buf[..n].copy_from_slice(&target[..n]);
    Ok(n)
}

// ── Directory iteration ─────────────────────────────────────────────────────

/// Write a single linux_dirent64 entry to buf at position pos.
/// Returns the number of bytes written, or 0 if it doesn't fit.
pub fn write_dirent64(
    buf: &mut [u8],
    pos: usize,
    d_ino: u64,
    d_off: i64,
    d_type: u8,
    name: &[u8],
) -> usize {
    let name_len = name.len();
    let Some(reclen_raw) = 19usize
        .checked_add(name_len)
        .and_then(|length| length.checked_add(1))
    else {
        return 0;
    };
    let Some(reclen) = reclen_raw.checked_add(7).map(|length| length & !7) else {
        return 0;
    };
    let Some(end) = pos.checked_add(reclen) else {
        return 0;
    };
    if reclen > u16::MAX as usize || end > buf.len() {
        return 0;
    }
    buf[pos..pos + 8].copy_from_slice(&d_ino.to_le_bytes());
    buf[pos + 8..pos + 16].copy_from_slice(&d_off.to_le_bytes());
    buf[pos + 16..pos + 18].copy_from_slice(&(reclen as u16).to_le_bytes());
    buf[pos + 18] = d_type;
    buf[pos + 19..pos + 19 + name_len].copy_from_slice(name);
    buf[pos + 19 + name_len] = 0;
    // Zero-pad to alignment
    for i in pos + 19 + name_len + 1..pos + reclen {
        buf[i] = 0;
    }
    reclen
}

/// DT_* constants for directory entries.
const DT_DIR: u8 = 4;
const DT_REG: u8 = 8;
const DT_LNK: u8 = 10;

/// Generate directory entries for a procfs directory.
/// `ofd_path` is the directory path, `offset` is the cursor position.
/// Returns (entries_written_bytes, new_offset, exhausted).
pub fn procfs_getdents64(
    proc: &Process,
    ofd_path: &[u8],
    buf: &mut [u8],
    offset: i64,
    pids: &[u32],
) -> Result<(usize, i64, bool), Errno> {
    let entries = dir_entries(proc, ofd_path, pids)?;
    let ino = procfs_ino(0, 0);
    write_virtual_dirents64(buf, offset, ino, ino, &entries)
}

/// Generate procfs directory entries from another process without erasing
/// the distinction between a vanished process and a directory encoding error.
pub fn procfs_getdents64_for_pid(
    table: &crate::process_table::ProcessTable,
    pid: u32,
    ofd_path: &[u8],
    buf: &mut [u8],
    offset: i64,
) -> Result<(usize, i64, bool), Errno> {
    let proc = table.get(pid).ok_or(Errno::ENOENT)?;
    let pids = table.procfs_pids()?;
    procfs_getdents64(proc, ofd_path, buf, offset, &pids)
}

/// Encode one page of a kernel-generated directory.
///
/// The offset is a directory cookie: zero is before `.`, one is before `..`,
/// and two is before the first directory-specific entry. A record advances the
/// cookie only after the complete record is copied. This keeps procfs and
/// devfs aligned on short-buffer, retry, and large-cookie behavior.
pub fn write_virtual_dirents64<Name: AsRef<[u8]>>(
    buf: &mut [u8],
    offset: i64,
    dot_ino: u64,
    dotdot_ino: u64,
    entries: &[(Name, u8, u64)],
) -> Result<(usize, i64, bool), Errno> {
    if offset < 0 {
        return Err(Errno::EINVAL);
    }

    let entry_count = i64::try_from(entries.len()).map_err(|_| Errno::EOVERFLOW)?;
    let end_cookie = entry_count.checked_add(2).ok_or(Errno::EOVERFLOW)?;

    // A caller may seek past the end with any nonnegative i64 cookie. Keep the
    // exact cookie instead of narrowing through usize (which wraps on wasm32).
    if offset >= end_cookie {
        return Ok((0, offset, true));
    }

    let mut pos = 0usize;
    let mut cookie = offset;
    while cookie < end_cookie {
        let (ino, d_type, name) = match cookie {
            0 => (dot_ino, DT_DIR, b".".as_slice()),
            1 => (dotdot_ino, DT_DIR, b"..".as_slice()),
            _ => {
                // cookie is bounded by end_cookie, so this conversion cannot
                // truncate even when the kernel is compiled for wasm32.
                let index = usize::try_from(cookie - 2).map_err(|_| Errno::EOVERFLOW)?;
                let (name, d_type, ino) = &entries[index];
                (*ino, *d_type, name.as_ref())
            }
        };
        let next_cookie = cookie.checked_add(1).ok_or(Errno::EOVERFLOW)?;
        let written = write_dirent64(buf, pos, ino, next_cookie, d_type, name);
        if written == 0 {
            return if pos == 0 {
                Err(Errno::EINVAL)
            } else {
                Ok((pos, cookie, false))
            };
        }
        pos += written;
        cookie = next_cookie;
    }

    Ok((pos, cookie, true))
}

/// Build the list of directory entries for a procfs directory path.
/// Returns (name, d_type, ino) tuples.
pub(crate) type VirtualDirectoryEntries = crate::IoBuffer<(crate::IoBuffer<u8>, u8, u64)>;

pub(crate) fn dir_entries(
    proc: &Process,
    path: &[u8],
    pids: &[u32],
) -> Result<VirtualDirectoryEntries, Errno> {

    let entry = match_procfs(path, proc.pid).ok_or(Errno::ENOENT)?;
    let mut entries = crate::IoBuffer::new();

    match entry {
        ProcfsEntry::Root => {
            // /proc: self (symlink), numeric PIDs (dirs), mounts (file), net (dir)
            entries.try_push((crate::IoBuffer::copy_from(b"mounts")?, DT_REG, procfs_ino(0, 1)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"stat")?, DT_REG, procfs_ino(0, 34)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"self")?, DT_LNK, procfs_ino(0, 2)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"thread-self")?, DT_LNK, procfs_ino(0, 3)))?;
            for &pid in pids {
                let name = crate::IoBuffer::formatted(format_args!("{}", pid))?;
                entries.try_push((name, DT_DIR, procfs_ino(pid, 4)))?;
            }
            entries.try_push((crate::IoBuffer::copy_from(b"net")?, DT_DIR, procfs_ino(0, 19)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"kandelo")?, DT_DIR, procfs_ino(0, 22)))?;
        }
        ProcfsEntry::KandeloDir => {
            entries.try_push((crate::IoBuffer::copy_from(b"writeback_losses")?, DT_REG, procfs_ino(0, 23)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"fs_memory")?, DT_REG, procfs_ino(0, 24)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"shared_mapping_failures")?, DT_REG, procfs_ino(0, 25)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"memgroups")?, DT_DIR, procfs_ino(0, 28)))?;
        }
        ProcfsEntry::KandeloMemgroupsDir => {
            entries.try_push((crate::IoBuffer::copy_from(b"machine")?, DT_REG, procfs_ino(0, 29)))?;
            let groups = crate::process_table::global_memory_groups();
            let mut cursor = 0;
            while let Some(group) = groups.next_group(cursor) {
                cursor = group.as_raw();
                let name = crate::IoBuffer::formatted(format_args!("{}", cursor))?;
                entries.try_push((name, DT_DIR, procfs_ino(cursor, 30)))?;
            }
        }
        ProcfsEntry::KandeloMemgroupDir(group) => {
            crate::process_table::global_memory_groups().resolve_group(group)?;
            entries.try_push((crate::IoBuffer::copy_from(b"status")?, DT_REG, procfs_ino(group, 31)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"procs")?, DT_REG, procfs_ino(group, 32)))?;
        }
        ProcfsEntry::PidDir(pid) => {
            // /proc/<pid>/: fd, fdinfo (dirs), status files, mount tables, cwd/exe/root symlinks
            entries.try_push((crate::IoBuffer::copy_from(b"fd")?, DT_DIR, procfs_ino(pid, 7)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"fdinfo")?, DT_DIR, procfs_ino(pid, 9)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"stat")?, DT_REG, procfs_ino(pid, 11)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"statm")?, DT_REG, procfs_ino(pid, 35)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"status")?, DT_REG, procfs_ino(pid, 12)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"cmdline")?, DT_REG, procfs_ino(pid, 13)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"comm")?, DT_REG, procfs_ino(pid, 26)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"environ")?, DT_REG, procfs_ino(pid, 14)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"maps")?, DT_REG, procfs_ino(pid, 15)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"memgroup")?, DT_REG, procfs_ino(pid, 33)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"mounts")?, DT_REG, procfs_ino(pid, 5)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"mountinfo")?, DT_REG, procfs_ino(pid, 6)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"cwd")?, DT_LNK, procfs_ino(pid, 16)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"exe")?, DT_LNK, procfs_ino(pid, 17)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"root")?, DT_LNK, procfs_ino(pid, 18)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"net")?, DT_DIR, procfs_ino(pid, 19)))?;
        }
        ProcfsEntry::FdDir(pid) => {
            // /proc/<pid>/fd/: one symlink per open fd
            if pid == proc.pid {
                for fd in 0..1024i32 {
                    if proc.fd_table.get(fd).is_ok() {
                        let name = crate::IoBuffer::formatted(format_args!("{}", fd))?;
                        entries.try_push((name, DT_LNK, procfs_ino(pid, 5)))?;
                    }
                }
            }
        }
        ProcfsEntry::FdInfoDir(pid) => {
            // /proc/<pid>/fdinfo/: one file per open fd
            if pid == proc.pid {
                for fd in 0..1024i32 {
                    if proc.fd_table.get(fd).is_ok() {
                        let name = crate::IoBuffer::formatted(format_args!("{}", fd))?;
                        entries.try_push((name, DT_REG, procfs_ino(pid, 7)))?;
                    }
                }
            }
        }
        ProcfsEntry::NetDir(pid) => {
            let ino_pid = pid.unwrap_or(0);
            entries.try_push((crate::IoBuffer::copy_from(b"tcp")?, DT_REG, procfs_ino(ino_pid, 20)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"unix")?, DT_REG, procfs_ino(ino_pid, 21)))?;
            entries.try_push((crate::IoBuffer::copy_from(b"if_inet6")?, DT_REG, procfs_ino(ino_pid, 27)))?;
        }
        _ => return Err(Errno::ENOTDIR),
    }

    Ok(entries)
}

/// Inspect a directory using its target process's live descriptors and the
/// same process-table membership used by guest getdents64.
#[cfg(any(test, target_arch = "wasm32", target_arch = "wasm64"))]
pub(crate) fn directory_entries_for_pid(
    table: &crate::process_table::ProcessTable,
    pid: u32,
    path: &[u8],
) -> Result<VirtualDirectoryEntries, Errno> {
    let proc = table.get(pid).ok_or(Errno::ENOENT)?;
    dir_entries(proc, path, &table.procfs_pids()?)
}

/// Called only under the serialized kernel entry used for host inspection.
#[cfg(any(target_arch = "wasm32", target_arch = "wasm64"))]
pub(crate) fn inspection_directory_entries(
    proc: &Process,
    path: &[u8],
) -> Result<VirtualDirectoryEntries, Errno> {
    let entry = match_procfs(path, proc.pid).ok_or(Errno::ENOENT)?;
    let pid = entry_pid(&entry).unwrap_or(proc.pid);
    // SAFETY: inspection and syscall ingress share the kernel entry gate.
    let table = unsafe { &*crate::process_table::GLOBAL_PROCESS_TABLE.0.get() };
    directory_entries_for_pid(table, pid, path)
}

// ── Helpers ─────────────────────────────────────────────────────────────────

/// Get the process name from argv[0] or thread_name.
fn process_name(proc: &Process) -> &str {
    // Try thread_name first (set by prctl PR_SET_NAME)
    let name_len = proc
        .thread_name
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(wasm_posix_shared::kernel_scratch_wire::PRCTL_NAME_BYTES as usize);
    if name_len > 0 {
        if let Ok(s) = core::str::from_utf8(&proc.thread_name[..name_len]) {
            if !s.is_empty() {
                return s;
            }
        }
    }
    // Fall back to basename of argv[0]
    if let Some(arg0) = proc.argv.first() {
        if let Some(slash) = arg0.iter().rposition(|&b| b == b'/') {
            if let Ok(s) = core::str::from_utf8(&arg0[slash + 1..]) {
                return s;
            }
        }
        if let Ok(s) = core::str::from_utf8(arg0) {
            return s;
        }
    }
    "unknown"
}

/// Count open file descriptors.
fn count_open_fds(fd_table: &crate::fd::FdTable) -> usize {
    let mut count = 0;
    for fd in 0..1024i32 {
        if fd_table.get(fd).is_ok() {
            count += 1;
        }
    }
    count
}

// ── Cross-process helpers (moved from wasm_api.rs; core owns them) ────────────
//
// These read the global process table directly. SAFETY: only called while
// inside kernel_handle_channel, where syscall dispatch is serialized by the
// host.

/// Get all active PIDs from the process table.
pub fn procfs_all_pids() -> Result<crate::IoBuffer<u32>, Errno> {
    let table = unsafe { &*crate::process_table::GLOBAL_PROCESS_TABLE.0.get() };
    table.procfs_pids()
}

/// Generate procfs content for a foreign process (cross-process access).
/// Returns None if the pid doesn't exist or is the current process
/// (caller should use the local Process for self-access).
pub fn procfs_generate_for_pid(
    pid: u32,
    entry: &ProcfsEntry,
    host: Option<&mut dyn crate::process::HostIO>,
) -> Result<crate::IoBuffer<u8>, Errno> {
    let table = unsafe { &*crate::process_table::GLOBAL_PROCESS_TABLE.0.get() };
    let proc = table.get(pid).ok_or(Errno::ENOENT)?;
    match entry {
        ProcfsEntry::Stat(_) => generate_stat(proc, host),
        ProcfsEntry::Statm(_) => generate_statm(resident_report(proc, host)),
        ProcfsEntry::Status(_) => generate_status_with(proc, resident_report(proc, host)),
        ProcfsEntry::Cmdline(_) => generate_cmdline(proc),
        ProcfsEntry::Comm(_) => generate_comm(proc),
        ProcfsEntry::Environ(_) => generate_environ(proc),
        ProcfsEntry::Maps(_) => generate_maps(proc),
        ProcfsEntry::FdInfo(_, fd) => generate_fdinfo(proc, *fd),
        _ => Err(Errno::ENOENT),
    }
}

/// Get the readlink target for a procfs symlink in a foreign process.
pub fn procfs_readlink_for_pid(
    pid: u32,
    entry: &ProcfsEntry,
    buf: &mut [u8],
) -> Option<usize> {
    let table = unsafe { &*crate::process_table::GLOBAL_PROCESS_TABLE.0.get() };
    let proc = table.get(pid)?;
    procfs_readlink(proc, entry, buf).ok()
}

/// Return whether a foreign process owns a complete descriptor/OFD pair.
pub fn procfs_has_fd_for_pid(pid: u32, fd: i32) -> bool {
    let table = unsafe { &*crate::process_table::GLOBAL_PROCESS_TABLE.0.get() };
    table.get(pid).is_some_and(|proc| has_open_fd(proc, fd))
}

/// Return the live OFD metadata exposed by a foreign process's procfs fd link.
pub fn procfs_fstat_for_pid(
    pid: u32,
    fd: i32,
    host: &mut dyn crate::process::HostIO,
) -> Result<WasmStat, Errno> {
    let table = unsafe { &*crate::process_table::GLOBAL_PROCESS_TABLE.0.get() };
    let proc = table.get(pid).ok_or(Errno::ENOENT)?;
    crate::syscalls::procfs_fd_target_stat(proc, host, fd)
}

/// Generate directory entries for a foreign process's procfs directory,
/// reading the current realm's global process table.
pub fn procfs_getdents64_for_current_realm_pid(
    pid: u32,
    ofd_path: &[u8],
    buf: &mut [u8],
    offset: i64,
) -> Result<(usize, i64, bool), Errno> {
    let table = unsafe { &*crate::process_table::GLOBAL_PROCESS_TABLE.0.get() };
    procfs_getdents64_for_pid(table, pid, ofd_path, buf, offset)
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::Credentials;
    use crate::process::Process;

    fn dirent_len(name: &[u8]) -> usize {
        (19 + name.len() + 1 + 7) & !7
    }

    fn decode_dirents(buf: &[u8]) -> Vec<(Vec<u8>, i64)> {
        let mut entries = Vec::new();
        let mut pos = 0usize;
        while pos < buf.len() {
            assert!(buf.len() - pos >= 19, "truncated dirent header at {pos}");
            let d_off = i64::from_le_bytes(buf[pos + 8..pos + 16].try_into().unwrap());
            let reclen = u16::from_le_bytes(buf[pos + 16..pos + 18].try_into().unwrap()) as usize;
            assert!(reclen >= 20, "invalid dirent record length {reclen}");
            assert!(pos + reclen <= buf.len(), "dirent extends past result");
            let name_start = pos + 19;
            let name_end = buf[name_start..pos + reclen]
                .iter()
                .position(|byte| *byte == 0)
                .map(|end| name_start + end)
                .expect("dirent name is not NUL-terminated");
            entries.push((buf[name_start..name_end].to_vec(), d_off));
            pos += reclen;
        }
        entries
    }

    #[test]
    fn foreign_procfs_directory_preserves_specific_errors() {
        let mut table = crate::process_table::ProcessTable::new();
        let pid = table.create_process().unwrap();
        assert_eq!(pid, 100);

        assert_eq!(
            procfs_getdents64_for_pid(&table, pid, b"/proc/100/fd", &mut [], 0),
            Err(Errno::EINVAL),
        );
        assert_eq!(
            procfs_getdents64_for_pid(&table, pid + 1, b"/proc/101/fd", &mut [], 0),
            Err(Errno::ENOENT),
        );
    }

    #[test]
    fn inspection_entries_use_target_process_and_live_membership() {
        let mut table = crate::process_table::ProcessTable::new();
        table.ensure_init().unwrap();
        let pid = table.create_process().unwrap();
        let root = directory_entries_for_pid(&table, 1, b"/proc").unwrap();
        assert!(root.iter().any(|(name, _, _)| name == b"100"));
        assert!(
            directory_entries_for_pid(&table, 1, b"/proc/1/fd")
                .unwrap()
                .is_empty()
        );
        let fd_names = directory_entries_for_pid(&table, pid, b"/proc/100/fd").unwrap();
        assert_eq!(
            fd_names
                .iter()
                .map(|(name, _, _)| name.as_slice())
                .collect::<Vec<_>>(),
            [b"0", b"1", b"2"]
        );
        assert_eq!(
            directory_entries_for_pid(&table, pid + 1, b"/proc/101/fd"),
            Err(Errno::ENOENT)
        );
        assert_eq!(
            directory_entries_for_pid(&table, pid, b"/proc/100/status"),
            Err(Errno::ENOTDIR)
        );
    }

    #[test]
    fn test_match_procfs_root() {
        assert_eq!(match_procfs(b"/proc", 1), Some(ProcfsEntry::Root));
        assert_eq!(match_procfs(b"/proc/", 1), Some(ProcfsEntry::Root));
    }

    #[test]
    fn test_match_procfs_self() {
        assert_eq!(match_procfs(b"/proc/self", 1), Some(ProcfsEntry::SelfLink));
        assert_eq!(
            match_procfs(b"/proc/self/stat", 42),
            Some(ProcfsEntry::Stat(42))
        );
        assert_eq!(
            match_procfs(b"/proc/self/mounts", 42),
            Some(ProcfsEntry::PidMounts(42))
        );
        assert_eq!(
            match_procfs(b"/proc/self/mountinfo", 42),
            Some(ProcfsEntry::PidMountinfo(42))
        );
        assert_eq!(
            match_procfs(b"/proc/self/fd/3", 5),
            Some(ProcfsEntry::FdLink(5, 3))
        );
    }

    #[test]
    fn test_match_procfs_pid() {
        assert_eq!(match_procfs(b"/proc/1", 1), Some(ProcfsEntry::PidDir(1)));
        assert_eq!(
            match_procfs(b"/proc/42/stat", 1),
            Some(ProcfsEntry::Stat(42))
        );
        assert_eq!(
            match_procfs(b"/proc/42/status", 1),
            Some(ProcfsEntry::Status(42))
        );
        assert_eq!(
            match_procfs(b"/proc/42/cmdline", 1),
            Some(ProcfsEntry::Cmdline(42))
        );
        assert_eq!(
            match_procfs(b"/proc/42/environ", 1),
            Some(ProcfsEntry::Environ(42))
        );
        assert_eq!(
            match_procfs(b"/proc/42/maps", 1),
            Some(ProcfsEntry::Maps(42))
        );
        assert_eq!(
            match_procfs(b"/proc/42/mounts", 1),
            Some(ProcfsEntry::PidMounts(42))
        );
        assert_eq!(
            match_procfs(b"/proc/42/mountinfo", 1),
            Some(ProcfsEntry::PidMountinfo(42))
        );
        assert_eq!(match_procfs(b"/proc/42/cwd", 1), Some(ProcfsEntry::Cwd(42)));
        assert_eq!(match_procfs(b"/proc/42/exe", 1), Some(ProcfsEntry::Exe(42)));
        assert_eq!(
            match_procfs(b"/proc/42/fd", 1),
            Some(ProcfsEntry::FdDir(42))
        );
        assert_eq!(
            match_procfs(b"/proc/42/fd/7", 1),
            Some(ProcfsEntry::FdLink(42, 7))
        );
        assert_eq!(
            match_procfs(b"/proc/42/fdinfo", 1),
            Some(ProcfsEntry::FdInfoDir(42))
        );
        assert_eq!(
            match_procfs(b"/proc/42/fdinfo/7", 1),
            Some(ProcfsEntry::FdInfo(42, 7))
        );
    }

    #[test]
    fn test_match_procfs_net() {
        assert_eq!(match_procfs(b"/proc/mounts", 1), Some(ProcfsEntry::Mounts));
        assert_eq!(
            match_procfs(b"/proc/net", 1),
            Some(ProcfsEntry::NetDir(None))
        );
        assert_eq!(
            match_procfs(b"/proc/net/tcp", 1),
            Some(ProcfsEntry::NetTcp(None))
        );
        assert_eq!(
            match_procfs(b"/proc/net/unix", 1),
            Some(ProcfsEntry::NetUnix(None))
        );
        assert_eq!(
            match_procfs(b"/proc/42/net", 1),
            Some(ProcfsEntry::NetDir(Some(42)))
        );
        assert_eq!(
            match_procfs(b"/proc/42/net/tcp", 1),
            Some(ProcfsEntry::NetTcp(Some(42)))
        );
        assert_eq!(
            match_procfs(b"/proc/net/if_inet6", 1),
            Some(ProcfsEntry::NetIfInet6(None))
        );
        assert_eq!(
            match_procfs(b"/proc/self/net/if_inet6", 1),
            Some(ProcfsEntry::NetIfInet6(Some(1)))
        );
    }

    #[test]
    fn test_entry_pid_distinguishes_global_entries_from_pid_zero() {
        assert_eq!(entry_pid(&ProcfsEntry::NetDir(None)), None);
        assert_eq!(entry_pid(&ProcfsEntry::PidDir(0)), Some(0));
        assert_eq!(entry_pid(&ProcfsEntry::NetDir(Some(0))), Some(0));
    }

    #[test]
    fn test_match_procfs_no_match() {
        assert_eq!(match_procfs(b"/etc/passwd", 1), None);
        assert_eq!(match_procfs(b"/proc/selfxyz", 1), None);
        assert_eq!(match_procfs(b"/proc/42/nonexistent", 1), None);
    }

    #[test]
    fn test_generate_stat() {
        let mut proc = Process::new(42);
        proc.ppid = 1;
        proc.pgid = 42;
        proc.sid = 1;
        proc.nice = 5;
        proc.argv.try_push(&b"test_program".to_vec()).unwrap();

        let stat = generate_stat(&proc, None).unwrap();
        let stat_str = core::str::from_utf8(&stat).unwrap();
        assert!(stat_str.starts_with("42 (test_program) R 1 42 1"));
        let after_comm = stat_str.split(") ").nth(1).unwrap();
        let mut fields = after_comm.split_whitespace();
        assert_eq!(fields.nth(15).unwrap(), "25"); // field 18: scheduler priority
        assert_eq!(fields.next().unwrap(), "5"); // field 19: nice value
    }

    #[test]
    fn stat_reports_cpu_time_and_thread_count() {
        let mut host = crate::syscalls::tests::MockHostIO::new();
        host.task_cpu.insert((42, 42), (1_500_000_000, 500_000_000));
        let mut proc = Process::new(42);
        proc.argv.try_push(&b"busy".to_vec()).unwrap();
        proc.cpu.gone = crate::cpu_time::CpuTime::new(1_000_000_000, 0);
        proc.cpu.children = crate::cpu_time::CpuTime::new(30_000_000, 40_000_000);
        let stat = generate_stat(&proc, Some(&mut host)).unwrap();
        let text = core::str::from_utf8(&stat).unwrap();
        let fields: Vec<&str> = text.split_whitespace().collect();
        assert_eq!(fields.len(), 52);
        assert_eq!(fields[13..17], ["250", "50", "3", "4"]);
        assert_eq!(fields[19], "1");
    }

    #[test]
    fn statm_reports_the_measured_sizes_in_pages() {
        let report = ResidentReport { virtual_pages: 5, resident_pages: 3 };
        assert_eq!(&generate_statm(Ok(report)).unwrap()[..], b"5 3 0 0 0 0 0\n");
        assert_eq!(generate_statm(Err(Errno::EAGAIN)).unwrap_err(), Errno::EAGAIN);
    }

    /// The idle time is what the processors had and no process used, and a
    /// process that leaves the table keeps its share of the total.
    #[test]
    fn machine_stat_adds_up_live_and_removed_processes() {
        let mut host = crate::syscalls::tests::MockHostIO::new();
        let mut table = crate::process_table::ProcessTable::new();
        let pid = table.create_process().unwrap();
        host.task_cpu.insert((pid, pid), (2_000_000_000, 1_000_000_000));
        assert_eq!(table.machine_cpu(&mut host).unwrap(), crate::cpu_time::CpuTime::new(2_000_000_000, 1_000_000_000));
        let stat = generate_machine_stat(&table, &mut host).unwrap();
        let text = core::str::from_utf8(&stat).unwrap();
        assert!(text.starts_with("cpu  200 0 100 "), "{text}");
        assert!(text.contains("\nbtime "), "{text}");
        crate::cpu_time::fold_all_threads(table.get_mut(pid).unwrap(), &mut host);
        host.task_cpu.clear();
        table.remove_process(pid);
        assert_eq!(table.machine_cpu(&mut host).unwrap(), crate::cpu_time::CpuTime::new(2_000_000_000, 1_000_000_000));
    }

    // Each listed /proc entry has its own inode, and readdir reports the
    // inode stat gives the same path. Entry type ids are hand-numbered, so a
    // reused id would make two files look like hard links of one object.
    #[test]
    fn procfs_listed_entries_have_distinct_inodes_matching_stat() {
        let proc = Process::new(1);
        let mut seen = alloc::collections::BTreeMap::new();
        for dir in [&b"/proc/1"[..], b"/proc/1/net", b"/proc/net", b"/proc/kandelo"] {
            for (name, _, d_ino) in dir_entries(&proc, dir, &[1]).unwrap().iter() {
                let mut path = dir.to_vec();
                path.push(b'/');
                path.extend_from_slice(name.as_slice());
                let entry = match_procfs(&path, 1).unwrap();
                assert_eq!(procfs_stat(&proc, &entry, 0, false).st_ino, *d_ino, "{:?}", entry);
                if let Some(previous) = seen.insert(*d_ino, path.clone()) {
                    panic!(
                        "{} and {} share inode {:#x}",
                        alloc::string::String::from_utf8_lossy(&previous),
                        alloc::string::String::from_utf8_lossy(&path),
                        d_ino
                    );
                }
            }
        }
    }

    // /proc/PID/comm: Linux's task name and a newline, at most 15 bytes.
    #[test]
    fn comm_names_the_exec_path_prctl_name_or_argv0() {
        assert_eq!(match_procfs(b"/proc/42/comm", 1), Some(ProcfsEntry::Comm(42)));
        let mut proc = Process::new(42);
        proc.argv.try_push(&b"/usr/bin/test_program".to_vec()).unwrap();
        assert_eq!(&generate_comm(&proc).unwrap()[..], b"test_program\n");
        proc.thread_name = comm_for_exec_path(b"/usr/libexec/a-very-long-program-name");
        assert_eq!(&generate_comm(&proc).unwrap()[..], b"a-very-long-pro\n");
        assert_eq!(&comm_for_exec_path(b"ffplay")[..7], b"ffplay\0");
        sys_prctl_name(&mut proc, b"worker\0");
        assert_eq!(&generate_comm(&proc).unwrap()[..], b"worker\n");
        proc.argv = crate::process::ProcessStrings::copy_from(&[b"x".repeat(40).as_slice()]).unwrap();
        proc.thread_name = [0; 16];
        assert_eq!(generate_comm(&proc).unwrap().len(), 16);
    }

    fn sys_prctl_name(proc: &mut Process, name: &[u8]) {
        let mut buf = [0u8; 16];
        buf[..name.len()].copy_from_slice(name);
        crate::syscalls::sys_prctl(proc, wasm_posix_shared::prctl::PR_SET_NAME, 0, &mut buf).unwrap();
    }

    #[test]
    fn test_generate_status() {
        let mut proc = Process::new(1);
        proc.argv.try_push(&b"init".to_vec()).unwrap();
        proc.umask = 0o022;
        proc.signals.raise(2);
        proc.main_thread_signals.raise(25);

        let status = generate_status(&proc).unwrap();
        let status_str = core::str::from_utf8(&status).unwrap();
        assert!(status_str.contains("Name:\tinit\n"));
        assert!(status_str.contains("Pid:\t1\n"));
        assert!(status_str.contains("Umask:\t0022\n"));
        assert!(status_str.contains("SigPnd:\t0000000001000002\n"));
        // An ordinary process has no guest page table, so no resident frames;
        // its size is what lies below the break, and its mappings above.
        let size = ordinary_pages(&proc) * 64;
        assert!(size > 0);
        assert!(status_str.contains(&alloc::format!("VmSize:\t{size} kB\n")));
        assert!(status_str.contains("VmRSS:\t0 kB\n"));
        assert!(!status_str.contains("unavailable"));

        proc.state = crate::process::ProcessState::Exited;
        let zombie = generate_status(&proc).unwrap();
        let zombie = core::str::from_utf8(&zombie).unwrap();
        assert!(zombie.contains("VmRSS:\t0 kB\n"));
        assert!(zombie.contains("VmSize:\t0 kB\n"));

        let measured = generate_status_with(&proc, Ok(ResidentReport { virtual_pages: 5, resident_pages: 3 })).unwrap();
        let measured = core::str::from_utf8(&measured).unwrap();
        assert!(measured.contains("VmSize:\t320 kB\n"));
        assert!(measured.contains("VmRSS:\t192 kB\n"));
        assert_eq!(generate_status_with(&proc, Err(Errno::EAGAIN)).unwrap_err(), Errno::EAGAIN);
        assert_eq!(generate_status_with(&proc, Err(Errno::EIO)).unwrap_err(), Errno::EIO);
    }

    #[test]
    fn credentials_process_inspection_reports_saved_ids_and_ordered_groups() {
        let mut proc = Process::new(41);
        proc.install_credentials(Credentials {
            ruid: 1000,
            euid: 2000,
            suid: 3000,
            rgid: 4000,
            egid: 5000,
            sgid: 6000,
            supplementary_groups: crate::credentials::SupplementaryGroups::copy_from(&[7000, 8000, 7000]).unwrap(),
        });

        let status = generate_status(&proc).unwrap();
        let status = core::str::from_utf8(&status).unwrap();
        assert!(status.contains("Uid:\t1000\t2000\t3000\t2000\n"));
        assert!(status.contains("Gid:\t4000\t5000\t6000\t5000\n"));
        assert!(status.contains("Groups:\t7000 8000 7000\n"));
    }

    #[test]
    fn stopped_process_uses_linux_t_state_in_stat_and_status() {
        let mut proc = Process::new(44);
        proc.argv.try_push(&b"sleeping".to_vec()).unwrap();
        proc.state = crate::process::ProcessState::Stopped;

        let stat = generate_stat(&proc, None).unwrap();
        let stat = core::str::from_utf8(&stat).unwrap();
        assert!(stat.starts_with("44 (sleeping) T "));

        let status = generate_status(&proc).unwrap();
        let status = core::str::from_utf8(&status).unwrap();
        assert!(status.contains("State:\tT (stopped)\n"));
    }

    #[test]
    fn test_generate_mounts_content() {
        let proc = Process::new(1);
        let mounts = generate_content(&proc, &ProcfsEntry::Mounts, None).unwrap();
        let mounts_str = core::str::from_utf8(&mounts).unwrap();
        assert!(mounts_str.contains("kandelo-root / kandelo-vfs rw"));
        assert!(mounts_str.contains("proc /proc proc rw,nosuid,nodev,noexec 0 0"));
        assert!(mounts_str.contains("devfs /dev devfs rw,nosuid 0 0"));
        assert!(mounts_str.contains("sysfs /sys sysfs ro,nosuid,nodev,noexec 0 0"));

        for path in ["/tmp", "/run", "/dev/shm"] {
            assert!(mounts_str.contains(&alloc::format!("tmpfs {path} tmpfs rw,nosuid 0 0\n")));
        }
        assert!(mounts_str.contains("kandelo-exchange /run/kandelo/exchange kandelo-exchange rw,nosuid 0 0\n"));
        assert_eq!(mounts_str.lines().count(), 8);

        let mountinfo = generate_content(&proc, &ProcfsEntry::PidMountinfo(1), None).unwrap();
        let mountinfo_str = core::str::from_utf8(&mountinfo).unwrap();
        assert!(mountinfo_str.contains(" - kandelo-vfs kandelo-root "));
        assert!(mountinfo_str.starts_with("1 0 0:471040 / / rw"));
        assert!(mountinfo_str.contains("2 1 0:80 / /proc "));
        assert!(mountinfo_str.contains("3 1 0:5 / /dev "));
        assert!(mountinfo_str.contains("4 1 0:82 / /sys "));
        for (index, (path, dev, _)) in crate::tmpfs::mounts().enumerate() {
            let line = mountinfo_str.lines().find(|line|
                line.split_whitespace().nth(4).unwrap().as_bytes() == path).unwrap();
            let fields: Vec<_> = line.split_whitespace().collect();
            assert_eq!(fields[0].parse::<usize>().unwrap(), 5 + index);
            let (major, minor) = fields[2].split_once(':').unwrap();
            let major: u64 = major.parse().unwrap();
            let minor: u64 = minor.parse().unwrap();
            let device = ((major & 0xfffff000) << 32) | ((major & 0xfff) << 8)
                | ((minor & 0xffffff00) << 12) | (minor & 0xff);
            assert_eq!(device, dev);
        }
        assert!(mountinfo_str.contains("7 3 0:475140 / /dev/shm "));
        assert!(mountinfo_str.contains("8 6 0:475141 / /run/kandelo/exchange "));
        assert!(mountinfo_str.contains(" - proc proc "));
        assert!(mountinfo_str.contains(" - devfs devfs "));
        assert!(mountinfo_str.contains(" /sys ro,nosuid,nodev,noexec - sysfs sysfs ro\n"));
    }

    #[test]
    fn test_generate_cmdline() {
        let mut proc = Process::new(1);
        proc.argv.try_push(&b"/bin/sh".to_vec()).unwrap();
        proc.argv.try_push(&b"-c".to_vec()).unwrap();
        proc.argv.try_push(&b"echo hello".to_vec()).unwrap();

        let cmdline = generate_cmdline(&proc).unwrap();
        // Should be null-separated
        assert_eq!(cmdline, b"/bin/sh\0-c\0echo hello\0");
    }

    #[test]
    fn test_generate_environ() {
        let mut proc = Process::new(1);
        proc.environ.try_push(&b"HOME=/root".to_vec()).unwrap();
        proc.environ.try_push(&b"PATH=/usr/bin".to_vec()).unwrap();

        let environ = generate_environ(&proc).unwrap();
        assert_eq!(environ, b"HOME=/root\0PATH=/usr/bin\0");
    }

    #[test]
    fn test_procfs_stat_dir() {
        let proc = Process::new(1);
        let entry = ProcfsEntry::Root;
        let st = procfs_stat(&proc, &entry, 0, true);
        assert_eq!(st.st_mode, S_IFDIR | 0o555);
        assert_eq!(st.st_dev, 0x50);
    }

    #[test]
    fn test_procfs_stat_symlink_nofollow() {
        let proc = Process::new(1);
        let entry = ProcfsEntry::SelfLink;
        let st = procfs_stat(&proc, &entry, 0, false);
        assert_eq!(st.st_mode, S_IFLNK | 0o777);
    }

    #[test]
    fn test_procfs_stat_regular() {
        let proc = Process::new(1);
        let entry = ProcfsEntry::Stat(1);
        let st = procfs_stat(&proc, &entry, 100, true);
        assert_eq!(st.st_mode, S_IFREG | 0o444);
        assert_eq!(st.st_size, 100);
    }

    #[test]
    fn process_entries_belong_to_the_process_and_machine_entries_to_root() {
        let mut proc = Process::new(7);
        proc.install_credentials(Credentials::from_ids(1000, 100));
        for entry in [
            ProcfsEntry::PidDir(7),
            ProcfsEntry::Stat(7),
            ProcfsEntry::Exe(7),
        ] {
            let st = procfs_stat(&proc, &entry, 0, false);
            assert_eq!((st.st_uid, st.st_gid), (1000, 100), "{entry:?}");
        }
        for entry in [ProcfsEntry::Root, ProcfsEntry::SelfLink, ProcfsEntry::MachineStat] {
            let st = procfs_stat(&proc, &entry, 0, false);
            assert_eq!((st.st_uid, st.st_gid), (0, 0), "{entry:?}");
        }
    }

    #[test]
    fn test_write_dirent64() {
        let mut buf = [0u8; 256];
        let n = write_dirent64(&mut buf, 0, 42, 1, DT_DIR, b"test");
        assert!(n > 0);
        assert_eq!(n % 8, 0); // 8-byte aligned
        // Check d_ino
        assert_eq!(u64::from_le_bytes(buf[0..8].try_into().unwrap()), 42);
        // Check d_off
        assert_eq!(i64::from_le_bytes(buf[8..16].try_into().unwrap()), 1);
        // Check d_type
        assert_eq!(buf[18], DT_DIR);
        // Check name
        assert_eq!(&buf[19..23], b"test");
        assert_eq!(buf[23], 0); // NUL terminator
    }

    #[test]
    fn procfs_getdents64_retries_one_byte_short_synthetic_entry_at_exact_cookie() {
        let proc = Process::new(1);
        let dot_len = dirent_len(b".");
        let mut too_short = vec![0u8; dot_len - 1];

        assert_eq!(
            procfs_getdents64(&proc, b"/proc", &mut too_short, 0, &[1]),
            Err(Errno::EINVAL)
        );

        let mut exact = vec![0u8; dot_len];
        let (bytes, cookie, exhausted) =
            procfs_getdents64(&proc, b"/proc", &mut exact, 0, &[1]).unwrap();
        assert_eq!(bytes, dot_len);
        assert_eq!(cookie, 1);
        assert!(!exhausted);
        assert_eq!(decode_dirents(&exact[..bytes]), vec![(b".".to_vec(), 1)]);

        // The same rule applies after a prior record has advanced the cookie:
        // a fresh call that cannot fit `..` must not report a zero-byte success.
        let dotdot_len = dirent_len(b"..");
        let mut too_short = vec![0u8; dotdot_len - 1];
        assert_eq!(
            procfs_getdents64(&proc, b"/proc", &mut too_short, cookie, &[1]),
            Err(Errno::EINVAL)
        );

        let mut exact = vec![0u8; dotdot_len];
        let (bytes, cookie, exhausted) =
            procfs_getdents64(&proc, b"/proc", &mut exact, cookie, &[1]).unwrap();
        assert_eq!(bytes, dotdot_len);
        assert_eq!(cookie, 2);
        assert!(!exhausted);
        assert_eq!(decode_dirents(&exact[..bytes]), vec![(b"..".to_vec(), 2)]);
    }

    #[test]
    fn procfs_getdents64_retries_one_byte_short_real_entry_at_exact_cookie() {
        let proc = Process::new(1);
        let mounts_len = dirent_len(b"mounts");
        let mut too_short = vec![0u8; mounts_len - 1];

        assert_eq!(
            procfs_getdents64(&proc, b"/proc", &mut too_short, 2, &[1]),
            Err(Errno::EINVAL)
        );

        let mut exact = vec![0u8; mounts_len];
        let (bytes, cookie, exhausted) =
            procfs_getdents64(&proc, b"/proc", &mut exact, 2, &[1]).unwrap();
        assert_eq!(bytes, mounts_len);
        assert_eq!(cookie, 3);
        assert!(!exhausted);
        assert_eq!(
            decode_dirents(&exact[..bytes]),
            vec![(b"mounts".to_vec(), 3)]
        );
    }

    #[test]
    fn procfs_getdents64_returns_a_short_prefix_and_resumes_without_loss() {
        let proc = Process::new(1);
        let pids = [1];
        let mut full_buf = [0u8; 4096];
        let (full_bytes, end_cookie, exhausted) =
            procfs_getdents64(&proc, b"/proc", &mut full_buf, 0, &pids).unwrap();
        assert!(exhausted);
        let expected = decode_dirents(&full_buf[..full_bytes]);

        // Fit `.`, `..`, and `mounts`, then leave the buffer one byte short
        // of `self`. The three complete records must be returned immediately.
        let prefix_len = dirent_len(b".") + dirent_len(b"..") + dirent_len(b"mounts");
        let mut prefix_buf = vec![0u8; prefix_len + dirent_len(b"self") - 1];
        let (prefix_bytes, resume_cookie, exhausted) =
            procfs_getdents64(&proc, b"/proc", &mut prefix_buf, 0, &pids).unwrap();
        assert_eq!(prefix_bytes, prefix_len);
        assert_eq!(resume_cookie, 3);
        assert!(!exhausted);

        let mut suffix_buf = [0u8; 4096];
        let (suffix_bytes, resumed_end, exhausted) =
            procfs_getdents64(&proc, b"/proc", &mut suffix_buf, resume_cookie, &pids).unwrap();
        assert!(exhausted);
        assert_eq!(resumed_end, end_cookie);

        let mut resumed = decode_dirents(&prefix_buf[..prefix_bytes]);
        resumed.extend(decode_dirents(&suffix_buf[..suffix_bytes]));
        assert_eq!(resumed, expected);
        assert_eq!(
            resumed.iter().map(|(_, d_off)| *d_off).collect::<Vec<_>>(),
            (1..=end_cookie).collect::<Vec<_>>()
        );
    }

    #[test]
    fn procfs_getdents64_exact_last_entry_and_eof_preserve_cookies() {
        let proc = Process::new(1);
        let pids = [1];
        let entries = dir_entries(&proc, b"/proc", &pids).unwrap();
        let end_cookie = i64::try_from(entries.len()).unwrap() + 2;
        let last_name = entries.last().unwrap().0.as_slice().to_vec();
        let mut exact = vec![0u8; dirent_len(&last_name)];

        let (bytes, cookie, exhausted) =
            procfs_getdents64(&proc, b"/proc", &mut exact, end_cookie - 1, &pids).unwrap();
        assert_eq!(bytes, exact.len());
        assert_eq!(cookie, end_cookie);
        assert!(exhausted);
        assert_eq!(
            decode_dirents(&exact[..bytes]),
            vec![(last_name, end_cookie)]
        );

        let mut empty = [];
        assert_eq!(
            procfs_getdents64(&proc, b"/proc", &mut empty, end_cookie, &pids),
            Ok((0, end_cookie, true))
        );
        assert_eq!(
            procfs_getdents64(&proc, b"/proc", &mut empty, i64::MAX, &pids),
            Ok((0, i64::MAX, true))
        );
        assert_eq!(
            procfs_getdents64(&proc, b"/proc", &mut empty, -1, &pids),
            Err(Errno::EINVAL)
        );
    }

    #[test]
    fn snapshot_generators_refuse_before_publication_and_release_partial_formatting() {
        let mut proc = Process::new(81_120);
        proc.argv.try_push(&b"/bin/test".to_vec()).unwrap();
        proc.argv.try_push(&b"argument".to_vec()).unwrap();
        proc.environ.try_push(&b"ENV=value".to_vec()).unwrap();
        let generators: [fn(&Process) -> Result<crate::IoBuffer<u8>, Errno>; 4] =
            [|proc| generate_stat(proc, None), generate_status, generate_cmdline, generate_environ];
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        for generator in generators {
            {
                let _limit = crate::io_buffer::test_budget(baseline);
                assert!(matches!(generator(&proc), Err(Errno::ENOMEM)));
                assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
            }
            let bytes = generator(&proc).unwrap();
            assert!(!bytes.is_empty());
            drop(bytes);
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
        }
        let prepared = proc.prepare_descriptor(crate::ofd::FileType::Regular, 0, b"/proc/81120/stat").unwrap();
        let held = crate::io_buffer::IO_MEMORY.usage().0;
        proc.cancel_descriptor(prepared);
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        {
            let _limit = crate::io_buffer::test_budget(held);
            assert_eq!(procfs_open(&mut proc, &ProcfsEntry::Stat(81_120), b"/proc/81120/stat".to_vec(), 0, None), Err(Errno::ENOMEM));
            assert_eq!(proc.fd_table.iter().count(), 3);
            assert_eq!(proc.ofd_table.iter().count(), 3);
            assert_eq!(proc.ofd_table.reserved_count(), 0);
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
        }
        let fd = procfs_open(&mut proc, &ProcfsEntry::Stat(81_120), b"/proc/81120/stat".to_vec(), 0, None).unwrap();
        let mut host = crate::process::test_host::NoopHost;
        crate::syscalls::sys_close(&mut proc, &mut host, fd).unwrap();
    }

    #[test]
    fn test_procfs_open_read_stat() {
        let mut proc = Process::new(1);
        proc.argv.try_push(&b"test".to_vec()).unwrap();

        let entry = ProcfsEntry::Stat(1);
        let fd = procfs_open(&mut proc, &entry, b"/proc/1/stat".to_vec(), 0, None).unwrap();
        assert!(fd >= 0);

        // Verify OFD has procfs buf handle
        let fe = proc.fd_table.get(fd).unwrap();
        let ofd = proc.ofd_table.get(fe.ofd_ref.0).unwrap();
        assert!(is_procfs_buf_handle(ofd.host_handle));
        assert!(crate::descriptor_backing::with_procfs_bufs(|table| table
            .get(procfs_buf_idx(ofd.host_handle))
            .is_some_and(|backing| !backing.data.is_empty())));
        crate::descriptor_backing::release_for_ofd(ofd.file_type, ofd.host_handle);
    }

    #[test]
    fn test_procfs_readlink_self() {
        let proc = Process::new(42);
        let entry = ProcfsEntry::SelfLink;
        let mut buf = [0u8; 64];
        let n = procfs_readlink(&proc, &entry, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"42");
    }

    #[test]
    fn test_procfs_readlink_cwd() {
        let proc = Process::new(1);
        let entry = ProcfsEntry::Cwd(1);
        let mut buf = [0u8; 64];
        let n = procfs_readlink(&proc, &entry, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"/");
    }

    #[test]
    fn test_procfs_getdents64_root() {
        let proc = Process::new(1);
        let pids = vec![1u32];
        let mut buf = [0u8; 4096];
        let (bytes, offset, exhausted) =
            procfs_getdents64(&proc, b"/proc", &mut buf, 0, &pids).unwrap();
        assert!(bytes > 0);
        assert!(exhausted);
        // Should have: . , .. , mounts, stat, self, thread-self, 1, net,
        // kandelo = 9 entries
        assert_eq!(offset, 9);
    }

    #[test]
    fn test_procfs_getdents64_pid_dir() {
        let proc = Process::new(1);
        let mut buf = [0u8; 4096];
        let (bytes, offset, exhausted) =
            procfs_getdents64(&proc, b"/proc/1", &mut buf, 0, &[1]).unwrap();
        assert!(bytes > 0);
        assert!(exhausted);
        // . , .. , fd, fdinfo, stat, statm, status, cmdline, comm, environ,
        // maps, memgroup, mounts, mountinfo, cwd, exe, root, net = 18
        assert_eq!(offset, 18);
    }

    #[test]
    fn test_procfs_getdents64_fd_dir() {
        let proc = Process::new(1);
        // Process::new pre-opens fds 0, 1, 2
        let mut buf = [0u8; 4096];
        let (bytes, offset, exhausted) =
            procfs_getdents64(&proc, b"/proc/1/fd", &mut buf, 0, &[1]).unwrap();
        assert!(bytes > 0);
        assert!(exhausted);
        // . , .. , 0, 1, 2 = 5
        assert_eq!(offset, 5);
    }

    #[test]
    fn test_is_procfs_buf_handle() {
        assert!(is_procfs_buf_handle(-200));
        assert!(is_procfs_buf_handle(-201));
        assert!(!is_procfs_buf_handle(-100));
        assert!(!is_procfs_buf_handle(-1));
        assert!(!is_procfs_buf_handle(0));
    }

    #[test]
    fn test_procfs_buf_handle_roundtrip() {
        for idx in 0..10 {
            let h = procfs_buf_handle(idx);
            assert!(is_procfs_buf_handle(h));
            assert_eq!(procfs_buf_idx(h), idx);
        }
    }

    // -- Kandelo kernel state ------------------------------------------------

    #[test]
    fn kandelo_writeback_losses_resolves_as_a_regular_file() {
        assert_eq!(
            match_procfs(b"/proc/kandelo", 1),
            Some(ProcfsEntry::KandeloDir)
        );
        assert_eq!(
            match_procfs(b"/proc/kandelo/", 1),
            Some(ProcfsEntry::KandeloDir)
        );
        let entry = match_procfs(b"/proc/kandelo/writeback_losses", 1)
            .expect("the writeback-loss record must be a resolvable path");
        assert_eq!(entry, ProcfsEntry::KandeloWritebackLosses);
        assert!(!entry.is_dir());
        assert!(!entry.is_symlink());
        // Kernel-wide state: not scoped to, and not gated on, any pid.
        assert_eq!(entry_pid(&entry), None);
    }

    #[test]
    fn memory_group_paths_resolve_by_group_id() {
        assert_eq!(match_procfs(b"/proc/kandelo/memgroups", 1), Some(ProcfsEntry::KandeloMemgroupsDir));
        assert_eq!(match_procfs(b"/proc/kandelo/memgroups/", 1), Some(ProcfsEntry::KandeloMemgroupsDir));
        assert_eq!(match_procfs(b"/proc/kandelo/memgroups/machine", 1), Some(ProcfsEntry::KandeloMemgroupsMachine));
        assert_eq!(match_procfs(b"/proc/kandelo/memgroups/3", 1), Some(ProcfsEntry::KandeloMemgroupDir(3)));
        assert_eq!(match_procfs(b"/proc/kandelo/memgroups/3/", 1), Some(ProcfsEntry::KandeloMemgroupDir(3)));
        assert_eq!(match_procfs(b"/proc/kandelo/memgroups/3/status", 1), Some(ProcfsEntry::KandeloMemgroupStatus(3)));
        assert_eq!(match_procfs(b"/proc/kandelo/memgroups/3/procs", 1), Some(ProcfsEntry::KandeloMemgroupProcs(3)));
        assert_eq!(match_procfs(b"/proc/self/memgroup", 7), Some(ProcfsEntry::MemGroup(7)));
        for path in [
            &b"/proc/kandelo/memgroups/0"[..],
            b"/proc/kandelo/memgroups/03",
            b"/proc/kandelo/memgroups/desktop",
            b"/proc/kandelo/memgroups/3/other",
            b"/proc/kandelo/memgroups/3/status/x",
        ] {
            assert_eq!(match_procfs(path, 1), None, "{}", core::str::from_utf8(path).unwrap());
        }
        assert!(ProcfsEntry::KandeloMemgroupsDir.is_dir() && ProcfsEntry::KandeloMemgroupDir(3).is_dir());
        assert!(!ProcfsEntry::KandeloMemgroupStatus(3).is_dir());
        assert_eq!(entry_pid(&ProcfsEntry::KandeloMemgroupStatus(3)), None);
        assert_eq!(entry_memory_group(&ProcfsEntry::KandeloMemgroupProcs(3)), Some(3));
        // A group's entries and a process's with the same number are different objects.
        assert_ne!(
            regular_file_object_id(&ProcfsEntry::KandeloMemgroupStatus(3)),
            regular_file_object_id(&ProcfsEntry::Status(3)),
        );
        // No group 3 exists in this test's kernel.
        let process = Process::new(1);
        assert_eq!(validate_entry(&process, &ProcfsEntry::KandeloMemgroupStatus(3)), Err(Errno::ENOENT));
        let listed = dir_entries(&process, b"/proc/kandelo", &[]).unwrap();
        assert!(listed.iter().any(|(name, kind, _)| name.as_slice() == b"memgroups" && *kind == DT_DIR));
        let groups = dir_entries(&process, b"/proc/kandelo/memgroups", &[]).unwrap();
        assert!(groups.iter().any(|(name, _, _)| name.as_slice() == b"machine"));
    }

    #[test]
    fn an_unknown_name_under_kandelo_is_enoent_not_a_pid() {
        assert_eq!(match_procfs(b"/proc/kandelo/nope", 1), None);
    }

    #[test]
    fn shared_mapping_failures_are_kernel_owned_and_have_distinct_proc_identity() {
        let entry = match_procfs(b"/proc/kandelo/shared_mapping_failures", 1).unwrap();
        assert_eq!(entry, ProcfsEntry::KandeloSharedMappingFailures);
        assert_eq!(entry_pid(&entry), None);
        assert!(!entry.is_dir());
        assert!(!entry.is_symlink());
        assert_ne!(regular_file_object_id(&entry), regular_file_object_id(&ProcfsEntry::KandeloFilesystemMemory));
        let process = crate::process::Process::new(1);
        let report = generate_content(&process, &entry, None).unwrap();
        assert!(report.starts_with(b"version 1\ntotal "));
        let entries = dir_entries(&process, b"/proc/kandelo", &[]).unwrap();
        assert!(entries.iter().any(|(name, _, _)| name.as_slice() == b"shared_mapping_failures"));
    }

    #[test]
    fn filesystem_admission_report_is_kernel_owned_and_has_a_distinct_regular_identity() {
        let entry = match_procfs(b"/proc/kandelo/fs_memory", 1).unwrap();
        assert_eq!(entry, ProcfsEntry::KandeloFilesystemMemory);
        assert_eq!(entry_pid(&entry), None);
        assert!(!entry.is_dir());
        assert!(!entry.is_symlink());
        assert_ne!(regular_file_object_id(&entry), regular_file_object_id(&ProcfsEntry::KandeloWritebackLosses));
        let process = crate::process::Process::new(1);
        let report = generate_content(&process, &entry, None).unwrap();
        let text = core::str::from_utf8(&report).unwrap();
        assert!(text.starts_with("version 1\nunits admission_credits\nlifetime kernel\naggregate current="));
        for owner in ["namespace", "journal", "journal_writeback", "io", "io_writeback"] {
            assert!(text.lines().any(|line| line.starts_with(&alloc::format!("{owner} live="))));
        }
        assert_eq!(text.lines().count(), 9);
    }

    #[test]
    fn kandelo_entries_do_not_alias_another_procfs_object() {
        let dir = regular_file_object_id(&ProcfsEntry::KandeloDir);
        assert_eq!(dir, None, "a directory has no regular-file identity");
        let losses = regular_file_object_id(&ProcfsEntry::KandeloWritebackLosses)
            .expect("regular file identity");
        for other in [
            ProcfsEntry::Mounts,
            ProcfsEntry::NetTcp(None),
            ProcfsEntry::NetUnix(None),
            ProcfsEntry::Stat(0),
            ProcfsEntry::Status(0),
        ] {
            assert_ne!(
                regular_file_object_id(&other),
                Some(losses),
                "{other:?} must not alias the writeback-loss record"
            );
        }
    }

    #[test]
    fn proc_root_lists_the_kandelo_directory() {
        let proc = Process::new(1);
        let mut buf = [0u8; 8192];
        let (bytes, _offset, exhausted) =
            procfs_getdents64(&proc, b"/proc", &mut buf, 0, &[1]).unwrap();
        assert!(exhausted);
        let blob = &buf[..bytes];
        assert!(
            blob.windows(7).any(|w| w == b"kandelo"),
            "/proc must list its kandelo directory so the record is discoverable"
        );
    }

    /// The diagnostic must be reachable through the ordinary read path, not
    /// merely recorded somewhere, and a record the bounded buffer could not
    /// keep must still raise a number the reader sees.
    ///
    /// This test fails if a shared-mapping writeback loss is dropped on the
    /// floor rather than moved into kernel state. It records losses exactly the
    /// way the kernel's `SharedMappingIo` impl does — through
    /// `writeback_loss::record_writeback_loss` — and reads them back through
    /// the same `generate_content` a `read(2)` on
    /// `/proc/kandelo/writeback_losses` goes through.
    ///
    /// Both phases live in ONE test on purpose. The record is kernel-wide
    /// global state and cargo runs tests in parallel threads, so a second test
    /// touching the same global would race it and make both order-dependent.
    /// The arithmetic is additionally covered without the global in
    /// `writeback_loss`'s own tests.
    #[test]
    fn a_recorded_writeback_loss_is_readable_through_procfs_and_overflow_is_counted() {
        use crate::writeback_loss::{record_writeback_loss, WRITEBACK_LOSS_RECORD_CAPACITY};

        let proc = Process::new(1);
        let entry = match_procfs(b"/proc/kandelo/writeback_losses", 1).expect("path resolves");

        let read_report = |entry: &ProcfsEntry| -> String {
            String::from_utf8(generate_content(&proc, entry, None).expect("readable").as_slice().to_vec())
                .expect("ASCII report")
        };

        // Phase 1: one specific loss, read back with all three of its fields.
        record_writeback_loss(4242, 0xdead_0000, "descriptor closed");
        let text = read_report(&entry);
        assert!(
            text.contains(
                "loss kind=writeback pid=4242 addr=0xdead0000 reason=descriptor closed\n"
            ),
            "the loss must be visible through the read path with its pid, \
             address and reason, got:\n{text}"
        );
        assert!(text.contains("total 1\n"), "{text}");
        assert!(text.contains("recorded 1\n"), "{text}");
        assert!(text.contains("dropped 0\n"), "{text}");

        // Phase 2: overflow the bounded buffer. A buffer whose overflow is
        // invisible would be the same silent-success defect in a new place, so
        // `total` must keep counting past the point `recorded` stops.
        let overflow = 7u64;
        let further = WRITEBACK_LOSS_RECORD_CAPACITY as u64 - 1 + overflow;
        for i in 0..further {
            record_writeback_loss(9, 0x1000 + i, "write failed");
        }

        let total = 1 + further;
        let text = read_report(&entry);
        assert!(
            text.contains(&alloc::format!("total {total}\n")),
            "every loss must be counted, got:\n{text}"
        );
        assert!(
            text.contains(&alloc::format!(
                "recorded {WRITEBACK_LOSS_RECORD_CAPACITY}\n"
            )),
            "storage is bounded at capacity, got:\n{text}"
        );
        assert!(
            text.contains(&alloc::format!("dropped {overflow}\n")),
            "a loss the buffer could not keep must still be visible as a \
             count, got:\n{text}"
        );

        // The records kept are the earliest ones, so the first loss -- the one
        // that explains the cause -- survives the flood that followed it.
        assert!(
            text.contains(
                "loss kind=writeback pid=4242 addr=0xdead0000 reason=descriptor closed\n"
            ),
            "the earliest loss must survive overflow, got:\n{text}"
        );
        assert_eq!(
            text.lines().filter(|l| l.starts_with("loss ")).count(),
            WRITEBACK_LOSS_RECORD_CAPACITY,
            "the report must list exactly the records it says it kept"
        );
    }

    fn maps_text(proc: &Process, sysv_key: impl Fn(i32) -> Option<i32>) -> String {
        String::from_utf8(format_maps(proc, sysv_key).unwrap().to_vec()).unwrap()
    }

    #[test]
    fn maps_reports_shared_and_private_from_the_mapping_flags() {
        use wasm_posix_shared::mmap::*;
        let mut proc = Process::new(7);
        let private = proc.memory.mmap_anonymous(
            0, 0x10000, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS);
        let shared = proc.memory.mmap_anonymous(
            0, 0x10000, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS);
        let text = maps_text(&proc, |_| None);
        assert_eq!(
            text,
            alloc::format!(
                "{:08x}-{:08x} rw-p 00000000 00:00 0 \n{:08x}-{:08x} rw-s 00000000 00:00 0 \n",
                private, private + 0x10000, shared, shared + 0x10000,
            )
        );
    }

    #[test]
    fn maps_formats_a_file_mapping_like_linux() {
        use wasm_posix_shared::mmap::*;
        let mut proc = Process::new(7);
        let addr = proc.memory.mmap_anonymous(
            0, 0x30000, PROT_READ | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS);
        // makedev(0x103, 0x2a5): major 259, minor 677 use the extended bits.
        let dev = ((0x103u64 & 0xfff) << 8) | (0x2a5 & 0xff) | ((0x2a5u64 & !0xff) << 12);
        let file = alloc::rc::Rc::new(crate::memory::MappingFile {
            dev,
            ino: 1234,
            name: b"/usr/lib/libfoo.so".to_vec(),
            private_source: None, group_shared: None, psync_backing: None,
        });
        assert!(proc.memory.set_mapping_file(addr, 0x20000, file));
        let line = maps_text(&proc, |_| None);
        let header = alloc::format!(
            "{:08x}-{:08x} r-xp 00020000 103:2a5 1234 ",
            addr, addr + 0x30000,
        );
        assert!(line.starts_with(&header), "{line}");
        // wasm32 pads to 25 + 4 * 6 - 1 = 48 bytes, then one space.
        assert_eq!(&line[48..], " /usr/lib/libfoo.so\n", "{line:?}");
        assert!(line[header.len()..48].bytes().all(|b| b == b' '));
    }

    #[test]
    fn maps_pads_a_wasm64_process_to_the_64_bit_column() {
        use wasm_posix_shared::mmap::*;
        let mut proc = Process::new(7);
        proc.pointer_width = 8;
        let addr = proc.memory.mmap_anonymous(0, 0x10000, PROT_READ, MAP_SHARED | MAP_ANONYMOUS);
        let file = alloc::rc::Rc::new(crate::memory::MappingFile {
            dev: 0,
            ino: 9,
            name: b"/dev/fb0".to_vec(),
            private_source: None, group_shared: None, psync_backing: None,
        });
        proc.memory.set_mapping_file(addr, 0, file);
        let line = maps_text(&proc, |_| None);
        assert_eq!(&line[72..], " /dev/fb0\n", "{line:?}");
    }

    #[test]
    fn maps_moves_the_file_offset_with_a_trimmed_or_split_mapping() {
        use wasm_posix_shared::mmap::*;
        let mut proc = Process::new(7);
        let addr = proc.memory.mmap_anonymous(
            0, 0x40000, PROT_READ, MAP_SHARED | MAP_ANONYMOUS);
        let file = alloc::rc::Rc::new(crate::memory::MappingFile {
            dev: 0x801,
            ino: 55,
            name: b"/dev/shm/pool".to_vec(),
            private_source: None, group_shared: None, psync_backing: None,
        });
        proc.memory.set_mapping_file(addr, 0x100000, file);
        // Trim the first page, then punch a hole in the middle.
        proc.memory.munmap(addr, 0x10000);
        proc.memory.munmap(addr + 0x20000, 0x10000);
        let text = maps_text(&proc, |_| None);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(lines[0].starts_with(&alloc::format!(
            "{:08x}-{:08x} r--s 00110000 08:01 55 ",
            addr + 0x10000, addr + 0x20000,
        )), "{text}");
        assert!(lines[1].starts_with(&alloc::format!(
            "{:08x}-{:08x} r--s 00130000 08:01 55 ",
            addr + 0x30000, addr + 0x40000,
        )), "{text}");
        assert!(lines.iter().all(|line| line.ends_with(" /dev/shm/pool")));
    }

    #[test]
    fn maps_reports_a_sysv_attachment_as_a_shared_segment() {
        use wasm_posix_shared::mmap::*;
        let mut proc = Process::new(7);
        // The host reserves a SysV attachment as private anonymous memory and
        // supplies the sharing itself; the attachment table is the authority.
        let addr = proc.memory.mmap_anonymous(
            0, 0x10000, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS);
        proc.record_shm_mapping(addr, 3, 4096).unwrap();
        let live = maps_text(&proc, |id| (id == 3).then_some(0x1234_abcd));
        assert!(live.contains(" rw-s 00000000 00:00 3 "), "{live}");
        assert!(live.ends_with(" /SYSV1234abcd (deleted)\n"), "{live}");
        // After IPC_RMID Linux reports the key as IPC_PRIVATE.
        let removed = maps_text(&proc, |_| None);
        assert!(removed.ends_with(" /SYSV00000000 (deleted)\n"), "{removed}");
    }

    #[test]
    fn maps_reports_the_grown_program_break_as_the_heap() {
        let mut proc = Process::new(7);
        proc.memory.set_brk_base(0x0012_3450);
        assert_eq!(maps_text(&proc, |_| None), "", "an ungrown break has no heap");
        assert_eq!(proc.memory.set_brk(0x0013_0000 + 0x10), 0x0013_0010);
        let text = maps_text(&proc, |_| None);
        assert!(
            text.starts_with("00123450-00140000 rw-p 00000000 00:00 0 "),
            "{text}"
        );
        assert_eq!(&text[48..], " [heap]\n", "{text:?}");
    }

    #[test]
    fn maps_inherits_file_mappings_across_fork() {
        use wasm_posix_shared::mmap::*;
        let mut parent = Process::new(7);
        let addr = parent.memory.mmap_anonymous(0, 0x10000, PROT_READ, MAP_SHARED | MAP_ANONYMOUS);
        let file = alloc::rc::Rc::new(crate::memory::MappingFile {
            dev: 0,
            ino: 77,
            name: b"/memfd:pool (deleted)".to_vec(),
            private_source: None, group_shared: None, psync_backing: None,
        });
        parent.memory.set_mapping_file(addr, 0, file);
        let mut child = Process::new(8);
        let mut mappings = crate::IoBuffer::try_with_capacity(parent.memory.mappings().len()).unwrap();
        for mapping in parent.memory.mappings() {
            mappings.push(crate::memory::MappedRegion::anonymous(mapping.addr, mapping.len, mapping.prot, mapping.flags));
        }
        child.memory.set_mappings(mappings);
        child.memory.inherit_mapping_backings(parent.memory.mappings());
        assert_eq!(maps_text(&child, |_| None), maps_text(&parent, |_| None));
    }
}
