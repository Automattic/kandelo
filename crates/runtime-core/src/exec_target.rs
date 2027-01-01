extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::num::NonZeroU64;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use wasm_posix_shared::flags::{AT_EMPTY_PATH, AT_SYMLINK_NOFOLLOW};
use wasm_posix_shared::mode::{S_ISGID, S_ISUID};
use wasm_posix_shared::statfs_flags::ST_NOSUID;
use wasm_posix_shared::{Errno, WasmStat, WasmStatfs, platform_limits};

use crate::fd::OpenFileDescRef;
use crate::lock::{AdvisoryLockManager, FileId, OfdId};
use crate::ofd::FileType;
use crate::process::{HostIO, Process, ProcessStrings};
use crate::process_layout::{Limits, ProcessLayout};

mod prepared_image;
pub(crate) use prepared_image::bind_memory_group_image;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreparedExecOwner {
    Process {
        pid: u32,
        caller_tid: u32,
        generation: u64,
    },
    Spawn {
        parent_pid: u32,
        child_pid: u32,
        launch: u64,
    },
}

impl PreparedExecOwner {
    pub fn validate_process(
        self,
        pid: u32,
        caller_tid: u32,
        generation: u64,
    ) -> Result<(), Errno> {
        let Self::Process {
            pid: expected_pid,
            caller_tid: expected_tid,
            generation: expected_generation,
        } = self
        else {
            return Err(Errno::EINVAL);
        };
        if pid != expected_pid {
            return Err(Errno::ESRCH);
        }
        if caller_tid != expected_tid || generation != expected_generation {
            return Err(Errno::EINVAL);
        }
        Ok(())
    }

    pub fn validate_spawn(
        self,
        parent_pid: u32,
        child_pid: u32,
        launch: u64,
    ) -> Result<(), Errno> {
        let Self::Spawn {
            parent_pid: expected_parent,
            child_pid: expected_child,
            launch: expected_launch,
        } = self
        else {
            return Err(Errno::EINVAL);
        };
        if parent_pid != expected_parent || child_pid != expected_child {
            return Err(Errno::ESRCH);
        }
        if launch != expected_launch {
            return Err(Errno::EINVAL);
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum PreparedExecBacking {
    Source,
    /// Bytes that the host has, which nobody changes
    /// (`machine_request_wire::run_program::FIRST_IMAGE_HANDLE`).
    Supplied,
    Derived { source_generation: Option<u64> },
}

/// One executable object retained independently of guest descriptors.
///
/// The pathname is diagnostic only. `ofd_ref` plus `ofd_id` is the object
/// lease. Metadata describes source authority; positioned image observations
/// drive compilation. Commit requires complete coverage and revalidates both.
pub struct PreparedExecTarget {
    token: u32,
    owner: PreparedExecOwner,
    ofd_ref: OpenFileDescRef,
    ofd_id: OfdId,
    file_id: Option<FileId>,
    stat: WasmStat,
    statfs: WasmStatfs,
    /// The path the target was opened by. Never authority: it names the
    /// process (its comm, at commit) and diagnostics only.
    diagnostic_path: crate::ofd::OfdPath,
    /// The whole image. Of one that the host supplied only what the kernel
    /// looks at (`wasm_artifact::condense`), or the beginning if that is no
    /// module.
    observed_bytes: Vec<u8>,
    observed_ranges: Vec<(usize, usize)>,
    observed_content_id: Option<NonZeroU64>,
    observed_archive: Option<crate::rootfs::VerifiedArchiveMember>,
    content_drifted: bool,
    /// Why a supplied image is no module.
    malformed: Option<alloc::string::String>,
    /// Where everything goes in the program's memory, once somebody asked.
    layout: Option<ProcessLayout>,
    backing: PreparedExecBacking,
    retirement: TargetRetirement,
}

enum TargetRetirement {
    Live,
    Closing,
    Preclosed(crate::syscalls::PreparedExecPreclosed),
    /// The native close may have consumed the handle before returning an
    /// error. Never probe/close that numeric handle again without a real host
    /// receiver. Keep both the target and OFD as quarantined cleanup custody.
    Uncertain(Errno),
}

#[derive(Clone, Copy)]
pub struct PreparedExecIdentity {
    pub owner: PreparedExecOwner,
    pub ofd_ref: OpenFileDescRef,
    pub ofd_id: OfdId,
    pub retiring: bool,
}

impl PreparedExecTarget {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        owner: PreparedExecOwner,
        ofd_ref: OpenFileDescRef,
        ofd_id: OfdId,
        file_id: Option<FileId>,
        stat: WasmStat,
        statfs: WasmStatfs,
        diagnostic_path: impl AsRef<[u8]>,
    ) -> Result<Self, Errno> {
        let image_length = stat.st_size;
        Self::new_with_image_length(owner, ofd_ref, ofd_id, file_id, stat, statfs, diagnostic_path, image_length)
    }

    #[allow(clippy::too_many_arguments)]
    fn new_with_image_length(
        owner: PreparedExecOwner,
        ofd_ref: OpenFileDescRef,
        ofd_id: OfdId,
        file_id: Option<FileId>,
        stat: WasmStat,
        statfs: WasmStatfs,
        diagnostic_path: impl AsRef<[u8]>,
        image_length: u64,
    ) -> Result<Self, Errno> {
        let diagnostic_path = crate::ofd::OfdPath::copy_from(diagnostic_path.as_ref())?;
        let size = usize::try_from(image_length).map_err(|_| Errno::EOVERFLOW)?;
        if size > platform_limits::MAX_REPORTABLE_TRANSFER_BYTES {
            return Err(Errno::EFBIG);
        }
        crate::rootfs::gather_free_memory();
        let mut observed_bytes = Vec::new();
        observed_bytes
            .try_reserve_exact(size)
            .map_err(|_| Errno::ENOMEM)?;
        observed_bytes.resize(size, 0);

        Ok(Self {
            token: 0,
            owner,
            ofd_ref,
            ofd_id,
            file_id,
            stat,
            statfs,
            diagnostic_path,
            observed_bytes,
            observed_ranges: Vec::new(),
            observed_content_id: None,
            observed_archive: None,
            content_drifted: false,
            malformed: None,
            layout: None,
            backing: PreparedExecBacking::Source,
            retirement: TargetRetirement::Live,
        })
    }

    pub fn owner(&self) -> PreparedExecOwner {
        self.owner
    }

    pub fn ofd_ref(&self) -> OpenFileDescRef {
        self.ofd_ref
    }

    pub fn ofd_id(&self) -> OfdId {
        self.ofd_id
    }

    pub fn file_id(&self) -> Option<FileId> {
        self.file_id
    }

    pub fn stat(&self) -> &WasmStat {
        &self.stat
    }

    pub fn statfs(&self) -> &WasmStatfs {
        &self.statfs
    }

    pub fn size(&self) -> usize {
        match self.backing {
            // The kernel would not have read a larger one.
            PreparedExecBacking::Supplied => self.stat.st_size as usize,
            PreparedExecBacking::Source | PreparedExecBacking::Derived { .. } => self.observed_bytes.len(),
        }
    }

    /// The path the target was opened by.
    pub(crate) fn path(&self) -> &[u8] {
        &self.diagnostic_path
    }

    pub fn is_fully_observed(&self) -> bool {
        self.observed_bytes.is_empty()
            || (self.observed_ranges.len() == 1
                && self.observed_ranges[0] == (0, self.observed_bytes.len()))
    }

    pub fn mark_content_drifted(&mut self) {
        self.content_drifted = true;
    }

    pub fn observed_bytes(&self) -> Result<&[u8], Errno> {
        if !self.is_fully_observed() {
            return Err(Errno::EINVAL);
        }
        if self.content_drifted {
            return Err(Errno::ETXTBSY);
        }
        Ok(&self.observed_bytes)
    }

    pub fn record_read(&mut self, offset: usize, bytes: &[u8]) -> Result<(), Errno> {
        let end = offset.checked_add(bytes.len()).ok_or(Errno::EOVERFLOW)?;
        if end > self.observed_bytes.len() {
            return Err(Errno::EINVAL);
        }

        for &(covered_start, covered_end) in &self.observed_ranges {
            let overlap_start = covered_start.max(offset);
            let overlap_end = covered_end.min(end);
            if overlap_start < overlap_end {
                let existing = &self.observed_bytes[overlap_start..overlap_end];
                let incoming = &bytes[overlap_start - offset..overlap_end - offset];
                if existing != incoming {
                    self.content_drifted = true;
                }
            }
        }
        self.observed_bytes[offset..end].copy_from_slice(bytes);
        if offset == end {
            return Ok(());
        }

        let mut merged_start = offset;
        let mut merged_end = end;
        let mut first = 0;
        while first < self.observed_ranges.len() && self.observed_ranges[first].1 < merged_start {
            first += 1;
        }
        let mut last = first;
        while last < self.observed_ranges.len() && self.observed_ranges[last].0 <= merged_end {
            merged_start = merged_start.min(self.observed_ranges[last].0);
            merged_end = merged_end.max(self.observed_ranges[last].1);
            last += 1;
        }
        self.observed_ranges
            .splice(first..last, core::iter::once((merged_start, merged_end)));
        Ok(())
    }

    pub fn is_script(&self) -> Result<bool, Errno> {
        Ok(self.observed_bytes()?.starts_with(b"#!"))
    }
}

/// The largest `#!` header prefix the shebang decoder ever inspects.
///
/// `parse_shebang` scans at most to byte index 4096 for the terminating
/// newline, so reading the first `min(size, 4096)` bytes of a target is
/// sufficient to decode the interpreter line exactly.
const SHEBANG_HEADER_MAX_BYTES: usize = 4096;

/// One decoded `#!` interpreter line.
///
/// This is the Rust-owned replacement for the host's former `parseShebang`
/// byte interpretation: the kernel decodes the interpreter path and its single
/// optional argument, and `exec_request` makes the new argv from them.
pub struct Shebang {
    pub interpreter: alloc::string::String,
    pub argument: Option<alloc::string::String>,
}

/// The JavaScript `\s` / `String.prototype.trim` whitespace set.
///
/// ECMAScript's `WhiteSpace` + `LineTerminator` production and the RegExp `\s`
/// class cover the exact same code points, so one predicate faithfully mirrors
/// both the `.trim()` and `\S`/`\s` behavior of the former `parseShebang`.
fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

/// The code points a JavaScript `.` (no `s` flag) refuses to match.
fn is_js_line_terminator(c: char) -> bool {
    matches!(c, '\u{000A}' | '\u{000D}' | '\u{2028}' | '\u{2029}')
}

/// Decode a `#!` interpreter line exactly as the host's former `parseShebang`
/// did (`host/src/kernel/exec-target.ts`).
///
/// Contract, ported byte-for-byte:
///   * require the `#!` magic (`0x23 0x21`); fewer than two bytes → `None`.
///   * scan for the terminating newline, bounded at index 4096.
///   * decode the scanned bytes as UTF-8 with replacement (`TextDecoder`),
///     drop exactly one trailing `\r` (`/\r$/`), then trim JS whitespace.
///   * apply `/^(\S+)(?:\s+(.*))?$/`: the first non-whitespace run is the
///     interpreter, and the remainder after the following whitespace run is a
///     single optional argument. A trimmed line that is empty, or whose
///     argument would contain an internal line terminator (so JS `$` cannot
///     match), yields `None`.
pub fn parse_shebang(bytes: &[u8]) -> Option<Shebang> {
    if bytes.len() < 2 || bytes[0] != 0x23 || bytes[1] != 0x21 {
        return None;
    }
    let mut end = 2usize;
    while end < bytes.len() && end < SHEBANG_HEADER_MAX_BYTES && bytes[end] != 0x0A {
        end += 1;
    }
    // `new TextDecoder().decode(...)`: UTF-8, invalid sequences → U+FFFD.
    let decoded = alloc::string::String::from_utf8_lossy(&bytes[2..end]);
    // `.replace(/\r$/, "")`: drop exactly one trailing carriage return.
    let without_cr = decoded.strip_suffix('\r').unwrap_or(&decoded);
    // `.trim()`: strip leading and trailing JS whitespace.
    let line = without_cr.trim_matches(|c: char| is_js_whitespace(c));
    if line.is_empty() {
        return None;
    }

    // `\S+`: the leading non-whitespace run (non-empty, the line is trimmed).
    let interp_end = line
        .char_indices()
        .find(|&(_, c)| is_js_whitespace(c))
        .map(|(offset, _)| offset)
        .unwrap_or(line.len());
    let interpreter = &line[..interp_end];
    if interp_end == line.len() {
        return Some(Shebang {
            interpreter: interpreter.into(),
            argument: None,
        });
    }

    // `\s+`: consume the whitespace run separating interpreter and argument.
    let arg_start = line[interp_end..]
        .char_indices()
        .find(|&(_, c)| !is_js_whitespace(c))
        .map(|(offset, _)| interp_end + offset)
        // Only whitespace remained (impossible after `.trim()`); no argument.
        .unwrap_or(line.len());
    let argument = &line[arg_start..];
    // `.*` stops at a line terminator, so an internal one leaves `$` unmatched
    // and the whole pattern fails — exactly as JS returns null.
    if argument.chars().any(is_js_line_terminator) {
        return None;
    }
    Some(Shebang {
        interpreter: interpreter.into(),
        argument: Some(argument.into()),
    })
}

pub struct PreparedExecLedger {
    entries: BTreeMap<u32, PreparedExecTarget>,
    next_token: Option<u32>,
}

impl PreparedExecLedger {
    pub const fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            next_token: Some(1),
        }
    }

