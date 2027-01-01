//! A program that the owner of the computer starts, and not another program.
//!
//! The owner says all of it in one request
//! ([`wasm_posix_shared::computer_request_wire::KIND_RUN_PROGRAM`]). The kernel
//! makes a process of its own for it, with nothing inherited, and launches the
//! program in it as it launches any other (`crate::program_control`).

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use wasm_posix_shared::Errno;
use wasm_posix_shared::device_notice_wire::KIND_COMPUTER_REQUEST;
use wasm_posix_shared::computer_request_wire::run_program as wire;
use wasm_posix_shared::memgroup::{MEMGROUP_CREATE_OPTIONS, MEMGROUP_JOIN_EXISTING, MEMGROUP_NAME_BYTES, MemgroupCreate};
use wasm_posix_shared::platform_limits::{
    ARG_MAX_BYTES, PATH_MAX_BYTES, PROCESS_STARTUP_MAX_ARGV_COUNT, PROCESS_STARTUP_MAX_ENVP_COUNT,
};

use crate::credentials::{Credentials, ID_UNCHANGED, NGROUPS_MAX, SupplementaryGroups};
use crate::device_notice::push_once;
use crate::exec_request::StartupBudget;
use crate::memory_group::MemoryGroupAttributes;
use crate::process::{HostIO, ProcessStrings, StdioConfig};
use crate::process_table::ProcessTable;

/// The bytes of a `MemgroupCreate`, whose fields have no gaps between them.
const CREATE_BYTES: usize = size_of::<MemgroupCreate>();
/// The longest body: all that a program can be given, a length before each
/// text, a memory group, the supplementary groups and a directory.
pub const MAX_BODY: u64 = (wire::TEXTS_OFFSET
    + ARG_MAX_BYTES
    + 4 * (PROCESS_STARTUP_MAX_ARGV_COUNT + PROCESS_STARTUP_MAX_ENVP_COUNT + 3)
    + CREATE_BYTES
    + 4 * NGROUPS_MAX
    + PATH_MAX_BYTES) as u64;

#[derive(Debug, PartialEq)]
pub enum Streams {
    Pipes,
    Terminal { rows: u16, columns: u16 },
}

#[derive(Debug)]
enum Group {
    None,
    Join(crate::IoBuffer<u8>),
    Create(MemgroupCreate),
}

impl Group {
    fn refusal(&self) -> String {
        match self {
            Self::None => String::new(),
            Self::Join(name) => format!("it cannot join the memory group {}", shown(name)),
            Self::Create(_) => "its memory group cannot be made".into(),
        }
    }
}

/// `EAGAIN` would promise that waiting helps.
fn cannot_wait(error: Errno) -> Errno {
    if error == Errno::EAGAIN { Errno::EIO } else { error }
}

/// A name for a person to read. It may hold what a terminal takes for a command.
fn shown(name: &[u8]) -> String {
    String::from_utf8_lossy(name).replace(char::is_control, "?")
}

/// How a program is to run.
pub struct Order {
    credentials: Credentials,
    /// The most pages and threads, each 0 for what the computer gives.
    limits: [u32; 2],
    pub streams: Streams,
    memory_group: Group,
    directory: crate::IoBuffer<u8>,
    arguments: ProcessStrings,
    variables: ProcessStrings,
    /// The process has what the order says, but for a memory group.
    equipped: bool,
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], Errno> {
        let (bytes, rest) = self.0.split_at_checked(length).ok_or(Errno::EINVAL)?;
        self.0 = rest;
        Ok(bytes)
    }

    fn blob(&mut self) -> Result<&'a [u8], Errno> {
        let length = u32::from_le_bytes(self.take(4)?.try_into().unwrap());
        self.take(length as usize)
    }

    fn text(&mut self) -> Result<&'a [u8], Errno> {
        self.blob().and_then(|text| if text.contains(&0) { Err(Errno::EINVAL) } else { Ok(text) })
    }

    fn texts(&mut self, count: u32, most: usize, budget: &mut StartupBudget) -> Result<ProcessStrings, Errno> {
        if count as usize > most {
            return Err(Errno::E2BIG);
        }
        // Each has at least its length.
        if count as usize > self.0.len() / 4 {
            return Err(Errno::EINVAL);
        }
        let mut texts = ProcessStrings::try_with_capacity(count as usize)?;
        for _ in 0..count {
            let text = self.text()?;
            budget.add(text.len())?;
            texts.try_push(text)?;
        }
        Ok(texts)
    }
}

