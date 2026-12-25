//! What a program asked for when it called `execve` or `execveat`.
//!
//! The kernel reads the pathname, `argv` and `envp` out of the caller's
//! memory once, checks them against the limits process startup has, and keeps
//! the owned copy. Everything after that uses the copy, so another thread of
//! the caller cannot change what was checked.

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use wasm_posix_shared::flags::{AT_EMPTY_PATH, AT_FDCWD};
use wasm_posix_shared::{Errno, platform_limits, process_metadata_contract};

use crate::guest_ptr::{GuestWindow, native_pointer};
use crate::ofd::FileType;
use crate::process::{HostIO, Process};

/// The bytes `argv` and the environment take up in a new program's memory:
/// every string with its NUL, a pointer to each, and the null pointer that
/// ends each list. `ARG_MAX` limits the total.
pub struct StartupBudget {
    pointer_width: usize,
    used: usize,
}

impl StartupBudget {
    pub fn new(pointer_width: u8) -> Self {
        let pointer_width = usize::from(pointer_width);
        Self { pointer_width, used: 2 * pointer_width }
    }

    /// Count one string of `length` bytes, or `E2BIG`.
    pub fn add(&mut self, length: usize) -> Result<(), Errno> {
        if length > platform_limits::PROCESS_METADATA_ENTRY_MAX_BYTES {
            return Err(Errno::E2BIG);
        }
        self.used += self.pointer_width + length + 1;
        if self.used > platform_limits::ARG_MAX_BYTES {
            return Err(Errno::E2BIG);
        }
        Ok(())
    }
}

/// The caller's own arguments: guest addresses, not yet read.
#[derive(Clone, Copy, Debug)]
pub struct ExecArguments {
    pub dirfd: i32,
    pub path: u64,
    pub argv: u64,
    pub envp: u64,
    pub flags: u32,
}

/// One checked request.
#[derive(Debug, PartialEq, Eq)]
pub struct ExecRequest {
    /// The pathname exactly as the caller gave it.
    path: Vec<u8>,
    /// The program's full name, for a script's interpreter and for messages.
    /// Never authority: the target is found through `path`.
    name: Vec<u8>,
    argv: Vec<Vec<u8>>,
    envp: Vec<Vec<u8>>,
}

impl ExecRequest {
    /// Read and check one request. Nothing about the process changes.
    pub fn read(
        proc: &Process,
        host: &mut dyn HostIO,
        arguments: ExecArguments,
    ) -> Result<Self, Errno> {
        let mut reader = Reader {
            host,
            pid: proc.pid as i32,
            pointers: GuestWindow::new()?,
            strings: GuestWindow::new()?,
            pointer_width: proc.pointer_width,
            budget: StartupBudget::new(proc.pointer_width),
        };
        let path = reader.path(arguments.path)?;
        let argv = reader.strings(arguments.argv, platform_limits::PROCESS_STARTUP_MAX_ARGV_COUNT)?;
        let envp = reader.strings(arguments.envp, platform_limits::PROCESS_STARTUP_MAX_ENVP_COUNT)?;
        let name = full_name(proc, arguments.dirfd, &path, arguments.flags)?;
        Ok(Self { path, name, argv, envp })
    }

    /// Entry `index` of what `kind` names (`process_metadata_contract`), or
    /// `None` past the last one. The path and the name come in pieces that fit
    /// one transfer, because a name has no limit: the working directory it may
    /// start with can be any depth.
    pub fn entry(&self, kind: u32, index: usize) -> Result<Option<&[u8]>, Errno> {
        let list = match kind {
            process_metadata_contract::KIND_ARGV => &self.argv,
            process_metadata_contract::KIND_ENVIRONMENT => &self.envp,
            process_metadata_contract::KIND_EXEC_PATH => return Ok(piece(&self.path, index)),
            process_metadata_contract::KIND_EXEC_NAME => return Ok(piece(&self.name, index)),
            _ => return Err(Errno::EINVAL),
        };
        Ok(list.get(index).map(Vec::as_slice))
    }
}