    pub fn insert(&mut self, mut target: PreparedExecTarget) -> Result<u32, Errno> {
        let token = self.next_token.ok_or(Errno::EOVERFLOW)?;
        debug_assert_ne!(token, 0);
        debug_assert!(token <= i32::MAX as u32);
        self.next_token = token.checked_add(1).filter(|next| *next <= i32::MAX as u32);
        target.token = token;
        if self.entries.insert(token, target).is_some() {
            return Err(Errno::EOVERFLOW);
        }
        Ok(token)
    }

    pub fn ensure_insert_capacity(&self) -> Result<(), Errno> {
        self.next_token.map(|_| ()).ok_or(Errno::EOVERFLOW)
    }

    pub fn get(&self, token: u32) -> Result<&PreparedExecTarget, Errno> {
        let target = self.entries.get(&token).ok_or(Errno::EINVAL)?;
        if !matches!(target.retirement, TargetRetirement::Live) {
            return Err(Errno::EBUSY);
        }
        Ok(target)
    }

    pub fn get_mut(&mut self, token: u32) -> Result<&mut PreparedExecTarget, Errno> {
        self.get(token)?;
        self.entries.get_mut(&token).ok_or(Errno::EINVAL)
    }

    pub fn take(&mut self, token: u32) -> Result<PreparedExecTarget, Errno> {
        self.get(token)?;
        self.entries.remove(&token).ok_or(Errno::EINVAL)
    }

    /// Scalar cleanup identity, never executable-byte or raw native-handle
    /// access. A sealed target must not look like an absent/consumed token.
    pub fn retained_identity(&self, token: u32) -> Result<PreparedExecIdentity, Errno> {
        let target = self.entries.get(&token).ok_or(Errno::EINVAL)?;
        Ok(PreparedExecIdentity {
            owner: target.owner,
            ofd_ref: target.ofd_ref,
            ofd_id: target.ofd_id,
            retiring: !matches!(target.retirement, TargetRetirement::Live),
        })
    }

    pub fn has_retiring(&self) -> bool {
        self.entries
            .values()
            .any(|target| !matches!(target.retirement, TargetRetirement::Live))
    }

    pub fn drain(&mut self) -> impl Iterator<Item = PreparedExecTarget> + '_ {
        assert!(
            !self.has_retiring(),
            "uncertain executable cleanup needs real host containment"
        );
        core::mem::take(&mut self.entries).into_values()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    fn set_next_token_for_test(&mut self, next: u32) {
        self.next_token = Some(next);
    }
}

fn owner_matches_ledger_pid(owner: PreparedExecOwner, pid: u32) -> Result<(), Errno> {
    let expected_pid = match owner {
        PreparedExecOwner::Process { pid, .. } => pid,
        PreparedExecOwner::Spawn { child_pid, .. } => child_pid,
    };
    if pid == expected_pid {
        Ok(())
    } else {
        Err(Errno::ESRCH)
    }
}

fn release_target(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
    target: &PreparedExecTarget,
) {
    let _ =
        crate::syscalls::release_prepared_exec_ofd_with_locks(proc, locks, host, target.ofd_ref());
}

fn insert_opened_target(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
    owner: PreparedExecOwner,
    opened: crate::syscalls::PreparedExecOpen,
) -> Result<u32, Errno> {
    let ofd_ref = opened.ofd_ref;
    let target = (|| {
        let handle = proc.ofd_table.get(ofd_ref.0).ok_or(Errno::EBADF)?.host_handle;
        let image_length = exec_image_length(handle, &opened.stat)?;
        let mut target = PreparedExecTarget::new_with_image_length(
            owner,
            opened.ofd_ref,
            opened.ofd_id,
            opened.file_id,
            opened.stat,
            opened.statfs,
            opened.diagnostic_path,
            image_length,
        )?;
        if crate::executable_backing::is_executable_handle(handle) {
            target.backing = PreparedExecBacking::Derived {
                source_generation: crate::executable_backing::source_generation(handle)?,
            };
        }
        Ok(target)
    })();
    keep_opened_target(proc, locks, host, ofd_ref, target)
}

/// Retain `target`, which has the description `ofd_ref`. That goes if there is
/// none.
fn keep_opened_target(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
    ofd_ref: OpenFileDescRef,
    target: Result<PreparedExecTarget, Errno>,
) -> Result<u32, Errno> {
    let target = match target {
        Ok(target) => target,
        Err(error) => {
            let _ =
                crate::syscalls::release_prepared_exec_ofd_with_locks(proc, locks, host, ofd_ref);
            return Err(error);
        }
    };
    match proc.prepared_exec_targets.insert(target) {
        Ok(token) => Ok(token),
        Err(error) => {
            let _ =
                crate::syscalls::release_prepared_exec_ofd_with_locks(proc, locks, host, ofd_ref);
            Err(error)
        }
    }
}

pub(crate) fn retain_fd_target(
    proc: &mut Process,
    host: &mut dyn HostIO,
    fd: i32,
) -> Result<crate::syscalls::PreparedExecOpen, Errno> {
    let ofd_ref = proc.fd_table.get(fd)?.ofd_ref;
    let (ofd_id, file_type, host_handle, diagnostic_path) = {
        let ofd = proc.ofd_table.get(ofd_ref.0).ok_or(Errno::EBADF)?;
        (ofd.ofd_id, ofd.file_type, ofd.host_handle, ofd.path.clone())
    };
    let invalid_handle = host_handle < 0 && !is_kernel_fs_file_handle(host_handle)
        && !crate::executable_backing::is_executable_handle(host_handle);
    if file_type != FileType::Regular || invalid_handle {
        return Err(Errno::EACCES);
    }
    let (stat, statfs) = source_authority(proc, host, host_handle, &diagnostic_path)?;
    let file_id = (stat.st_ino != 0).then_some(FileId::Host {
        dev: stat.st_dev,
        ino: stat.st_ino,
    });
    proc.ofd_table.try_inc_ref_exact(ofd_ref.0, ofd_id)?;
    Ok(crate::syscalls::PreparedExecOpen {
        ofd_ref,
        ofd_id,
        file_id,
        stat,
        statfs,
        diagnostic_path,
    })
}

pub(crate) fn source_authority(
    proc: &Process,
    host: &mut dyn HostIO,
    handle: i64,
    diagnostic_path: &[u8],
) -> Result<(WasmStat, WasmStatfs), Errno> {
    let stat = target_fstat(host, handle)?;
    crate::syscalls::check_prepared_exec_stat(proc, &stat)?;
    let statfs = if crate::executable_backing::is_executable_handle(handle) {
        crate::executable_backing::source_statfs(handle, host)?
    } else if crate::rootfs::is_rootfs_file_handle(handle) {
        crate::rootfs::statfs(diagnostic_path)?
    } else if crate::tmpfs::is_tmpfs_file_handle(handle) {
        crate::tmpfs::fstatfs(handle)?
    } else {
        crate::syscalls::host_fstatfs_or_default(host, handle)?
    };
    Ok((stat, statfs))
}