impl Order {
    pub fn read(body: &[u8]) -> Result<Self, Errno> {
        let mut reader = Reader(body);
        let head = reader.take(wire::TEXTS_OFFSET)?;
        let half = |at: usize| u16::from_le_bytes(head[at..at + 2].try_into().unwrap());
        let word = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().unwrap());
        let (rows, columns) = (half(wire::ROWS_OFFSET), half(wire::COLUMNS_OFFSET));
        let streams = match word(wire::STREAMS_OFFSET) {
            wire::STREAMS_PIPES if (rows, columns) == (0, 0) => Streams::Pipes,
            wire::STREAMS_TERMINAL if (rows == 0) == (columns == 0) => Streams::Terminal { rows, columns },
            _ => return Err(Errno::EINVAL),
        };
        let named = reader.blob()?;
        let memory_group = match word(wire::MEMORY_GROUP_OFFSET) {
            wire::MEMORY_GROUP_NONE if named.is_empty() => Group::None,
            wire::MEMORY_GROUP_JOIN if !named.is_empty() => Group::Join(crate::IoBuffer::copy_from(named)?),
            wire::MEMORY_GROUP_CREATE => Group::Create(read_create(named)?),
            _ => return Err(Errno::EINVAL),
        };
        let credentials = read_credentials(word(wire::USER_OFFSET), word(wire::GROUP_OFFSET), reader.blob()?)?;
        let directory = reader.text()?;
        if directory.len() >= PATH_MAX_BYTES {
            return Err(Errno::ENAMETOOLONG);
        }
        // Which pointers the program has is not known yet. The launch counts
        // again with those (`ExecRequest::check_budget`).
        let mut budget = StartupBudget::new(4);
        let arguments = reader.texts(word(wire::ARGUMENTS_OFFSET), PROCESS_STARTUP_MAX_ARGV_COUNT, &mut budget)?;
        let variables = reader.texts(word(wire::VARIABLES_OFFSET), PROCESS_STARTUP_MAX_ENVP_COUNT, &mut budget)?;
        if !reader.0.is_empty() {
            return Err(Errno::EINVAL);
        }
        Ok(Self {
            credentials,
            limits: [word(wire::MAXIMUM_PAGES_OFFSET), word(wire::THREADS_OFFSET)],
            streams,
            memory_group,
            directory: crate::IoBuffer::copy_from(directory)?,
            arguments,
            variables,
            equipped: false,
        })
    }

    /// Make the process. The owner can give it input from here on, and it has
    /// nothing else of the order yet.
    pub fn make_process(&self, table: &mut ProcessTable, host: &mut dyn HostIO) -> Result<u32, Errno> {
        let pid = table.create_process_with_stdio(match self.streams {
            Streams::Pipes => StdioConfig::captured(),
            Streams::Terminal { .. } => StdioConfig::terminal(),
        })?;
        if let Streams::Pipes = self.streams {
            match table.install_host_stdin_pipe(pid, host) {
                Ok(pipe) => crate::host_input::with(|input| input.attach(table, pid, pipe)),
                Err(error) => {
                    table.remove_process_with_io(pid, host);
                    return Err(cannot_wait(error));
                }
            }
        }
        Ok(pid)
    }

    /// Give process `pid` what the order says, once. `EAGAIN` says that its
    /// directory is still being fetched: the same call begins again then. After
    /// any other error the process has some of it and is of no use. The error
    /// comes with what a person should know, if the errno does not say it.
    pub fn equip(
        &mut self, table: &mut ProcessTable, host: &mut dyn HostIO, pid: u32,
    ) -> Result<(), (Errno, String)> {
        // Nothing after the directory can be waited for.
        let no_reason = |error| (cannot_wait(error), String::new());
        if self.equipped {
            return Ok(());
        }
        let process = table.get_mut(pid).ok_or((Errno::ESRCH, String::new()))?;
        process.install_credentials(self.credentials.clone());
        process.first_limits = self.limits;
        // Its own rights decide where it can go, and which group it can join.
        if !self.directory.is_empty() {
            crate::syscalls::sys_chdir(process, host, &self.directory)
                .map_err(|error| (error, format!("it cannot start in the directory {}", shown(&self.directory))))?;
        }
        self.equipped = true;
        process.argv = core::mem::replace(&mut self.arguments, ProcessStrings::new());
        process.environ = core::mem::replace(&mut self.variables, ProcessStrings::new());
        if let Streams::Terminal { rows, columns } = self.streams {
            let terminal = table.start_on_terminal(pid, host).map_err(no_reason)?;
            if rows != 0 {
                table.set_pty_winsize(terminal, rows, columns, host).map_err(no_reason)?;
            }
        }
        Ok(())
    }

    /// Have the program run in the memory group that the order names. `EAGAIN`
    /// if a new one has to wait until another has ended.
    pub fn choose_memory_group(
        &self, table: &mut ProcessTable, host: &mut dyn HostIO, pid: u32,
    ) -> Result<(), Errno> {
        match &self.memory_group {
            Group::None => Ok(()),
            Group::Join(name) => table.launch_join_memory_group(pid, name).map(drop),
            Group::Create(request) => {
                let attributes = MemoryGroupAttributes {
                    memory_bytes: request.memory_bytes,
                    maximum_processes: request.maximum_processes,
                    maximum_tasks: request.maximum_tasks,
                    flags: request.flags,
                    mode: request.mode,
                    uid: 0,
                    gid: 0,
                    name: request.name,
                };
                let join_existing = request.options & MEMGROUP_JOIN_EXISTING != 0;
                table.launch_create_memory_group(host, pid, attributes, join_existing).map(drop)
            }
        }
    }
}