fn piece(bytes: &[u8], index: usize) -> Option<&[u8]> {
    bytes.chunks(platform_limits::PROCESS_METADATA_ENTRY_MAX_BYTES).nth(index)
}

struct Reader<'a> {
    host: &'a mut dyn HostIO,
    pid: i32,
    // The pointer array and the strings are usually on different pages.
    pointers: GuestWindow,
    strings: GuestWindow,
    pointer_width: u8,
    budget: StartupBudget,
}

impl Reader<'_> {
    fn path(&mut self, addr: u64) -> Result<Vec<u8>, Errno> {
        if addr == 0 {
            return Err(Errno::EFAULT);
        }
        self.strings
            .c_string(self.host, self.pid, addr, platform_limits::PATH_MAX_BYTES)?
            .ok_or(Errno::ENAMETOOLONG)
    }

    /// The strings of one null-terminated pointer list. A null list is empty.
    fn strings(&mut self, list: u64, max_count: usize) -> Result<Vec<Vec<u8>>, Errno> {
        let mut values = Vec::new();
        if list == 0 {
            return Ok(values);
        }
        let mut slot = list;
        loop {
            let mut bytes = [0u8; 8];
            let bytes = &mut bytes[..usize::from(self.pointer_width)];
            self.pointers.read(self.host, self.pid, slot, bytes)?;
            let string = native_pointer(bytes, 0, self.pointer_width)?;
            if string == 0 {
                return Ok(values);
            }
            if values.len() == max_count {
                return Err(Errno::E2BIG);
            }
            let value = self
                .strings
                .c_string(
                    self.host,
                    self.pid,
                    string,
                    platform_limits::PROCESS_METADATA_ENTRY_MAX_BYTES + 1,
                )?
                .ok_or(Errno::E2BIG)?;
            self.budget.add(value.len())?;
            values.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
            values.push(value);
            slot = slot.checked_add(u64::from(self.pointer_width)).ok_or(Errno::EFAULT)?;
        }
    }
}

fn full_name(proc: &Process, dirfd: i32, path: &[u8], flags: u32) -> Result<Vec<u8>, Errno> {
    if path.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return Err(Errno::ENOENT);
        }
        return Ok(descriptor_path(proc, dirfd, false)?.to_vec());
    }
    if path[0] == b'/' {
        return Ok(path.to_vec());
    }
    let base = if dirfd == AT_FDCWD { &proc.cwd } else { descriptor_path(proc, dirfd, true)? };
    Ok(crate::path::resolve_path(path, base))
}

fn descriptor_path(proc: &Process, fd: i32, directory: bool) -> Result<&[u8], Errno> {
    let file = proc
        .ofd_table
        .get(proc.fd_table.get(fd)?.ofd_ref.0)
        .ok_or(Errno::EBADF)?;
    if directory && file.file_type != FileType::Directory {
        return Err(Errno::ENOTDIR);
    }
    if file.path.is_empty() {
        return Err(Errno::ENOENT);
    }
    Ok(&file.path)
}

/// The requests of one process that are being carried out. Every thread may
/// have one.
#[derive(Debug, Default)]
pub struct ExecRequests {
    entries: BTreeMap<u32, ExecRequest>,
    last_token: u32,
}

impl ExecRequests {
    pub fn insert(&mut self, request: ExecRequest) -> Result<u32, Errno> {
        let token = self.last_token + 1;
        if token > i32::MAX as u32 {
            return Err(Errno::EOVERFLOW);
        }
        self.last_token = token;
        self.entries.insert(token, request);
        Ok(token)
    }

    pub fn get(&self, token: u32) -> Result<&ExecRequest, Errno> {
        self.entries.get(&token).ok_or(Errno::EINVAL)
    }

    pub fn remove(&mut self, token: u32) -> Result<(), Errno> {
        self.entries.remove(&token).map(|_| ()).ok_or(Errno::EINVAL)
    }
}

#[cfg(test)]
mod tests;