/// Retain the exact object selected by one pathname or `AT_EMPTY_PATH`
/// request. The returned token is process-local, positive, and one-shot.
pub fn prepare(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
    owner: PreparedExecOwner,
    dirfd: i32,
    path: &[u8],
    flags: u32,
) -> Result<u32, Errno> {
    proc.prepared_exec_targets.ensure_insert_capacity()?;
    if flags & !(AT_EMPTY_PATH | AT_SYMLINK_NOFOLLOW) != 0 {
        return Err(Errno::EINVAL);
    }
    let opened = if path.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return Err(Errno::ENOENT);
        }
        retain_fd_target(proc, host, dirfd)?
    } else {
        crate::syscalls::open_prepared_exec_target(proc, host, dirfd, path, flags, true)?
    };
    insert_opened_target(proc, locks, host, owner, opened)
}

/// Retain a program whose bytes the host has, as [`prepare`] does a file. The
/// kernel owns `handle` from this call on. `name` is what the host calls the
/// program; the bytes have no name in the filesystem.
/// Prepare a program whose bytes the host has behind `handle`, which it gives
/// up. The kernel reads what it looks at and leaves the rest where it is:
/// its memory never shrinks, and a copy would stay in its size for ever.
pub(crate) fn prepare_host_image(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
    owner: PreparedExecOwner,
    handle: i64,
    name: &[u8],
) -> Result<u32, Errno> {
    let opened = proc.prepared_exec_targets.ensure_insert_capacity().and_then(|()| {
        // It is in no file system. The kernel says of it what it says of a
        // file whose host does not know.
        let (stat, statfs) = (target_fstat(host, handle)?, crate::syscalls::default_statfs());
        crate::syscalls::check_prepared_exec_stat(proc, &stat)?;
        let file_id = (stat.st_ino != 0).then_some(FileId::Host { dev: stat.st_dev, ino: stat.st_ino });
        let deleted = [name, crate::procfs::EXE_DELETED_SUFFIX].concat();
        let mut prepared = proc.ofd_table.prepare(FileType::Regular, wasm_posix_shared::flags::O_RDONLY, &deleted)?;
        prepared.value_mut().file_id = file_id;
        let ofd_ref = OpenFileDescRef(proc.ofd_table.publish(prepared, handle));
        let ofd = proc.ofd_table.get(ofd_ref.0).ok_or(Errno::EBADF)?;
        Ok(crate::syscalls::PreparedExecOpen {
            ofd_ref,
            ofd_id: ofd.ofd_id,
            file_id,
            stat,
            statfs,
            diagnostic_path: crate::ofd::OfdPath::copy_from(name)?,
        })
    });
    let opened = match opened {
        Ok(opened) => opened,
        Err(error) => {
            let _ = host.host_close(handle);
            return Err(error);
        }
    };
    let ofd_ref = opened.ofd_ref;
    let target = supplied_target(host, handle, owner, opened);
    keep_opened_target(proc, locks, host, ofd_ref, target)
}

fn supplied_target(
    host: &mut dyn HostIO,
    handle: i64,
    owner: PreparedExecOwner,
    opened: crate::syscalls::PreparedExecOpen,
) -> Result<PreparedExecTarget, Errno> {
    let size = usize::try_from(opened.stat.st_size).map_err(|_| Errno::EFBIG)?;
    if size > platform_limits::MAX_REPORTABLE_TRANSFER_BYTES {
        return Err(Errno::EFBIG);
    }
    let image = SuppliedImage { host: core::cell::RefCell::new(&mut *host), handle, size, error: None.into() };
    let condensed = wasm_artifact::condense::condense(&image);
    if let Some(error) = image.error.into_inner() {
        return Err(error);
    }
    let (bytes, malformed) = match condensed {
        Ok(module) => (module, None),
        Err(error) => {
            let (header, length) = read_header(host, handle, size)?;
            (header[..length].to_vec(), Some(error.0))
        }
    };
    let mut target = PreparedExecTarget::new_with_image_length(
        owner, opened.ofd_ref, opened.ofd_id, opened.file_id, opened.stat, opened.statfs, opened.diagnostic_path, 0,
    )?;
    target.backing = PreparedExecBacking::Supplied;
    target.observed_ranges = alloc::vec![(0, bytes.len())];
    target.observed_bytes = bytes;
    target.malformed = malformed;
    Ok(target)
}

struct SuppliedImage<'a> {
    host: core::cell::RefCell<&'a mut dyn HostIO>,
    handle: i64,
    size: usize,
    /// Why it could not be read, which says nothing about the module.
    error: core::cell::Cell<Option<Errno>>,
}

impl wasm_artifact::condense::Source for SuppliedImage<'_> {
    fn len(&self) -> usize {
        self.size
    }

    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), wasm_artifact::facts::FactsError> {
        fill(&mut **self.host.borrow_mut(), self.handle, offset, out).map_err(|error| {
            self.error.set(Some(error));
            wasm_artifact::facts::FactsError("cannot read the program".into())
        })
    }
}

/// Fill `out` with the bytes from `offset`, which the target has.
fn fill(host: &mut dyn HostIO, handle: i64, offset: usize, out: &mut [u8]) -> Result<(), Errno> {
    let mut read = 0;
    while read < out.len() {
        let end = out.len().min(read + 32 * 1024);
        match target_pread(host, handle, &mut out[read..end], (offset + read) as i64, None)? {
            count if count == 0 || count > end - read => return Err(Errno::EIO),
            count => read += count,
        }
    }
    Ok(())
}

fn retained_host_handle(proc: &Process, target: &PreparedExecTarget) -> Result<i64, Errno> {
    let ofd = proc
        .ofd_table
        .get(target.ofd_ref().0)
        .ok_or(Errno::ETXTBSY)?;
    // An exec target in an in-kernel filesystem carries a negative rootfs or
    // tmpfs handle, which is a valid backing (not the "no host handle"
    // sentinel).
    let invalid_handle = ofd.host_handle < 0 && !is_kernel_fs_file_handle(ofd.host_handle)
        && !crate::executable_backing::is_executable_handle(ofd.host_handle);
    if ofd.ofd_id != target.ofd_id() || ofd.file_type != FileType::Regular || invalid_handle
        || crate::executable_backing::is_executable_handle(ofd.host_handle) != matches!(target.backing, PreparedExecBacking::Derived { .. }) {
        return Err(Errno::ETXTBSY);
    }
    Ok(ofd.host_handle)
}

/// Whether `handle` names a regular file in an in-kernel filesystem: the
/// rootfs overlay that owns `/`, or the tmpfs that owns the scratch mounts.
fn is_kernel_fs_file_handle(handle: i64) -> bool {
    crate::rootfs::is_rootfs_file_handle(handle) || crate::tmpfs::is_tmpfs_file_handle(handle)
}

/// fstat the retained exec target, honoring in-kernel filesystem handles (a
/// negative rootfs or tmpfs handle is served by the kernel, not the host).
fn target_fstat(host: &mut dyn HostIO, host_handle: i64) -> Result<WasmStat, Errno> {
    if crate::executable_backing::is_executable_handle(host_handle) {
        crate::executable_backing::source_stat(host_handle, host)
    } else if crate::rootfs::is_rootfs_file_handle(host_handle) {
        crate::rootfs::fstat(host_handle)
    } else if crate::tmpfs::is_tmpfs_file_handle(host_handle) {
        crate::tmpfs::fstat(host_handle)
    } else {
        crate::hostdir::fstat(host, host_handle)
    }
}

/// Positioned read of the retained exec target, honoring overlay handles: base
/// bytes come from the blob provider, copy-on-written bytes from the overlay.
pub(crate) fn target_pread(
    host: &mut dyn HostIO,
    host_handle: i64,
    buf: &mut [u8],
    offset: i64,
    archive: Option<&mut Option<crate::rootfs::VerifiedArchiveMember>>,
) -> Result<usize, Errno> {
    if crate::executable_backing::is_executable_handle(host_handle) {
        crate::executable_backing::read(host_handle, offset, buf, host)
    } else if crate::rootfs::is_rootfs_file_handle(host_handle) {
        crate::rootfs::read_for_exec(host_handle, offset, buf, |req, b| match req {
            crate::rootfs::ByteReq::Deferred { uri, offset, size } => host.fetch_deferred(&uri, b, offset, size),
            crate::rootfs::ByteReq::DiscardDeferred { uri } => {
                host.discard_deferred(&uri);
                Ok(0)
            }
            crate::rootfs::ByteReq::Image { offset } => host.image_read(b, offset),
        }, archive)
    } else if crate::tmpfs::is_tmpfs_file_handle(host_handle) {
        crate::tmpfs::read(host_handle, offset, buf, &mut |source, source_offset, bytes| host.exchange_source_read(source, source_offset, bytes))
    } else {
        host.host_pread(host_handle, buf, offset)
    }
}

pub fn size(proc: &Process, owner_pid: u32, token: u32) -> Result<i64, Errno> {
    let target = proc.prepared_exec_targets.get(token)?;
    owner_matches_ledger_pid(target.owner(), owner_pid)?;
    i64::try_from(target.size()).map_err(|_| Errno::EOVERFLOW)
}

/// The retained target's complete bytes. `EINVAL` until the whole target has
/// been read (`observe`), `ETXTBSY` if a re-read saw different bytes.
pub fn artifact_bytes(proc: &Process, owner_pid: u32, token: u32) -> Result<&[u8], Errno> {
    let target = proc.prepared_exec_targets.get(token)?;
    owner_matches_ledger_pid(target.owner(), owner_pid)?;
    target.observed_bytes()
}

pub fn preparation_plan(
    proc: &Process,
    owner_pid: u32,
    token: u32,
    profile: crate::program_preparation::PreparationProfile,
    limits: crate::program_preparation::PreparationLimits,
) -> Result<crate::program_preparation::PreparationPlan, Errno> {
    let source = planning_source(proc, owner_pid, token)?;
    crate::program_preparation::PreparationPlan::from_source(source, profile, limits)
}