/// Who the program is. The highest number means "leave it" to the calls that
/// change credentials, and is nobody's.
fn read_credentials(user: u32, group: u32, supplementary: &[u8]) -> Result<Credentials, Errno> {
    let (numbers, []) = supplementary.as_chunks::<4>() else { return Err(Errno::EINVAL) };
    let mut groups = SupplementaryGroups::new();
    for &number in numbers {
        groups.try_push(u32::from_le_bytes(number))?;
    }
    if [user, group].iter().chain(&groups).any(|&id| id == ID_UNCHANGED) {
        return Err(Errno::EINVAL);
    }
    Ok(Credentials { supplementary_groups: groups, ..Credentials::from_ids(user, group) })
}

fn read_create(record: &[u8]) -> Result<MemgroupCreate, Errno> {
    if record.len() != CREATE_BYTES {
        return Err(Errno::EINVAL);
    }
    let mut reader = Reader(record);
    let memory_bytes = u64::from_le_bytes(reader.take(8)?.try_into().unwrap());
    let mut word = || Ok(u32::from_le_bytes(reader.take(4)?.try_into().unwrap()));
    let [maximum_processes, maximum_tasks, flags, mode, fd_flags, options] =
        [word()?, word()?, word()?, word()?, word()?, word()?];
    // No descriptor is made.
    if fd_flags != 0 || options & !MEMGROUP_CREATE_OPTIONS != 0 {
        return Err(Errno::EINVAL);
    }
    let name: [u8; MEMGROUP_NAME_BYTES] = reader.take(MEMGROUP_NAME_BYTES)?.try_into().unwrap();
    Ok(MemgroupCreate { memory_bytes, maximum_processes, maximum_tasks, flags, mode, fd_flags, options, name })
}

/// What becomes of a program that the owner asked for.
enum Outcome {
    /// It is not launched yet. The order waits for room in a memory group, or
    /// has only just come.
    Ordered { order: Order, name: crate::IoBuffer<u8>, image: Option<i64> },
    Launching,
    Runs,
    /// It does not run, and its process is gone.
    Refused { error: Errno, reason: String },
}

struct Run {
    pid: u32,
    outcome: Outcome,
}

/// The programs of requests that are not answered yet, by request.
pub struct OwnerPrograms {
    runs: BTreeMap<u32, Run>,
    /// What is left of runs that the owner gave up: the process, and the
    /// host's handle of a program.
    left: Vec<(u32, Option<i64>)>,
}

static PROGRAMS: spin::Mutex<OwnerPrograms> = spin::Mutex::new(OwnerPrograms { runs: BTreeMap::new(), left: Vec::new() });

