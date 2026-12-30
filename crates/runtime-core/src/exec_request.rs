//! A program that is to be started: by `execve` or `execveat`, as the image of
//! a `posix_spawn` child, or by the host as a computer's first program.
//!
//! For an exec the kernel reads the pathname, `argv` and `envp` out of the
//! caller's memory once, checks them against the limits process startup has,
//! and keeps the owned copy. Everything after that uses the copy, so another
//! thread of the caller cannot change what was checked.
//!
//! [`resolve`] then turns the request into the program that will run. The
//! host waits when a file is not here yet and asks again; it decides nothing.

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use wasm_posix_shared::flags::{AT_EMPTY_PATH, AT_FDCWD};
use wasm_posix_shared::{Errno, platform_limits, process_metadata_contract};

use crate::guest_ptr::{GuestWindow, native_pointer};
use crate::ofd::FileType;
use crate::exec_target::{PreparedExecOwner, Shebang};
use crate::process::{HostIO, Process, ProcessStrings};

mod resolve;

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
        self.count(1, length + 1)
    }

    /// Count a whole list, or `E2BIG`.
    pub fn add_all(&mut self, list: &ProcessStrings) -> Result<(), Errno> {
        self.count(list.len(), list.as_bytes().len())
    }

    fn count(&mut self, strings: usize, bytes: usize) -> Result<(), Errno> {
        self.used += strings * self.pointer_width + bytes;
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

/// One checked request. A script turns it into the request for its
/// interpreter (`follow`).
pub struct ExecRequest {
    owner: PreparedExecOwner,
    /// Where `path` is looked up, and how.
    dirfd: i32,
    flags: u32,
    /// The pathname exactly as the caller gave it.
    path: Vec<u8>,
    /// The program's name, for a script's interpreter and for messages.
    /// Never authority: the target is found through `path`.
    name: Vec<u8>,
    argv: ProcessStrings,
    envp: ProcessStrings,
    /// Whether the host asked, and no program learns the errno.
    for_host: bool,
    /// Whether this is now the request for a script's interpreter.
    interpreter: bool,
    /// The retained file, once it is found (`exec_target`).
    target: Option<u32>,
    /// The file being tried as the target's memory-group build.
    image: Option<u32>,
    /// Why the program cannot run, when an errno does not say enough.
    refusal: alloc::string::String,
}

impl ExecRequest {
    /// Read and check what thread `caller_tid` asks for. Nothing about the
    /// process changes.
    pub fn read(
        proc: &Process,
        host: &mut dyn HostIO,
        caller_tid: u32,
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
        let argv = reader.strings(arguments.argv)?;
        let envp = reader.strings(arguments.envp)?;
        let ExecArguments { dirfd, flags, .. } = arguments;
        let owner = process_owner(proc, caller_tid);
        Self::new(proc, owner, dirfd, path, flags, argv, envp)
    }

    /// The request for a new process's first program, which gets the arguments
    /// and environment the process was made with.
    pub fn first_program(
        proc: &Process,
        owner: PreparedExecOwner,
        path: &[u8],
    ) -> Result<Self, Errno> {
        let (argv, envp) = (proc.argv.try_clone()?, proc.environ.try_clone()?);
        Self::new(proc, owner, AT_FDCWD, path.to_vec(), 0, argv, envp)
    }

    /// One that has found `target` for `proc`.
    #[cfg(test)]
    pub(crate) fn for_test(proc: &Process, target: u32, argv: ProcessStrings) -> Self {
        let owner = process_owner(proc, proc.pid);
        let request = Self::new(proc, owner, AT_FDCWD, b"/program".to_vec(), 0, argv, ProcessStrings::new());
        Self { target: Some(target), ..request.unwrap() }
    }

    /// The same, asked for by the host and not by a program.
    pub fn for_host(self) -> Self {
        Self { for_host: true, ..self }
    }

    fn new(
        proc: &Process,
        owner: PreparedExecOwner,
        dirfd: i32,
        path: Vec<u8>,
        flags: u32,
        argv: ProcessStrings,
        envp: ProcessStrings,
    ) -> Result<Self, Errno> {
        let name = program_name(proc, dirfd, &path, flags)?;
        let refusal = alloc::string::String::new();
        Ok(Self {
            owner, dirfd, flags, path, name, argv, envp,
            for_host: false, interpreter: false, target: None, image: None, refusal,
        })
    }

    /// `E2BIG` if the arguments and environment are too much for a program with
    /// pointers of this width. Whoever asked counted with its own, or with the
    /// smallest.
    fn check_budget(&self, pointer_width: u8) -> Result<(), Errno> {
        let mut budget = StartupBudget::new(pointer_width);
        budget.add_all(&self.argv)?;
        budget.add_all(&self.envp)
    }

    /// `E2BIG` if a program whose memory has `room` left cannot take its
    /// arguments and environment there. It could only stop once it runs, when
    /// the program that asked for it is gone.
    pub(crate) fn check_room(&self, pointer_width: u8, room: u64) -> Result<(), Errno> {
        let needed = crate::startup::size(&self.argv, &self.envp, usize::from(pointer_width)) as u64;
        // Memory comes in whole pages.
        let page = wasm_posix_shared::process_memory::WASM_PAGE_SIZE as u64;
        if needed.next_multiple_of(page) > room { Err(Errno::E2BIG) } else { Ok(()) }
    }

    /// Why the program cannot run, if the errno does not say it.
    pub fn refusal(&self) -> &str { &self.refusal }

    /// Ask for the interpreter of the script this request found. It gets its
    /// own name, the one argument the script may give it, the script's name,
    /// and the caller's arguments after the first.
    fn follow(&mut self, script: &Shebang, pointer_width: u8) -> Result<(), Errno> {
        let interpreter = script.interpreter.as_bytes();
        let mut argv = ProcessStrings::with_room(
            interpreter.len() + script.argument.as_ref().map_or(0, |argument| argument.len() + 1)
                + self.name.len() + self.argv.as_bytes().len() + 2,
        )?;
        argv.try_push(interpreter)?;
        if let Some(argument) = &script.argument {
            argv.try_push(argument.as_bytes())?;
        }
        argv.try_push(&self.name)?;
        for argument in self.argv.iter().skip(1) {
            argv.try_push(argument)?;
        }
        self.argv = argv;
        self.check_budget(pointer_width)?;
        self.name = interpreter.to_vec();
        self.path = interpreter.to_vec();
        (self.dirfd, self.flags, self.interpreter) = (AT_FDCWD, 0, true);
        Ok(())
    }

    /// The retained file, once it is found.
    pub(crate) fn target(&self) -> Option<u32> {
        self.target
    }

    pub(crate) fn environment(&self) -> &ProcessStrings {
        &self.envp
    }

    /// Entry `index` of what `kind` names (`process_metadata_contract`), or
    /// `None` past the last one. A path, name or reason comes in pieces that fit
    /// one transfer, because a name has no limit: the directory it may start with
    /// can be any depth.
    pub fn entry(&self, kind: u32, index: usize) -> Result<Option<&[u8]>, Errno> {
        let list = match kind {
            process_metadata_contract::KIND_ARGV => &self.argv,
            process_metadata_contract::KIND_ENVIRONMENT => &self.envp,
            process_metadata_contract::KIND_EXEC_NAME => return Ok(piece(&self.name, index)),
            process_metadata_contract::KIND_EXEC_REFUSAL => {
                return Ok(piece(self.refusal.as_bytes(), index));
            }
            _ => return Err(Errno::EINVAL),
        };
        Ok(list.iter().nth(index))
    }
}

fn piece(bytes: &[u8], index: usize) -> Option<&[u8]> {
    bytes.chunks(platform_limits::TEXT_PIECE_BYTES).nth(index)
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
    fn strings(&mut self, list: u64) -> Result<ProcessStrings, Errno> {
        let mut values = ProcessStrings::new();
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
            let value = self
                .strings
                .c_string(
                    self.host,
                    self.pid,
                    string,
                    platform_limits::ARG_MAX_BYTES,
                )?
                .ok_or(Errno::E2BIG)?;
            self.budget.add(value.len())?;
            values.try_push(&value)?;
            slot = slot.checked_add(u64::from(self.pointer_width)).ok_or(Errno::EFAULT)?;
        }
    }
}