fn planning_source(proc: &Process, owner_pid: u32, token: u32) -> Result<&[u8], Errno> {
    let target = proc.prepared_exec_targets.get(token)?;
    owner_matches_ledger_pid(target.owner(), owner_pid)?;
    let source = target.observed_bytes()?;
    if !matches!(target.backing, PreparedExecBacking::Source) { return Err(Errno::ENOTSUP); }
    Ok(source)
}

// IDs outlive mount resets and are never serialized into an image or reused
// for another file version. A signed i64 carries them to the host.
pub(crate) fn allocate_exec_content_id() -> Option<NonZeroU64> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| {
        (id < i64::MAX as u64).then_some(id + 1)
    }).ok().and_then(NonZeroU64::new)
}

/// The file version whose bytes a complete snapshot holds. A version names
/// exact bytes for ever, and `read` keeps one only when the file had it before
/// the first byte was read and after the last.
fn snapshot_version(target: &PreparedExecTarget) -> Option<NonZeroU64> {
    target.observed_content_id.filter(|_| target.is_fully_observed() && !target.content_drifted)
}

/// The version of a complete snapshot, when the file still has it. A match
/// proves the snapshot equals the file's bytes now.
fn current_snapshot_version(
    host: &mut dyn HostIO,
    target: &PreparedExecTarget,
    handle: i64,
) -> Option<NonZeroU64> {
    snapshot_version(target).filter(|&version| current_content_id(host, handle) == Some(version))
}

/// The version of the open file's content, or none when nothing identifies it.
pub(crate) fn current_content_id(host: &mut dyn HostIO, handle: i64) -> Option<NonZeroU64> {
    if crate::rootfs::is_rootfs_file_handle(handle) {
        crate::rootfs::exec_content_id(handle)
    } else if crate::tmpfs::is_tmpfs_file_handle(handle) {
        crate::tmpfs::exec_content_id(handle)
    } else if handle < 0 || crate::executable_backing::is_executable_handle(handle) {
        None
    } else {
        let stat = crate::hostdir::fstat(host, handle).ok()?;
        crate::hostdir::content_version(host, &stat)
    }
}

pub enum ExecContentIdentity {
    Archive([u8; 32]),
    FileVersion(NonZeroU64),
}

/// Identify the complete byte observation used for admission and compilation.
pub fn content_identity(proc: &Process, owner_pid: u32, token: u32) -> Result<Option<ExecContentIdentity>, Errno> {
    let target = proc.prepared_exec_targets.get(token)?;
    owner_matches_ledger_pid(target.owner(), owner_pid)?;
    target.observed_bytes()?;
    retained_host_handle(proc, target)?;
    if let Some(archive) = target.observed_archive {
        return Ok(Some(ExecContentIdentity::Archive(archive.cache_key())));
    }
    Ok(snapshot_version(target).map(ExecContentIdentity::FileVersion))
}

pub fn read(
    proc: &mut Process,
    host: &mut dyn HostIO,
    owner_pid: u32,
    token: u32,
    offset: i64,
    buffer: &mut [u8],
) -> Result<usize, Errno> {
    if offset < 0 {
        return Err(Errno::EINVAL);
    }
    let offset = usize::try_from(offset).map_err(|_| Errno::EOVERFLOW)?;
    let (handle, size, first_read) = {
        let target = proc.prepared_exec_targets.get(token)?;
        owner_matches_ledger_pid(target.owner(), owner_pid)?;
        (retained_host_handle(proc, target)?, target.size(), target.observed_ranges.is_empty())
    };
    if offset >= size || buffer.is_empty() {
        return Ok(0);
    }
    let wanted = buffer.len().min(size - offset);
    if matches!(proc.prepared_exec_targets.get(token)?.backing, PreparedExecBacking::Supplied) {
        fill(host, handle, offset, &mut buffer[..wanted])?;
        return Ok(wanted);
    }
    let content_id = if first_read { current_content_id(host, handle) } else { None };
    let mut archive = None;
    let read = target_pread(host, handle, &mut buffer[..wanted], offset as i64, Some(&mut archive))?;
    if read > wanted {
        return Err(Errno::EIO);
    }
    let target = proc.prepared_exec_targets.get_mut(token)?;
    if first_read && read != 0 {
        target.observed_content_id = content_id;
        target.observed_archive = archive;
    } else if read != 0 && target.observed_archive != archive {
        target.observed_archive = None;
    }
    if read == 0 && offset < size {
        target.mark_content_drifted();
    }
    target.record_read(offset, &buffer[..read])?;
    if let Some(version) = snapshot_version(target)
        && current_content_id(host, handle) != Some(version)
    {
        target.observed_content_id = None;
    }
    Ok(read)
}

/// Copy bytes of a target that has been read completely, from `offset`, for the
/// host to compile. Returns their number, 0 at the end.
pub fn copy_out(
    proc: &mut Process, host: &mut dyn HostIO, owner_pid: u32, token: u32, offset: u64, buffer: &mut [u8],
) -> Result<usize, Errno> {
    let target = proc.prepared_exec_targets.get(token)?;
    if let PreparedExecBacking::Supplied = target.backing {
        return read(proc, host, owner_pid, token, i64::try_from(offset).map_err(|_| Errno::EOVERFLOW)?, buffer);
    }
    let bytes = artifact_bytes(proc, owner_pid, token)?;
    let rest = usize::try_from(offset).ok().and_then(|offset| bytes.get(offset..)).unwrap_or(&[]);
    let count = rest.len().min(buffer.len());
    buffer[..count].copy_from_slice(&rest[..count]);
    Ok(count)
}

/// Read what is still unread of the retained target. `EAGAIN` means that bytes
/// are still arriving; a later call goes on from there.
pub fn observe(
    proc: &mut Process,
    host: &mut dyn HostIO,
    owner_pid: u32,
    token: u32,
) -> Result<(), Errno> {
    let mut buffer = crate::IoBuffer::new();
    loop {
        let target = proc.prepared_exec_targets.get(token)?;
        owner_matches_ledger_pid(target.owner(), owner_pid)?;
        if target.is_fully_observed() {
            return target.observed_bytes().map(|_| ());
        }
        let next = target.observed_ranges.first().map_or(0, |&(start, end)| if start == 0 { end } else { 0 });
        if buffer.is_empty() {
            buffer = crate::IoBuffer::try_filled(target.size().min(64 * 1024), 0)?;
        }
        if read(proc, host, owner_pid, token, next as i64, &mut buffer)? == 0 {
            return Err(Errno::EIO);
        }
    }
}

/// The first `min(size, 4096)` bytes of a file, read through `handle`. That
/// is everything `parse_shebang` inspects; a short read decodes what arrived.
fn read_header(
    host: &mut dyn HostIO,
    handle: i64,
    size: usize,
) -> Result<([u8; SHEBANG_HEADER_MAX_BYTES], usize), Errno> {
    let want = size.min(SHEBANG_HEADER_MAX_BYTES);
    let mut header = [0u8; SHEBANG_HEADER_MAX_BYTES];
    let mut filled = 0usize;
    while filled < want {
        let read = target_pread(host, handle, &mut header[filled..want], filled as i64, None)?;
        if read == 0 {
            break;
        }
        if read > want - filled {
            return Err(Errno::EIO);
        }
        filled += read;
    }
    Ok((header, filled))
}

/// What the kernel decides a retained exec target is.
pub enum Admission {
    /// A WebAssembly program this kernel can run.
    Program,
    /// A `#!` script; the caller launches its interpreter instead.
    Script(Shebang),
    /// Not runnable here; each string names one reason.
    Refused(Vec<alloc::string::String>),
}

/// Decide what a retained target is, from the exact bytes it committed to:
/// a `#!` script, or else a program judged by `wasm-artifact`, including the
/// fork-artifact contract. The whole target has been read by now, so nothing
/// here touches the file again. A file version that passed before is not
/// parsed again (`PASSED`).
pub fn admit(
    proc: &Process,
    owner_pid: u32,
    token: u32,
    expected_abi: u32,
) -> Result<Admission, Errno> {
    admit_profile(proc, owner_pid, token, expected_abi, false)
}

pub(crate) fn admit_grouped(
    proc: &Process,
    owner_pid: u32,
    token: u32,
    expected_abi: u32,
) -> Result<Admission, Errno> {
    admit_profile(proc, owner_pid, token, expected_abi, true)
}

/// File versions whose bytes passed `admit_profile`, so that launching an
/// unchanged program again does not parse it again.
///
/// A version names exact bytes for ever (`snapshot_version`), and the
/// answer depends on nothing else but the ABI version, which is this kernel's,
/// and whether the program joins a memory group. Refusals are not kept. A
/// version whose slot another one took is checked again.
struct PassedVersions([AtomicU64; 256]);

static PASSED: PassedVersions = PassedVersions([const { AtomicU64::new(0) }; 256]);

impl PassedVersions {
    /// Never 0, which marks an empty slot. Versions stay below `i64::MAX`.
    fn key(version: NonZeroU64, grouped: bool) -> u64 {
        version.get() << 1 | u64::from(grouped)
    }

    /// Versions are handed out in order, so recent ones have distinct slots.
    fn slot(&self, key: u64) -> &AtomicU64 {
        &self.0[(key % self.0.len() as u64) as usize]
    }

    fn contains(&self, version: NonZeroU64, grouped: bool) -> bool {
        let key = Self::key(version, grouped);
        self.slot(key).load(Ordering::Relaxed) == key
    }

    fn insert(&self, version: NonZeroU64, grouped: bool) {
        let key = Self::key(version, grouped);
        self.slot(key).store(key, Ordering::Relaxed);
    }
}

/// The ABI contract of this kernel's build (`kernel_start`).
/// The ABI version can be the same across a change of the program surface; the
/// contract is not.
struct Contract {
    known: AtomicBool,
    words: [AtomicU64; 4],
}

static CONTRACT: Contract = Contract { known: AtomicBool::new(false), words: [const { AtomicU64::new(0) }; 4] };

/// Refuse programs built with another contract from now on. To be called once,
/// before the first program: versions that passed are not checked again.
pub fn set_program_contract(contract: [u8; 32]) {
    for (word, bytes) in CONTRACT.words.iter().zip(contract.as_chunks::<8>().0) {
        word.store(u64::from_le_bytes(*bytes), Ordering::Relaxed);
    }
    CONTRACT.known.store(true, Ordering::Release);
}