pub fn with<R>(f: impl FnOnce(&mut OwnerPrograms) -> R) -> R {
    f(&mut PROGRAMS.lock())
}

/// A memory group ended while [`OwnerPrograms::prepare`] asked for one.
static GROUP_ENDED: AtomicBool = AtomicBool::new(false);

/// A memory group ended, which can make room for others.
pub(crate) fn group_ended() {
    match PROGRAMS.try_lock() {
        Some(programs) => programs.look_again(None),
        None => GROUP_ENDED.store(true, Ordering::Relaxed),
    }
}

/// A program that a launch can begin with.
pub struct Ordered {
    pub pid: u32,
    /// Its exec request (`crate::exec_request`).
    pub request: u32,
}

impl OwnerPrograms {
    /// Request `id` is complete. Makes the process, which can be told to the
    /// owner from here on.
    pub(crate) fn order(
        &mut self, table: &mut ProcessTable, host: &mut dyn HostIO, id: u32, name: &[u8], image: Option<i64>, body: &[u8],
    ) -> Result<(), Errno> {
        let order = Order::read(body)?;
        let name = crate::IoBuffer::copy_from(if image.is_some() { order.arguments.first().map_or(b"program", |name| &name[..]) } else { name })?;
        let pid = order.make_process(table, host)?;
        self.runs.insert(id, Run { pid, outcome: Outcome::Ordered { order, name, image } });
        Ok(())
    }

    /// Do what comes before the launch of request `id`, if that is still to be
    /// done. After an error the caller removes the process and says so
    /// ([`Self::refuse`]). `None` if there is nothing to do, or not yet.
    pub fn prepare(
        &mut self, table: &mut ProcessTable, host: &mut dyn HostIO, id: u32,
    ) -> Option<(u32, Result<Ordered, (Errno, String)>)> {
        let run = self.runs.get_mut(&id)?;
        let Outcome::Ordered { order, name, image } = &mut run.outcome else { return None };
        let pid = run.pid;
        let result = (|| {
            order.equip(table, host, pid)?;
            order.choose_memory_group(table, host, pid).map_err(|error| (error, order.memory_group.refusal()))?;
            let request = table.request_owner_program(host, pid, name, image.take())
                .map_err(|error| (cannot_wait(error), String::new()))?;
            Ok(Ordered { pid, request })
        })();
        let waits = matches!(result, Err((Errno::EAGAIN, _)));
        if !waits {
            if let Some(handle) = image.take() {
                let _ = host.host_close(handle);
            }
            run.outcome = Outcome::Launching;
        }
        // This order has seen what a group left behind that ended meanwhile.
        // The others have not.
        if GROUP_ENDED.swap(false, Ordering::Relaxed) {
            self.look_again(Some(id));
        }
        if waits { None } else { Some((pid, result)) }
    }

    /// Have the host ask again about the orders that wait, but for `but`.
    fn look_again(&self, but: Option<u32>) {
        for (&id, run) in &self.runs {
            if matches!(run.outcome, Outcome::Ordered { .. }) && Some(id) != but {
                push_once(KIND_COMPUTER_REQUEST, id);
            }
        }
    }

    /// The program of request `id` runs.
    pub fn runs(&mut self, id: u32) { self.settle(id, Outcome::Runs); }

    /// It does not, and its process is gone.
    pub fn refuse(&mut self, id: u32, error: Errno, reason: String) {
        self.settle(id, Outcome::Refused { error, reason });
    }

    fn settle(&mut self, id: u32, outcome: Outcome) {
        if let Some(run) = self.runs.get_mut(&id) {
            run.outcome = outcome;
            push_once(KIND_COMPUTER_REQUEST, id);
        }
    }

    /// The bytes of the answer to request `id` from `given` on. Returns how
    /// many, or 0 after the last.
    pub(crate) fn answer(&self, id: u32, given: usize, out: &mut [u8]) -> Result<usize, Errno> {
        let run = self.runs.get(&id).ok_or(Errno::ESRCH)?;
        let pid = run.pid.to_le_bytes();
        let bytes = if given < pid.len() {
            &pid[given..]
        } else {
            match &run.outcome {
                Outcome::Ordered { .. } | Outcome::Launching => return Err(Errno::EAGAIN),
                Outcome::Runs => return Ok(0),
                Outcome::Refused { error, reason } => match &reason.as_bytes()[given - pid.len()..] {
                    [] => return Err(*error),
                    rest => rest,
                },
            }
        };
        let count = bytes.len().min(out.len());
        out[..count].copy_from_slice(&bytes[..count]);
        Ok(count)
    }