/// How a script's interpreter, which starts in the caller's working directory,
/// can open the file again: the pathname as given, as on other Unix systems,
/// unless it was looked up through a descriptor.
fn program_name(proc: &Process, dirfd: i32, path: &[u8], flags: u32) -> Result<Vec<u8>, Errno> {
    if path.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return Err(Errno::ENOENT);
        }
        return Ok(descriptor_path(proc, dirfd, false)?.to_vec());
    }
    if path[0] == b'/' || dirfd == AT_FDCWD {
        return Ok(path.to_vec());
    }
    Ok(crate::path::resolve_path(path, descriptor_path(proc, dirfd, true)?))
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

/// `caller_tid` of `proc` as it is now; an exec by another thread ends that.
pub fn process_owner(proc: &Process, caller_tid: u32) -> PreparedExecOwner {
    PreparedExecOwner::Process { pid: proc.pid, caller_tid, generation: proc.exec_generation }
}

/// The requests of one process that are being carried out. Every thread may
/// have one.
#[derive(Default)]
pub struct ExecRequests {
    entries: BTreeMap<u32, ExecRequest>,
}

impl ExecRequests {
    /// Tokens are not per process, so one that is out of date does not name a
    /// request of a later process with the same id.
    pub fn insert(&mut self, request: ExecRequest) -> u32 {
        static LAST: AtomicU32 = AtomicU32::new(0);
        let token = LAST.fetch_add(1, Ordering::Relaxed) % i32::MAX as u32 + 1;
        self.entries.insert(token, request);
        token
    }

    pub fn get(&self, token: u32) -> Result<&ExecRequest, Errno> {
        self.entries.get(&token).ok_or(Errno::EINVAL)
    }

    fn get_mut(&mut self, token: u32) -> Result<&mut ExecRequest, Errno> {
        self.entries.get_mut(&token).ok_or(Errno::EINVAL)
    }

    pub(crate) fn for_target(&self, target: u32) -> Option<&ExecRequest> {
        self.entries.values().find(|request| request.target == Some(target))
    }

    /// End the request that found `target`, and return what its program gets.
    pub(crate) fn take_for_target(&mut self, target: u32) -> Option<(ProcessStrings, ProcessStrings)> {
        let token = *self.entries.iter().find(|(_, request)| request.target == Some(target))?.0;
        self.entries.remove(&token).map(|request| (request.argv, request.envp))
    }

    /// Forget every request. Their targets are in the target ledger, which
    /// its owner empties.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests;