pub(crate) fn program_contract() -> Option<[u8; 32]> {
    CONTRACT.known.load(Ordering::Acquire).then(|| {
        let mut contract = [0; 32];
        for (bytes, word) in contract.as_chunks_mut::<8>().0.iter_mut().zip(&CONTRACT.words) {
            *bytes = word.load(Ordering::Relaxed).to_le_bytes();
        }
        contract
    })
}

fn admit_profile(
    proc: &Process,
    owner_pid: u32,
    token: u32,
    expected_abi: u32,
    grouped: bool,
) -> Result<Admission, Errno> {
    let bytes = artifact_bytes(proc, owner_pid, token)?;
    if let Some(script) = parse_shebang(&bytes[..bytes.len().min(SHEBANG_HEADER_MAX_BYTES)]) {
        return Ok(Admission::Script(script));
    }
    if let Some(malformed) = &proc.prepared_exec_targets.get(token)?.malformed {
        return Ok(Admission::Refused(alloc::vec![malformed.clone()]));
    }
    // The only ABI version the kernel launches programs of.
    let version = if expected_abi == wasm_posix_shared::ABI_VERSION {
        snapshot_version(proc.prepared_exec_targets.get(token)?)
    } else {
        None
    };
    if version.is_some_and(|version| PASSED.contains(version, grouped)) {
        return Ok(Admission::Program);
    }
    let contract = program_contract();
    let policy = wasm_artifact::ArtifactPolicy {
        expected_abi: Some(expected_abi),
        expected_abi_contract_digest: contract.as_ref().map(|contract| &contract[..]),
        // An unlinked object has not been instrumented, so the contract does
        // not apply to it; it fails as an executable for other reasons.
        fork_contract: wasm_artifact::ForkContractCheck::UnlessRelocatableObject,
        ..wasm_artifact::ArtifactPolicy::default()
    };
    let failures = match wasm_artifact::read_artifact_facts(bytes) {
        Ok(facts) => {
            let report = if grouped {
                wasm_artifact::grouped_memory::describe_failures(bytes, &facts, &policy)
            } else {
                wasm_artifact::policy::describe_facts_policy_failures(bytes, &facts, &policy)
            };
            let mut failures = report.failures;
            failures.extend(wasm_artifact::host_imports::refusal(&facts).map(|why| alloc::format!("the program {why}")));
            failures
        }
        Err(error) => alloc::vec![error.0],
    };
    if failures.is_empty() {
        if let Some(version) = version {
            PASSED.insert(version, grouped);
        }
        Ok(Admission::Program)
    } else {
        Ok(Admission::Refused(failures))
    }
}

/// Refuse a `posix_spawn` target before the child exists, so a launch that
/// cannot run never applies file actions (POSIX runs them exactly once, and
/// `posix_spawnp` retries the next PATH entry on `ENOENT`/`EACCES`). Checks
/// what a launch would: the path from the caller's CWD with execute
/// permission, a WebAssembly or `#!` header, and one `#!` level whose
/// interpreter must itself be a program (`ENOEXEC` otherwise). Retains
/// nothing.
///
/// `EAGAIN` means that bytes are still arriving, and that the caller asks
/// again. `opened`, 0 at first, keeps for that which of the two files this
/// spawn has opened already (`open_prepared_exec_target`).
pub fn probe_spawn_target(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
    path: &[u8],
    opened: &mut u8,
) -> Result<(), Errno> {
    let mut renew = |file: u8| core::mem::replace(opened, (*opened).max(file)) < file;
    let first = renew(1);
    match probe_one(proc, locks, host, path, first)? {
        None => Ok(()),
        Some(interpreter) => match probe_one(proc, locks, host, interpreter.as_bytes(), renew(2))? {
            None => Ok(()),
            Some(_) => Err(Errno::ENOEXEC),
        },
    }
}

/// `Ok(None)` for a program, `Ok(Some(interpreter))` for a script.
fn probe_one(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
    path: &[u8],
    renew: bool,
) -> Result<Option<alloc::string::String>, Errno> {
    let opened =
        crate::syscalls::open_prepared_exec_target(proc, host, wasm_posix_shared::flags::AT_FDCWD, path, 0, renew)?;
    let header = match proc.ofd_table.get(opened.ofd_ref.0) {
        Some(ofd) => {
            let handle = ofd.host_handle;
            let source = if crate::executable_backing::is_executable_handle(handle) {
                crate::executable_backing::verify_source(handle, host)
            } else { Ok(()) };
            let size = source.and_then(|()| exec_image_length(handle, &opened.stat)).and_then(|length| usize::try_from(length).map_err(|_| Errno::EOVERFLOW));
            size.and_then(|size| read_header(host, handle, size))
        }
        None => Err(Errno::EBADF),
    };
    let _ = crate::syscalls::release_prepared_exec_ofd_with_locks(proc, locks, host, opened.ofd_ref);
    let (header, filled) = header?;
    let header = &header[..filled];
    if header.starts_with(b"#!") {
        if let Some(script) = parse_shebang(header) {
            return Ok(Some(script.interpreter));
        }
    }
    if header.starts_with(b"\0asm") {
        Ok(None)
    } else {
        Err(Errno::ENOEXEC)
    }
}

pub fn cancel(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
    owner_pid: u32,
    token: u32,
) -> Result<(), Errno> {
    // A request that found this target ends with it.
    let _ = proc.exec_requests.take_for_target(token);
    let (ofd_ref, id) = {
        let target = proc
            .prepared_exec_targets
            .entries
            .get(&token)
            .ok_or(Errno::EINVAL)?;
        owner_matches_ledger_pid(target.owner, owner_pid)?;
        match target.retirement {
            TargetRetirement::Uncertain(error) => return Err(error),
            TargetRetirement::Closing => return Err(Errno::EBUSY),
            _ => (),
        }
        (target.ofd_ref, target.ofd_id)
    };
    if matches!(
        proc.prepared_exec_targets
            .entries
            .get(&token)
            .unwrap()
            .retirement,
        TargetRetirement::Live
    ) {
        let preclose =
            crate::syscalls::prepared_exec_cancel_needs_preclose(proc, token, ofd_ref, id)?;
        // Seal before entering HostIO, not after the callback returns. A
        // synchronous reentry must never read/commit this executable handle.
        proc.prepared_exec_targets
            .entries
            .get_mut(&token)
            .unwrap()
            .retirement = TargetRetirement::Closing;
        if preclose {
            proc.ofd_table.quarantine_exec_close(ofd_ref.0, id)?;
            match crate::syscalls::preclose_prepared_exec_target(proc, host, token, ofd_ref, id) {
                Ok(proof) => {
                    proc.prepared_exec_targets
                        .entries
                        .get_mut(&token)
                        .unwrap()
                        .retirement = TargetRetirement::Preclosed(proof)
                }
                Err(error) => {
                    proc.prepared_exec_targets
                        .entries
                        .get_mut(&token)
                        .unwrap()
                        .retirement = TargetRetirement::Uncertain(error);
                    return Err(error);
                }
            }
        } else {
            // No final native close can happen on this proven nonfinal or
            // kernel-backed regular reference. Preserve its normal teardown.
            if let Err(error) =
                crate::syscalls::release_prepared_exec_ofd_with_locks(proc, locks, host, ofd_ref)
            {
                proc.prepared_exec_targets
                    .entries
                    .get_mut(&token)
                    .unwrap()
                    .retirement = TargetRetirement::Uncertain(error);
                return Err(error);
            }
            proc.prepared_exec_targets.entries.remove(&token).unwrap();
            return Ok(());
        }
    }
    // Move actual proof custody onto this synchronous Rust stack while the
    // target/OFD remain sealed in their owners. A failed normal retirement
    // restores that same proof; no copied receipt or raw-number retry exists.
    let TargetRetirement::Preclosed(proof) = core::mem::replace(
        &mut proc
            .prepared_exec_targets
            .entries
            .get_mut(&token)
            .unwrap()
            .retirement,
        TargetRetirement::Closing,
    ) else {
        unreachable!()
    };
    if let Err(error) =
        crate::syscalls::release_preclosed_prepared_exec_target(proc, locks, host, &proof)
    {
        proc.prepared_exec_targets
            .entries
            .get_mut(&token)
            .unwrap()
            .retirement = TargetRetirement::Preclosed(proof);
        return Err(error);
    }
    proc.prepared_exec_targets.entries.remove(&token).unwrap();
    Ok(())
}

fn metadata_matches(prepared: &WasmStat, live: &WasmStat) -> bool {
    prepared.st_dev == live.st_dev
        && prepared.st_ino == live.st_ino
        && prepared.st_mode == live.st_mode
        && prepared.st_uid == live.st_uid
        && prepared.st_gid == live.st_gid
        && prepared.st_size == live.st_size
        && prepared.st_mtime_sec == live.st_mtime_sec
        && prepared.st_mtime_nsec == live.st_mtime_nsec
}

fn mount_matches(prepared: &WasmStatfs, live: &WasmStatfs) -> bool {
    prepared.f_type == live.f_type
        && prepared.f_fsid == live.f_fsid
        && prepared.f_flags == live.f_flags
}

fn has_credential_transition(target: &PreparedExecTarget) -> Result<bool, Errno> {
    if target.is_script()? || target.stat().st_mode & (S_ISUID | S_ISGID) == 0 {
        return Ok(false);
    }
    let proposal = crate::syscalls::propose_set_id_transition(target.stat(), target.statfs());
    Ok(proposal.effective_uid.is_some() || proposal.effective_gid.is_some())
}

fn validate_stable_privileged_source(target: &PreparedExecTarget) -> Result<(), Errno> {
    if target.statfs().f_flags & ST_NOSUID != 0 {
        return Ok(());
    }
    match target.file_id() {
        Some(FileId::Host { dev, ino })
            if dev == target.stat().st_dev && ino == target.stat().st_ino && ino != 0 =>
        {
            Ok(())
        }
        _ => Err(Errno::ENOTSUP),
    }
}