    /// The owner heard all of it, or wants no more. A process whose program
    /// does not run yet has to go then: nobody would know of it.
    pub(crate) fn end(&mut self, id: u32) {
        let Some(run) = self.runs.remove(&id) else { return };
        match run.outcome {
            Outcome::Runs | Outcome::Refused { .. } => {}
            Outcome::Launching => self.left.push((run.pid, None)),
            Outcome::Ordered { image, .. } => self.left.push((run.pid, image)),
        }
    }

    /// The next process that has to go. Closes the program that it was to run.
    pub fn next_left(&mut self, host: &mut dyn HostIO) -> Option<u32> {
        let (pid, image) = self.left.pop()?;
        if let Some(handle) = image {
            let _ = host.host_close(handle);
        }
        Some(pid)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use crate::syscalls::tests::MockHostIO;

    fn body(streams: u32, size: [u16; 2], group: (u32, &[u8]), directory: &[u8], texts: [&[&[u8]]; 2]) -> Vec<u8> {
        body_of([1000, 100], b"", streams, size, group, directory, texts)
    }

    fn body_of(
        ids: [u32; 2], groups: &[u8], streams: u32, size: [u16; 2], group: (u32, &[u8]), directory: &[u8],
        texts: [&[&[u8]]; 2],
    ) -> Vec<u8> {
        let mut bytes = Vec::new();
        for word in [ids[0], ids[1], 512, 4] {
            bytes.extend(word.to_le_bytes());
        }
        bytes.extend(streams.to_le_bytes());
        bytes.extend(size.iter().flat_map(|half| half.to_le_bytes()));
        bytes.extend(group.0.to_le_bytes());
        bytes.extend(texts.iter().flat_map(|list| (list.len() as u32).to_le_bytes()));
        assert_eq!(bytes.len(), wire::TEXTS_OFFSET);
        for text in [group.1, groups, directory].iter().chain(texts[0]).chain(texts[1]) {
            bytes.extend((text.len() as u32).to_le_bytes());
            bytes.extend(*text);
        }
        bytes
    }

    fn plain() -> Vec<u8> {
        body(wire::STREAMS_PIPES, [0, 0], (wire::MEMORY_GROUP_NONE, b""), b"/", [&[b"ls", b""], &[b"A=b"]])
    }

    #[test]
    fn a_process_gets_what_the_order_says() {
        let mut order = Order::read(&plain()).unwrap();
        let (mut table, mut host) = (ProcessTable::new(), MockHostIO::new());
        let pid = order.make_process(&mut table, &mut host).unwrap();
        crate::host_input::with(|input| {
            let pipe = input.begin(&table, 9, pid).expect("its directory may still be fetched, but it takes input");
            input.end(9, pipe, true);
        });
        order.equip(&mut table, &mut host, pid).unwrap();
        order.choose_memory_group(&mut table, &mut host, pid).unwrap();
        let process = table.get(pid).unwrap();
        assert_eq!(process.credentials(), &Credentials::from_ids(1000, 100));
        assert_eq!(process.argv, [b"ls".to_vec(), Vec::new()].to_vec());
        assert_eq!(process.environ, [b"A=b".to_vec()].to_vec());
        assert_eq!(process.cwd, b"/");
        assert_eq!(process.first_limits, [512, 4]);
    }

    #[test]
    fn a_process_gets_its_supplementary_groups() {
        let read = |ids, groups: &[u8]| {
            Order::read(&body_of(ids, groups, wire::STREAMS_PIPES, [0, 0], (wire::MEMORY_GROUP_NONE, b""), b"", [&[b"ls"], &[]]))
        };
        let bytes = |groups: &[u32]| groups.iter().flat_map(|group| group.to_le_bytes()).collect::<Vec<u8>>();
        let mut order = read([1000, 100], &bytes(&[23, 44])).unwrap();
        let (mut table, mut host) = (ProcessTable::new(), MockHostIO::new());
        let pid = order.make_process(&mut table, &mut host).unwrap();
        order.equip(&mut table, &mut host, pid).unwrap();
        let process = table.get(pid).unwrap();
        assert_eq!(process.supplementary_groups(), &[23, 44]);
        assert_eq!((process.effective_uid(), process.effective_gid()), (1000, 100));

        assert!(read([1000, 100], &bytes(&[7; NGROUPS_MAX])).is_ok());
        for (ids, groups) in [
            ([1000, 100], bytes(&[7; NGROUPS_MAX + 1])),
            ([1000, 100], bytes(&[23, u32::MAX])),
            ([1000, 100], b"\x17\0\0".to_vec()),
            ([u32::MAX, 100], Vec::new()),
            ([1000, u32::MAX], Vec::new()),
        ] {
            assert_eq!(read(ids, &groups).err(), Some(Errno::EINVAL), "{ids:?} {groups:?}");
        }
    }

    #[test]
    fn a_refusal_says_what_is_wrong() {
        let refused = |body: Vec<u8>| {
            let (mut table, mut host) = (ProcessTable::new(), MockHostIO::new());
            let mut programs = OwnerPrograms { runs: BTreeMap::new(), left: Vec::new() };
            programs.order(&mut table, &mut host, 7, b"/bin/ls", None, &body).unwrap();
            let pid = u32::from_le_bytes({
                let mut pid = [0; 4];
                assert_eq!(programs.answer(7, 0, &mut pid), Ok(4), "the number comes first");
                pid
            });
            assert_eq!(programs.answer(7, 4, &mut [0; 8]), Err(Errno::EAGAIN));
            let (of, result) = programs.prepare(&mut table, &mut host, 7).unwrap();
            assert_eq!(of, pid);
            let (error, reason) = result.err().unwrap();
            programs.refuse(7, error, reason);
            let mut said = [0; 99];
            let count = programs.answer(7, 4, &mut said).unwrap();
            assert_eq!(programs.answer(7, 4 + count, &mut [0; 8]), Err(error));
            programs.end(7);
            assert_eq!(programs.next_left(&mut host), None, "whoever refused it removed the process");
            (error, String::from_utf8(said[..count].to_vec()).unwrap())
        };
        let texts: [&[&[u8]]; 2] = [&[b"ls"], &[]];
        let none = (wire::MEMORY_GROUP_NONE, &b""[..]);
        let (error, reason) = refused(body(wire::STREAMS_PIPES, [0, 0], none, b"relative/\x1b", texts));
        assert_eq!((error, &*reason), (error, "it cannot start in the directory relative/?"));
        let absent = (wire::MEMORY_GROUP_JOIN, &b"absent"[..]);
        assert_eq!(refused(body(wire::STREAMS_PIPES, [0, 0], absent, b"", texts)),
            (Errno::ENOENT, "it cannot join the memory group absent".into()));
    }

    #[test]
    fn a_program_of_the_host_is_closed_when_it_cannot_start() {
        let (mut table, mut host) = (ProcessTable::new(), MockHostIO::new());
        let mut programs = OwnerPrograms { runs: BTreeMap::new(), left: Vec::new() };
        let absent = (wire::MEMORY_GROUP_JOIN, &b"absent"[..]);
        let handle = wire::FIRST_IMAGE_HANDLE as i64;
        programs.order(&mut table, &mut host, 1, b"", Some(handle), &body(wire::STREAMS_PIPES, [0, 0], absent, b"", [&[b"x"], &[]])).unwrap();
        assert!(programs.prepare(&mut table, &mut host, 1).unwrap().1.is_err());
        assert_eq!(host.closed_handles, [handle]);
    }

    #[test]
    fn every_order_that_waits_hears_of_room() {
        let (mut table, mut host) = (ProcessTable::new(), MockHostIO::new());
        let mut programs = OwnerPrograms { runs: BTreeMap::new(), left: Vec::new() };
        for id in [901, 902] {
            programs.order(&mut table, &mut host, id, b"/bin/ls", None, &plain()).unwrap();
        }
        // A group ends while the first one is being prepared.
        GROUP_ENDED.store(true, Ordering::Relaxed);
        assert!(programs.prepare(&mut table, &mut host, 901).is_some());
        // Other tests share the queue.
        let heard = crate::device_notice::take(usize::MAX);
        let (ours, others): (Vec<_>, Vec<_>) = heard.into_iter().partition(|notice| [901, 902].contains(&notice.id));
        for notice in others {
            crate::device_notice::push(notice.kind, notice.id, notice.status);
        }
        let ours: Vec<u32> = ours.iter().map(|notice| notice.id).collect();
        assert_eq!(ours, [902]);
    }

    #[test]
    fn a_process_goes_with_a_request_that_ends_too_early() {
        let (mut table, mut host) = (ProcessTable::new(), MockHostIO::new());
        let mut programs = OwnerPrograms { runs: BTreeMap::new(), left: Vec::new() };
        for id in [1, 2] {
            programs.order(&mut table, &mut host, id, b"/bin/ls", None, &plain()).unwrap();
        }
        let (runs, launching) = (programs.runs[&1].pid, programs.runs[&2].pid);
        assert!(programs.prepare(&mut table, &mut host, 2).unwrap().1.is_ok());
        assert!(programs.prepare(&mut table, &mut host, 2).is_none(), "once");
        programs.runs(1);
        assert_eq!(programs.answer(1, 4, &mut [0; 8]), Ok(0));
        programs.end(1);
        programs.end(2);
        assert_eq!((programs.next_left(&mut host), programs.next_left(&mut host)), (Some(launching), None));
        assert!(table.get(runs).is_some());
    }

    #[test]
    fn a_damaged_order_makes_nothing() {
        let whole = plain();
        for length in 0..whole.len() {
            assert_eq!(Order::read(&whole[..length]).err(), Some(Errno::EINVAL), "{length} bytes");
        }
        let longer = [whole.clone(), [0].to_vec()].concat();
        assert_eq!(Order::read(&longer).err(), Some(Errno::EINVAL));
        // A length that goes beyond the end, and more texts than there are.
        let mut beyond = whole.clone();
        beyond[wire::TEXTS_OFFSET..][..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Order::read(&beyond).err(), Some(Errno::EINVAL));
        let mut many = whole.clone();
        many[wire::ARGUMENTS_OFFSET..][..4].copy_from_slice(&4000u32.to_le_bytes());
        assert_eq!(Order::read(&many).err(), Some(Errno::EINVAL));
        many[wire::ARGUMENTS_OFFSET..][..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Order::read(&many).err(), Some(Errno::E2BIG));
    }

    #[test]
    fn what_no_program_could_get_is_refused() {
        let refusal = |body: Vec<u8>| Order::read(&body).err();
        let none = (wire::MEMORY_GROUP_NONE, &b""[..]);
        let texts: [&[&[u8]]; 2] = [&[b"ls"], &[]];
        assert_eq!(refusal(body(wire::STREAMS_PIPES, [0, 0], none, b"/", [&[b"a\0b"], &[]])), Some(Errno::EINVAL));
        assert_eq!(refusal(body(wire::STREAMS_PIPES, [0, 0], none, b"/\0", texts)), Some(Errno::EINVAL));
        assert_eq!(refusal(body(wire::STREAMS_PIPES, [24, 80], none, b"", texts)), Some(Errno::EINVAL), "no terminal");
        assert_eq!(refusal(body(wire::STREAMS_TERMINAL, [24, 0], none, b"", texts)), Some(Errno::EINVAL));
        assert_eq!(refusal(body(9, [0, 0], none, b"", texts)), Some(Errno::EINVAL));
        for group in [(wire::MEMORY_GROUP_NONE, &b"g"[..]), (wire::MEMORY_GROUP_JOIN, b""), (wire::MEMORY_GROUP_CREATE, b"g"), (9, b"")] {
            assert_eq!(refusal(body(wire::STREAMS_PIPES, [0, 0], group, b"", texts)), Some(Errno::EINVAL));
        }
        let long = std::vec![b'x'; PATH_MAX_BYTES];
        assert_eq!(refusal(body(wire::STREAMS_PIPES, [0, 0], none, &long, texts)), Some(Errno::ENAMETOOLONG));
        assert_eq!(Order::read(&body(wire::STREAMS_TERMINAL, [24, 80], none, b"", texts)).unwrap().streams,
            Streams::Terminal { rows: 24, columns: 80 });
    }
}