fn revalidate(
    proc: &Process,
    host: &mut dyn HostIO,
    target: &PreparedExecTarget,
) -> Result<(), Errno> {
    let expected = target.observed_bytes()?;
    let handle = retained_host_handle(proc, target)?;
    if let PreparedExecBacking::Supplied = target.backing {
        // No file, no mount and no other writer that could have changed it.
        return Ok(());
    }
    let is_kernel_fs = is_kernel_fs_file_handle(handle);
    let is_pair = crate::executable_backing::is_executable_handle(handle);
    let source_generation = match target.backing {
        PreparedExecBacking::Source | PreparedExecBacking::Supplied => None,
        PreparedExecBacking::Derived { source_generation } => source_generation,
    };
    let before = target_fstat(host, handle)?;
    if !metadata_matches(target.stat(), &before) {
        return Err(Errno::ETXTBSY);
    }
    // An unchanged file version, or for a bound pair unchanged source and
    // image generations, already proves the bytes are the ones observed.
    // Re-reading and re-hashing them would only repeat that proof. A file
    // without a version keeps the full check below.
    let unchanged_snapshot = current_snapshot_version(host, target, handle).is_some();
    let tracked_pair = is_pair
        && source_generation.is_some()
        && crate::executable_backing::image_generation(handle)?.is_some();

    let credential_bearing = has_credential_transition(target)?;
    if credential_bearing {
        validate_stable_privileged_source(target)?;
    }
    // The rootfs overlay and the tmpfs scratch mounts are fixed in-kernel
    // mounts; they cannot remount under the kernel, so their mount identity is
    // the prepared value by construction. Host mounts are still re-checked for
    // a remount race.
    let live = if is_pair {
        if crate::executable_backing::source_generation(handle)? != source_generation { return Err(Errno::ETXTBSY); }
        if tracked_pair {
            crate::executable_backing::source_stat(handle, host)?;
        } else {
            crate::executable_backing::verify_source(handle, host)?;
        }
        crate::executable_backing::source_statfs(handle, host)?
    } else if is_kernel_fs {
        *target.statfs()
    } else {
        host.host_fstatfs(handle).map_err(|_| Errno::ENOTSUP)?
    };
    if !mount_matches(target.statfs(), &live) {
        return Err(Errno::ETXTBSY);
    }

    let mut offset = 0usize;
    let mut scratch = [0u8; 64 * 1024];
    while !(unchanged_snapshot || tracked_pair) && offset < expected.len() {
        let wanted = scratch.len().min(expected.len() - offset);
        let read = target_pread(host, handle, &mut scratch[..wanted], offset as i64, None)?;
        if read == 0 || read > wanted || scratch[..read] != expected[offset..offset + read] {
            return Err(Errno::ETXTBSY);
        }
        offset += read;
    }
    if is_pair {
        if tracked_pair {
            crate::executable_backing::source_stat(handle, host)?;
        } else {
            crate::executable_backing::verify_source(handle, host)?;
        }
        if crate::executable_backing::source_generation(handle)? != source_generation
            || !mount_matches(target.statfs(), &crate::executable_backing::source_statfs(handle, host)?) {
            return Err(Errno::ETXTBSY);
        }
    }
    let after = target_fstat(host, handle)?;
    if !metadata_matches(target.stat(), &after) {
        return Err(Errno::ETXTBSY);
    }
    if is_pair {
        crate::executable_backing::validate_image(handle, host)?;
        if crate::executable_backing::source_generation(handle)? != source_generation { return Err(Errno::ETXTBSY); }
    }
    Ok(())
}

fn exec_image_length(handle: i64, source: &WasmStat) -> Result<u64, Errno> {
    if crate::executable_backing::is_executable_handle(handle) { crate::executable_backing::image_size(handle) }
    else { Ok(source.st_size) }
}

/// The credentials the committed image runs with.
///
/// `grouped` is whether the image is a grouped build, which commits only
/// into a memory group. Set-user-ID and set-group-ID bits are ignored for
/// it: every member of the group can read and write the image's memory, so
/// credentials gained there would be shared with the members, not held by
/// the program. Linux ignores the bits for the same reason when a process
/// is traced, and on a `nosuid` mount.
fn proposed_credentials(
    proc: &Process,
    target: &PreparedExecTarget,
    grouped: bool,
) -> Result<crate::credentials::Credentials, Errno> {
    let mut candidate = proc.credentials().clone();
    if !grouped && !target.is_script()? {
        let proposal = crate::syscalls::propose_set_id_transition(target.stat(), target.statfs());
        if let Some(uid) = proposal.effective_uid {
            candidate.euid = uid;
        }
        if let Some(gid) = proposal.effective_gid {
            candidate.egid = gid;
        }
    }
    candidate.suid = candidate.euid;
    candidate.sgid = candidate.egid;
    Ok(candidate)
}

fn finish_commit(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
    target: PreparedExecTarget,
    caller_tid: Option<u32>,
    arguments: Option<(ProcessStrings, ProcessStrings)>,
) -> Result<(), Errno> {
    let next_generation = proc
        .exec_generation
        .checked_add(1)
        .ok_or(Errno::EOVERFLOW)?;
    revalidate(proc, host, &target)?;
    // Read the data model of the image that is about to replace this address
    // space, BEFORE the point of no return below, so a target whose bytes are
    // unreadable or drifted fails the exec outright instead of committing an
    // image under the outgoing image's width.
    let image = target.observed_bytes()?;
    let image_pointer_width = wasm_artifact::detect_pointer_width(image);
    let grouped_artifact = crate::group_layout::Artifact::read(image).ok();
    let credentials = proposed_credentials(proc, &target, grouped_artifact.is_some())?;
    // The outgoing image still needs its own held-mutex list during teardown.
    // Reserve a fresh head before committing so ENOMEM leaves that image live.
    let psync_head = wasm_artifact::program_extensions::declares_psync(image)
        .then(crate::psync::HeldHead::try_new)
        .transpose()?;
    let polls_signals = wasm_artifact::program_extensions::declares_signal_polls(image);
    match caller_tid {
        Some(tid) => crate::syscalls::commit_exec_state_with_locks(proc, locks, host, tid)?,
        None => crate::syscalls::commit_spawn_exec_state_with_locks(proc, locks, host)?,
    }
    // Linux names the task after the exec'd file (/proc/PID/comm,
    // PR_GET_NAME); commit_exec_state cleared the previous image's name.
    proc.thread_name = crate::procfs::comm_for_exec_path(&target.diagnostic_path);
    proc.secure_exec = credentials.euid != credentials.ruid || credentials.egid != credentials.rgid;
    proc.install_credentials(credentials);
    // The image is committed here and nowhere else, so the address space's
    // pointer width is replaced here and nowhere else: after the outgoing
    // image has stopped being the one that runs, and before the host launches
    // the incoming one. An exec may legitimately change the width.
    proc.pointer_width = image_pointer_width;
    proc.grouped_artifact = grouped_artifact;
    proc.psync_admitted = psync_head.is_some();
    proc.psync_main_head = psync_head;
    proc.polls_signals = polls_signals;
    // The host registers the incoming image's channel before that image runs;
    // the outgoing one's address means nothing to it.
    proc.main_channel_addr = 0;
    proc.thread_slots = Default::default();
    proc.thread_root = None;
    proc.libraries = Default::default();
    if let Some(layout) = target.layout {
        layout.install(proc);
    }
    proc.exec_generation = next_generation;
    proc.entropy_reads.clear();

    // The program gets the arguments its request ended up with. Requests of
    // the outgoing image's other threads end with that image.
    if let Some((argv, envp)) = arguments {
        proc.argv = argv;
        proc.environ = envp;
    }
    proc.exec_requests.clear();

    // A committed image cannot recover from a descriptor-sized allocation
    // failure. Pop each remaining exact target before releasing its OFD.
    while let Some((_, stale)) = proc.prepared_exec_targets.entries.pop_first() {
        release_target(proc, locks, host, &stale);
    }
    Ok(())
}

pub fn commit_process(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
    pid: u32,
    caller_tid: u32,
    token: u32,
) -> Result<(), Errno> {
    if proc.prepared_exec_targets.has_retiring() {
        return Err(Errno::EBUSY);
    }
    let target = proc.prepared_exec_targets.take(token)?;
    let validation = target
        .owner()
        .validate_process(pid, caller_tid, proc.exec_generation);
    commit_taken_target(proc, locks, host, target, validation, Some(caller_tid))
}

fn commit_taken_target(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
    target: PreparedExecTarget,
    validation: Result<(), Errno>,
    caller_tid: Option<u32>,
) -> Result<(), Errno> {
    // The request ends with its target, committed or refused.
    let arguments = proc.exec_requests.take_for_target(target.token);
    if let Err(error) = validation {
        release_target(proc, locks, host, &target);
        return Err(error);
    }
    let ofd_ref = target.ofd_ref();
    let result = finish_commit(proc, locks, host, target, caller_tid, arguments);
    // The committed image keeps the lease it was executed through, for its
    // whole life (`Process::exe`); the image it replaced gives its own up.
    // A refused commit keeps nothing.
    let released = match result {
        Ok(()) => proc.exe.replace(ofd_ref),
        Err(_) => Some(ofd_ref),
    };
    if let Some(released) = released {
        let _ = crate::syscalls::release_prepared_exec_ofd_with_locks(proc, locks, host, released);
    }
    result
}

pub fn commit_spawn(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
    parent_pid: u32,
    child_pid: u32,
    token: u32,
) -> Result<(), Errno> {
    if proc.prepared_exec_targets.has_retiring() {
        return Err(Errno::EBUSY);
    }
    let target = proc.prepared_exec_targets.take(token)?;
    let validation = target
        .owner()
        .validate_spawn(parent_pid, child_pid, proc.exec_generation);
    commit_taken_target(proc, locks, host, target, validation, None)
}

pub fn commit_initial(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
    pid: u32,
    token: u32,
) -> Result<(), Errno> {
    if proc.prepared_exec_targets.has_retiring() { return Err(Errno::EBUSY); }
    let target = proc.prepared_exec_targets.take(token)?;
    let validation = target.owner().validate_process(pid, pid, proc.exec_generation)
        .and_then(|()| {
            if proc.pid != pid || proc.exec_generation != 0 || proc.exe.is_some()
                || proc.spawn_publication_pending || proc.main_channel_addr != 0 {
                return Err(Errno::EINVAL);
            }
            crate::syscalls::check_prepared_exec_stat(proc, target.stat())
        });
    commit_taken_target(proc, locks, host, target, validation, None)
}

/// Make `opened` the image's executable (`Process::exe`), releasing the one it
/// replaces.
fn install_exe(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
    opened: OpenFileDescRef,
) {
    proc.grouped_artifact = None;
    if let Some(previous) = proc.exe.replace(opened) {
        let _ = crate::syscalls::release_prepared_exec_ofd_with_locks(proc, locks, host, previous);
    }
}

/// Attach the executable a HOST launched this process from, when the host
/// named it by a path in the process's namespace (a spawn from the VFS).
///
/// The path is resolved and judged as the process itself would `execve` it --
/// its CWD, search permission, a regular file with execute permission -- so
/// what `/proc/self/exe` then names is what a guest exec of the same path
/// would have run. An exec or `posix_spawn` never comes here: its commit
/// keeps the target it already resolved.
pub fn attach_exe_path(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
    path: &[u8],
) -> Result<(), Errno> {
    if proc.prepared_exec_targets.has_retiring() {
        return Err(Errno::EBUSY);
    }
    let opened = crate::syscalls::open_prepared_exec_target(
        proc,
        host,
        wasm_posix_shared::flags::AT_FDCWD,
        path,
        0,
        false,
    )?;
    install_exe(proc, locks, host, opened.ofd_ref);
    Ok(())
}

/// Attach the executable a HOST launched this process from when the host
/// supplied the program's bytes itself and no file in the namespace holds
/// them: `handle` is a host file handle onto those bytes, read through
/// `host_pread` like any host file, never copied into kernel memory.
///
/// The kernel owns `handle` from this call on, refused or not: a refusal
/// closes it, and an accepted one is closed by the ordinary host-handle
/// release when the last description of it goes (the image's exit or exec,
/// and every `/proc/self/exe` descriptor a process opened). That is what lets
/// the host drop its bytes at exactly the moment nothing can read them.
///
/// `name` is the diagnostic name the host launched it under. The bytes have
/// no name in the namespace, which is what Linux's ` (deleted)` says of an
/// executable whose file has no names left, so the description's path carries
/// that marker from the start.
pub fn attach_exe_host_handle(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
    handle: i64,
    name: &[u8],
) -> Result<(), Errno> {
    if proc.prepared_exec_targets.has_retiring() {
        return Err(Errno::EBUSY);
    }
    if handle < 0 {
        return Err(Errno::EBADF);
    }
    let refuse = |host: &mut dyn HostIO, error: Errno| {
        let _ = host.host_close(handle);
        Err(error)
    };
    if name.is_empty() || name.len() > platform_limits::PATH_MAX_BYTES || name.contains(&0) {
        return refuse(host, Errno::EINVAL);
    }
    let stat = match crate::hostdir::fstat(host, handle) {
        Ok(stat) => stat,
        Err(error) => return refuse(host, error),
    };
    if stat.st_mode & wasm_posix_shared::mode::S_IFMT != wasm_posix_shared::mode::S_IFREG {
        return refuse(host, Errno::EINVAL);
    }
    let path_length = name.len().checked_add(crate::procfs::EXE_DELETED_SUFFIX.len()).ok_or(Errno::ENOMEM);
    let mut path = match path_length.and_then(crate::IoBuffer::try_with_capacity) {
        Ok(path) => path,
        Err(error) => return refuse(host, error),
    };
    path.extend_from_slice(name);
    path.extend_from_slice(crate::procfs::EXE_DELETED_SUFFIX);
    let mut prepared = match proc.ofd_table.prepare(
        FileType::Regular,
        wasm_posix_shared::flags::O_RDONLY,
        &path,
    ) {
        Ok(prepared) => prepared,
        Err(error) => return refuse(host, error),
    };
    prepared.value_mut().file_id = (stat.st_ino != 0).then_some(FileId::Host {
        dev: stat.st_dev,
        ino: stat.st_ino,
    });
    let index = proc.ofd_table.publish(prepared, handle);
    install_exe(proc, locks, host, OpenFileDescRef(index));
    Ok(())
}

/// Decide the memory layout of a target that has been read completely. Its
/// commit installs it.
pub fn lay_out(
    proc: &mut Process,
    owner_pid: u32,
    token: u32,
    limits: Limits,
) -> Result<ProcessLayout, Errno> {
    let limits = limits.of_next(proc);
    let target = proc.prepared_exec_targets.get_mut(token)?;
    owner_matches_ledger_pid(target.owner(), owner_pid)?;
    let layout = ProcessLayout::of(target.observed_bytes()?, limits)?;
    target.layout = Some(layout);
    Ok(layout)
}

/// Decide and install the memory layout of the program that
/// [`attach_exe_host_handle`] gave a new process. Its bytes are read only for
/// this; the host keeps the program.
pub fn lay_out_host_program(
    proc: &mut Process,
    host: &mut dyn HostIO,
    limits: Limits,
) -> Result<ProcessLayout, Errno> {
    if proc.exec_generation != 0 || proc.main_channel_addr != 0 {
        return Err(Errno::EBUSY);
    }
    let program = attached_program(proc, host, false)?;
    let layout = ProcessLayout::of(&program, limits)?;
    if wasm_artifact::program_extensions::declares_psync(&program) {
        proc.admit_psync()?;
    }
    proc.polls_signals = wasm_artifact::program_extensions::declares_signal_polls(&program);
    proc.pointer_width = layout.pointer_width;
    layout.install(proc);
    Ok(layout)
}

/// What the kernel looks at of a program that the host supplied as bytes: a
/// module with the same sections, but without custom sections that are not
/// ours and, unless `with_data`, without the data. Debug information and data
/// can be most of a program, and the host keeps those bytes already.
///
/// WHY not an `IoBuffer`: that budget limits data the kernel keeps for files,
/// pipes and sockets, and charges two bytes for each. This copy is gone when
/// the caller has read it, like the bytes of an exec target
/// ([`PreparedExecTarget`]), so a program that can be exec'd can also be
/// started by the host.
fn attached_program(
    proc: &Process, host: &mut dyn HostIO, with_data: bool,
) -> Result<Vec<u8>, Errno> {
    const CUSTOM: u8 = 0;
    const DATA: u8 = 11;
    const OURS: &[u8] = b"kandelo";
    let exe = proc.exe.ok_or(Errno::ENOENT)?;
    let handle = proc.ofd_table.get(exe.0).ok_or(Errno::EBADF)?.host_handle;
    let size = usize::try_from(target_fstat(host, handle)?.st_size).map_err(|_| Errno::EFBIG)?;
    if size > platform_limits::MAX_REPORTABLE_TRANSFER_BYTES {
        return Err(Errno::EFBIG);
    }
    let mut fill = |at: usize, out: &mut [u8]| fill(host, handle, at, out);
    // Its header, and then every section that is kept.
    let mut at = size.min(8);
    let mut kept = alloc::vec![(0, at)];
    while at < size {
        // The section's number and length, and for a custom one the length of
        // its name and how the name begins.
        let mut head = [0; 1 + 5 + 5 + OURS.len()];
        let known = head.len().min(size - at);
        fill(at, &mut head[..known])?;
        let section = section_length(&head[1..])
            .filter(|&(length, bytes)| length <= size.saturating_sub(at + 1 + bytes))
            .map(|(length, bytes)| (at + 1 + bytes + length, &head[1 + bytes..]));
        let (end, keep) = match section {
            Some((end, name)) => (end, match head[0] {
                CUSTOM => section_length(name).is_some_and(|(_, bytes)| name[bytes..].starts_with(OURS)),
                DATA => with_data,
                _ => true,
            }),
            // Whoever reads the program finds out what is wrong with it.
            None => (size, true),
        };
        match kept.last_mut() {
            Some((_, before)) if keep && *before == at => *before = end,
            _ if keep => kept.push((at, end)),
            _ => {}
        }
        at = end;
    }
    let length = kept.iter().map(|&(from, to)| to - from).sum();
    let mut program = Vec::new();
    program.try_reserve_exact(length).map_err(|_| Errno::ENOMEM)?;
    program.resize(length, 0);
    let mut rest = &mut program[..];
    for (from, to) in kept {
        let (section, others) = rest.split_at_mut(to - from);
        fill(from, section)?;
        rest = others;
    }
    Ok(program)
}

/// An unsigned 32-bit LEB128 number, and how many bytes it has.
fn section_length(bytes: &[u8]) -> Option<(usize, usize)> {
    let mut value = 0u64;
    for (index, &byte) in bytes.iter().take(5).enumerate() {
        value |= u64::from(byte & 0x7f) << (7 * index);
        if byte & 0x80 == 0 {
            return u32::try_from(value).ok().map(|value| (value as usize, index + 1));
        }
    }
    None
}

/// Release the executable the ending image ran (`Process::exe`). Process exit
/// is where an image ends without a successor; an exec commit releases the
/// outgoing image's lease itself.
pub fn release_process_exe(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
) {
    if let Some(exe) = proc.exe.take() {
        let _ = crate::syscalls::release_prepared_exec_ofd_with_locks(proc, locks, host, exe);
    }
}

pub fn drain_prepared_exec_targets(
    proc: &mut Process,
    locks: &mut AdvisoryLockManager,
    host: &mut dyn HostIO,
) {
    proc.exec_requests.clear();
    let targets: Vec<_> = proc.prepared_exec_targets.drain().collect();
    for target in targets {
        release_target(proc, locks, host, &target);
    }
}

impl Default for PreparedExecLedger {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PreparedExecLedger, PreparedExecOwner, PreparedExecTarget, SHEBANG_HEADER_MAX_BYTES,
        parse_shebang,
    };
    use crate::fd::OpenFileDescRef;
    use crate::lock::{FileId, OfdId};
    use wasm_posix_shared::{Errno, WasmStat, WasmStatfs};
    /// Flatten a decoded shebang into borrowed fields for terse assertions.
    fn decode(bytes: &[u8]) -> Option<(alloc::string::String, Option<alloc::string::String>)> {
        parse_shebang(bytes).map(|shebang| (shebang.interpreter, shebang.argument))
    }

    #[test]
    fn rejects_non_shebang_and_too_short_inputs() {
        // Fewer than two bytes, or without the exact `#!` magic, is never a
        // script — byte-for-byte with the former `parseShebang`.
        assert!(decode(b"").is_none());
        assert!(decode(b"#").is_none());
        assert!(decode(b"!/bin/sh").is_none());
        assert!(decode(b"#x/bin/sh").is_none());
        assert!(decode(b"\0asm").is_none());
        // The two-byte prefix present but nothing else → empty line → None.
        assert!(decode(b"#!").is_none());
    }

    #[test]
    fn splits_interpreter_and_single_argument() {
        assert_eq!(
            decode(b"#!/bin/sh\n"),
            Some(("/bin/sh".into(), None)),
        );
        assert_eq!(
            decode(b"#!/bin/exact-interpreter --script-flag\nignored body\n"),
            Some((
                "/bin/exact-interpreter".into(),
                Some("--script-flag".into()),
            )),
        );
        // The remainder after the first whitespace run is one single argument,
        // internal spaces preserved.
        assert_eq!(
            decode(b"#!/usr/bin/env python -u -B\n"),
            Some(("/usr/bin/env".into(), Some("python -u -B".into()))),
        );
    }

    #[test]
    fn strips_one_trailing_carriage_return_and_surrounding_whitespace() {
        // `/\r$/` removes the CRLF carriage return the newline scan leaves.
        assert_eq!(
            decode(b"#!/bin/sh\r\n"),
            Some(("/bin/sh".into(), None)),
        );
        // `.trim()` removes leading and trailing whitespace around the line.
        assert_eq!(
            decode(b"#!  \t /bin/sh -x \t \n"),
            Some(("/bin/sh".into(), Some("-x".into()))),
        );
    }

    #[test]
    fn treats_a_line_with_only_whitespace_as_no_shebang() {
        // `#!` followed by only spaces/tabs trims to empty → no match → None.
        assert!(decode(b"#!   \n").is_none());
        assert!(decode(b"#!\t \r\n").is_none());
    }

    #[test]
    fn caps_the_interpreter_line_scan_at_four_kib() {
        // A newline beyond index 4096 is never seen; the interpreter token is
        // taken from the first 4096 bytes exactly as the host bound did.
        let mut bytes = alloc::vec::Vec::new();
        bytes.extend_from_slice(b"#!");
        bytes.extend(core::iter::repeat(b'a').take(8192));
        bytes.push(b'\n');
        let (interpreter, argument) = decode(&bytes).unwrap();
        assert_eq!(interpreter.len(), SHEBANG_HEADER_MAX_BYTES - 2);
        assert!(argument.is_none());
        assert!(interpreter.bytes().all(|byte| byte == b'a'));
    }

    #[test]
    fn rejects_an_argument_containing_an_internal_line_terminator() {
        // `.*` cannot cross a bare CR, so JS `$` fails and the whole line does
        // not match: the result is None (not a truncated argument).
        assert!(decode(b"#!/bin/sh a\rb\n").is_none());
        // A CR consumed inside the interpreter/argument whitespace run is fine.
        assert_eq!(
            decode(b"#!/bin/sh\rarg\n"),
            Some(("/bin/sh".into(), Some("arg".into()))),
        );
    }


    fn stat() -> WasmStat {
        WasmStat {
            st_dev: 7,
            st_ino: 11,
            st_mode: wasm_posix_shared::mode::S_IFREG | 0o755,
            st_nlink: 1,
            st_uid: 1000,
            st_gid: 1000,
            st_size: 4,
            st_atime_sec: 0,
            st_atime_nsec: 0,
            st_mtime_sec: 1,
            st_mtime_nsec: 2,
            st_ctime_sec: 3,
            st_ctime_nsec: 4,
            _pad: 0,
            st_rdev: 0,
            st_blksize: 0,
            st_blocks: 0,
        }
    }

    fn statfs() -> WasmStatfs {
        WasmStatfs {
            f_type: 1,
            f_bsize: 4096,
            f_blocks: 1,
            f_bfree: 0,
            f_bavail: 0,
            f_files: 1,
            f_ffree: 0,
            f_fsid: 19,
            f_namelen: 255,
            f_frsize: 4096,
            f_flags: wasm_posix_shared::statfs_flags::ST_NOSUID,
            _pad: 0,
        }
    }

    fn target(owner: PreparedExecOwner, index: usize, id: u64) -> PreparedExecTarget {
        PreparedExecTarget::new(
            owner,
            OpenFileDescRef(index),
            OfdId(id),
            Some(FileId::Host { dev: 7, ino: 11 }),
            stat(),
            statfs(),
            b"/bin/program".to_vec(),
        )
        .unwrap()
    }

    #[test]
    fn tokens_are_positive_monotonic_one_shot_authority() {
        let owner = PreparedExecOwner::Process {
            pid: 41,
            caller_tid: 43,
            generation: 9,
        };
        let mut ledger = PreparedExecLedger::new();
        let first = ledger.insert(target(owner, 3, 101)).unwrap();
        let second = ledger.insert(target(owner, 4, 102)).unwrap();

        assert!(first > 0);
        assert_eq!(second, first + 1);
        assert_eq!(ledger.take(first).unwrap().ofd_id(), OfdId(101));
        assert!(matches!(ledger.take(first), Err(Errno::EINVAL)));
        assert_eq!(ledger.take(second).unwrap().ofd_id(), OfdId(102));
        assert!(ledger.is_empty());
    }

    #[test]
    fn preparation_uses_the_exact_observed_lease_without_changing_source_authority() {
        use crate::program_preparation::{PreparationLimits, PreparationProfile};
        let original = include_bytes!("../../../abi/program-fixtures/v56/raw-fork.wasm");
        let mut metadata = stat();
        metadata.st_size = original.len() as u64;
        metadata.st_mode |= wasm_posix_shared::mode::S_ISUID;
        let mut process = crate::process::Process::new(41);
        let owner = PreparedExecOwner::Process { pid: 41, caller_tid: 43, generation: 0 };
        let target = PreparedExecTarget::new(owner, OpenFileDescRef(0), OfdId(101),
            Some(FileId::Host { dev: 7, ino: 11 }), metadata, statfs(), b"/never/reopen/this/path").unwrap();
        let token = process.prepared_exec_targets.insert(target).unwrap();
        let profile = PreparationProfile { preparer_sha256: [1; 32], optimizer_sha256: None, options_sha256: [2; 32],
            dependency_closure_sha256: [3; 32], program_contract_sha256: wasm_artifact::facts::read_custom_section(
                original, wasm_artifact::ABI_CONTRACT_SECTION).unwrap().try_into().unwrap(), program_abi: wasm_posix_shared::ABI_VERSION };
        let limits = PreparationLimits { source_bytes: 1024 * 1024, original_bytes: 1024 * 1024,
            output_bytes: 4 * 1024 * 1024, metadata_bytes: 1024 * 1024, metadata_work_items: 1_000_000 };
        assert_eq!(super::preparation_plan(&process, 41, token, profile, limits), Err(Errno::EINVAL));
        process.prepared_exec_targets.get_mut(token).unwrap().record_read(0, original).unwrap();
        let plan = super::preparation_plan(&process, 41, token, profile, limits).unwrap();
        plan.verify_original(original).unwrap();
        assert_eq!(super::preparation_plan(&process, 42, token, profile, limits), Err(Errno::ESRCH));
        let retained = process.prepared_exec_targets.get(token).unwrap();
        assert!(super::metadata_matches(retained.stat(), &metadata));
        assert_eq!(retained.ofd_ref(), OpenFileDescRef(0));
        assert_eq!(retained.owner(), owner);
        assert_eq!(retained.observed_bytes().unwrap(), original);
        assert_eq!(process.exec_generation, 0);
        assert!(process.exe.is_none());
        process.prepared_exec_targets.get_mut(token).unwrap().mark_content_drifted();
        assert_eq!(super::preparation_plan(&process, 41, token, profile, limits), Err(Errno::ETXTBSY));
        process.prepared_exec_targets.take(token).unwrap();
        assert_eq!(super::preparation_plan(&process, 41, token, profile, limits), Err(Errno::EINVAL));
    }

    #[test]
    fn token_allocator_exhausts_before_signed_wrap_or_reuse() {
        let owner = PreparedExecOwner::Process {
            pid: 1,
            caller_tid: 1,
            generation: 0,
        };
        let mut ledger = PreparedExecLedger::new();
        ledger.set_next_token_for_test(i32::MAX as u32);

        assert_eq!(ledger.insert(target(owner, 0, 1)).unwrap(), i32::MAX as u32,);
        assert_eq!(ledger.insert(target(owner, 1, 2)), Err(Errno::EOVERFLOW),);
    }

    #[test]
    fn owner_validation_binds_pid_tid_generation_and_spawn_launch() {
        let process_owner = PreparedExecOwner::Process {
            pid: 7,
            caller_tid: 9,
            generation: 11,
        };
        assert_eq!(process_owner.validate_process(7, 9, 11), Ok(()));
        assert_eq!(process_owner.validate_process(8, 9, 11), Err(Errno::ESRCH),);
        assert_eq!(
            process_owner.validate_process(7, 10, 11),
            Err(Errno::EINVAL),
        );
        assert_eq!(process_owner.validate_process(7, 9, 12), Err(Errno::EINVAL),);

        let spawn_owner = PreparedExecOwner::Spawn {
            parent_pid: 3,
            child_pid: 5,
            launch: 13,
        };
        assert_eq!(spawn_owner.validate_spawn(3, 5, 13), Ok(()));
        assert_eq!(spawn_owner.validate_spawn(3, 6, 13), Err(Errno::ESRCH),);
        assert_eq!(spawn_owner.validate_spawn(3, 5, 14), Err(Errno::EINVAL),);
    }
}

/// Only direct byte-supplied host roots lack the metadata retained at normal
/// exec commit. Read their attached object without changing its file offset.
pub(crate) fn attached_group_artifact(proc: &Process, host: &mut dyn HostIO) -> Result<crate::group_layout::Artifact, Errno> {
    if let Some(artifact) = proc.grouped_artifact { return Ok(artifact); }
    crate::group_layout::Artifact::read(&attached_program(proc, host, true)?)
}
