//! A system call that waits in the kernel until it can be answered.
//!
//! The kernel keeps the whole call: what the program asked for, read once
//! when it started, and a pin on what it asked it of
//! (`crate::blocked_retry`). When something it waits for changes, the kernel
//! runs it again. The host only learns the answer.

use alloc::vec::Vec;

use wasm_posix_shared::abi::extended_syscalls as ext;
use wasm_posix_shared::flags::O_NONBLOCK;
use wasm_posix_shared::rwf_flags::RWF_NOWAIT;
use wasm_posix_shared::socket::MSG_DONTWAIT;
use wasm_posix_shared::{Errno, Syscall};

use crate::IoBuffer;
use crate::ipc::SemOp;
use crate::guest_request::{GuestRequest, scalar_arguments};
use crate::ofd::{FileType, OpenFileDesc};
use crate::process::{HostIO, Process};
use crate::readiness_request::{Readiness, awaits_readiness};
use crate::socket::SocketState;
use crate::wait_queue::WakeSource;

/// Do not wait for a pipe (`splice`).
const SPLICE_F_NONBLOCK: u32 = 2;

/// Which way a call moves data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Receive,
    Send,
}

/// The direction of a call that transfers data, or `None` for any other.
pub fn transfer(nr: u32) -> Option<Direction> {
    match Syscall::from_u32(nr) {
        Some(Syscall::Read | Syscall::Pread | Syscall::Readv | Syscall::Recv | Syscall::Recvfrom | Syscall::Recvmsg) => {
            Some(Direction::Receive)
        }
        Some(Syscall::Write | Syscall::Pwrite | Syscall::Writev | Syscall::Send | Syscall::Sendto | Syscall::Sendmsg) => {
            Some(Direction::Send)
        }
        Some(_) => None,
        None => match nr {
            ext::SYS_PREADV | ext::SYS_PREADV2 => Some(Direction::Receive),
            ext::SYS_PWRITEV | ext::SYS_PWRITEV2 => Some(Direction::Send),
            _ => None,
        },
    }
}

/// How the dispatcher gets a call's arguments.
#[derive(Debug, PartialEq, Eq)]
pub enum Arguments {
    /// One buffer, which the kernel reads or writes in the program's memory.
    Buffer([i64; 6]),
    /// Structures the handler follows in the program's memory.
    Structures([i64; 6]),
    /// Copies in the kernel's memory.
    Copied(GuestRequest),
    /// What to become ready for, copied too.
    Readiness(Readiness),
}

/// A call as the program made it.
#[derive(Debug, PartialEq, Eq)]
pub struct Call {
    pub nr: u32,
    pub arguments: Arguments,
}

impl Call {
    pub fn read(
        host: &mut dyn HostIO,
        pid: u32,
        pointer_width: u8,
        nr: u32,
        raw: &[i64; 6],
    ) -> Result<Self, Errno> {
        let syscall = Syscall::from_u32(nr);
        if awaits_readiness(nr) {
            let request = Readiness::read(host, pid, pointer_width, nr, raw)?;
            return Ok(Self { nr, arguments: Arguments::Readiness(request) });
        }
        let named = match syscall {
            Some(Syscall::Sendto) => raw[5] as u32 != 0,
            Some(Syscall::Recvfrom) => raw[4] != 0,
            _ => transfer(nr).is_none() && nr != ext::SYS_GETRANDOM,
        };
        let structures = matches!(
            syscall,
            Some(Syscall::Readv | Syscall::Writev | Syscall::Sendmsg | Syscall::Recvmsg)
        ) || matches!(nr, ext::SYS_PREADV | ext::SYS_PREADV2 | ext::SYS_PWRITEV | ext::SYS_PWRITEV2);
        let arguments = if named {
            Arguments::Copied(GuestRequest::read(host, pid, pointer_width, nr, raw)?)
        } else if structures {
            let mut raw = *raw;
            if !matches!(syscall, Some(Syscall::Sendmsg | Syscall::Recvmsg)) && raw[2] == 0 {
                // An empty table's address is not looked at.
                raw[1] = 0;
            }
            Arguments::Structures(scalar_arguments(nr, &raw, pointer_width)?)
        } else {
            Arguments::Buffer(buffer_arguments(nr, raw, pointer_width)?)
        };
        Ok(Self { nr, arguments })
    }

    pub fn opens(&self) -> bool {
        matches!(Syscall::from_u32(self.nr), Some(Syscall::Open | Syscall::Openat))
    }

    fn args(&self) -> &[i64; 6] {
        match &self.arguments {
            Arguments::Buffer(args) | Arguments::Structures(args) => args,
            Arguments::Copied(request) => request.args(),
            Arguments::Readiness(_) => &[0; 6],
        }
    }

    /// The caller asked this call not to wait.
    fn must_not_wait(&self) -> bool {
        let args = self.args();
        match Syscall::from_u32(self.nr) {
            Some(Syscall::Send | Syscall::Recv | Syscall::Sendto | Syscall::Recvfrom) => {
                args[3] as u32 & MSG_DONTWAIT != 0
            }
            Some(Syscall::Sendmsg | Syscall::Recvmsg) => args[2] as u32 & MSG_DONTWAIT != 0,
            Some(_) => false,
            None => match self.nr {
                ext::SYS_PREADV2 | ext::SYS_PWRITEV2 => args[5] as u32 & RWF_NOWAIT != 0,
                ext::SYS_SPLICE => args[5] as u32 & SPLICE_F_NONBLOCK != 0,
                _ => false,
            },
        }
    }

    /// The descriptors this call waits for, and what it does with each.
    fn descriptors(&self) -> [Option<(i32, Direction)>; 2] {
        let args = self.args();
        let one = |direction| [Some((args[0] as i32, direction)), None];
        let from_to = |from: usize, to: usize| {
            [Some((args[to] as i32, Direction::Send)), Some((args[from] as i32, Direction::Receive))]
        };
        match (Syscall::from_u32(self.nr), self.nr) {
            (Some(Syscall::Accept), _) | (_, ext::SYS_ACCEPT4) => one(Direction::Receive),
            (Some(Syscall::Connect), _) => one(Direction::Send),
            (_, ext::SYS_SENDFILE) => from_to(1, 0),
            (_, ext::SYS_COPY_FILE_RANGE | ext::SYS_SPLICE) => from_to(0, 2),
            _ => transfer(self.nr).map_or([None, None], one),
        }
    }

    /// The time on the real-time clock, in seconds and nanoseconds, until
    /// which this call waits.
    fn until(&self) -> Option<(i64, i64)> {
        let Arguments::Copied(request) = &self.arguments else { return None };
        if !matches!(self.nr, ext::SYS_MQ_TIMEDSEND | ext::SYS_MQ_TIMEDRECEIVE) {
            return None;
        }
        let time = request.argument(4)?;
        let word = |at: usize| Some(i64::from_le_bytes(time.get(at..at + 8)?.try_into().ok()?));
        Some((word(0)?, word(8)?))
    }

    /// What this `semop` does.
    pub fn semaphore_operations(&self) -> Result<IoBuffer<SemOp>, Errno> {
        let Arguments::Copied(request) = &self.arguments else { return Err(Errno::EINVAL) };
        if self.nr != ext::SYS_SEMOP {
            return Err(Errno::EINVAL);
        }
        let bytes = request.argument(1).unwrap_or(&[]);
        let mut operations = IoBuffer::try_with_capacity(bytes.len() / 6)?;
        for operation in bytes.chunks_exact(6) {
            let word = |at: usize| u16::from_le_bytes([operation[at], operation[at + 1]]);
            operations.push(SemOp { num: word(0), op: word(2) as i16, flg: word(4) });
        }
        Ok(operations)
    }
}

/// The scalars of a call with one buffer. Its address stays the program's.
fn buffer_arguments(nr: u32, raw: &[i64; 6], pointer_width: u8) -> Result<[i64; 6], Errno> {
    use wasm_posix_shared::platform_limits::MAX_REPORTABLE_TRANSFER_BYTES;
    let mut args = scalar_arguments(nr, raw, pointer_width)?;
    // Only `getrandom` has no descriptor before its buffer.
    let at = usize::from(nr != ext::SYS_GETRANDOM);
    // Not looked at if the buffer is empty.
    args[at] = if args[at + 1] == 0 { 0 } else { crate::guest_request::address(raw[at], pointer_width)? as i64 };
    if matches!(Syscall::from_u32(nr), Some(Syscall::Recv | Syscall::Recvfrom)) {
        // The size of a buffer is no request for so much.
        args[2] = (args[2] as u64).min(MAX_REPORTABLE_TRANSFER_BYTES as u64) as i64;
    }
    Ok(args)
}

/// What a call that would block waits for.
#[derive(Debug, PartialEq, Eq)]
pub struct Wait {
    pub sources: Vec<WakeSource>,
    /// The socket's timeout for this direction.
    pub timeout_ns: Option<u64>,
    /// The end the caller gave, on the real-time clock.
    pub until: Option<(i64, i64)>,
    /// The answer once the time is up.
    pub timed_out: i32,
}

impl Default for Wait {
    fn default() -> Self {
        Self { sources: Vec::new(), timeout_ns: None, until: None, timed_out: -(Errno::EAGAIN as i32) }
    }
}

/// How a call waits that does not say what it waits for, or `None` if it does
/// not wait. A file that is being fetched counts among what the kernel hears of.
fn wait_for_anything(proc: &Process, tid: u32, call: &Call) -> Option<Wait> {
    let source = match Syscall::from_u32(call.nr) {
        Some(Syscall::Open | Syscall::Openat) => {
            let owner = u64::from(proc.pid) << 32 | u64::from(tid);
            // SAFETY: the kernel lock is held.
            let fifo = unsafe { crate::pipe::global_pipe_table() }.find_fifo_open(owner);
            fifo.map_or(WakeSource::Readiness, |index| WakeSource::Pipe(index as u32))
        }
        Some(Syscall::Truncate | Syscall::Ftruncate) => WakeSource::Readiness,
        // A mapping of a file, or a file that a mapping writes to.
        Some(Syscall::Mmap | Syscall::Munmap | Syscall::Mprotect | Syscall::Mremap) => WakeSource::Readiness,
        None if call.nr == ext::SYS_MSYNC => WakeSource::Readiness,
        // The sound that is still to be played, or whatever else a device does.
        Some(Syscall::Close | Syscall::Ioctl) => {
            let ofd = proc.fd_table.get(call.args()[0] as i32).ok().and_then(|entry| proc.ofd_table.get(entry.ofd_ref.0));
            let playing = ofd.filter(|ofd| ofd.file_type == FileType::PcmPlayback)
                .and_then(|ofd| crate::audio::wake_token_for_handle(ofd.host_handle).ok());
            playing.map_or(WakeSource::Readiness, WakeSource::Pipe)
        }
        // The host says when it has the answer (`crate::net_stream::changed`).
        Some(Syscall::Getaddrinfo) => WakeSource::Readiness,
        None if call.nr == ext::SYS_FALLOCATE => WakeSource::Readiness,
        // Making a group whose room belongs to one that is ending.
        None if call.nr == wasm_posix_shared::extension_requests::MEMGROUP_V1 => WakeSource::Readiness,
        None if call.nr == wasm_posix_shared::extension_requests::KGPU_V2 => WakeSource::Readiness,
        _ => return None,
    };
    Some(Wait { sources: alloc::vec![source], ..Wait::default() })
}

/// How `call` of thread `tid` waits now that it would block, or `None` if it
/// must not and its error is its answer.
pub fn wait_of(proc: &Process, tid: u32, call: &Call) -> Option<Wait> {
    if proc.entropy_reads.delivered(tid).is_some() {
        return Some(Wait::default());
    }
    if let Arguments::Readiness(request) = &call.arguments {
        let mut wait = Wait { timeout_ns: request.timeout_ns, timed_out: 0, ..Wait::default() };
        for fd in request.descriptors(call.nr) {
            let ofd = proc.fd_table.get(fd).ok().and_then(|entry| proc.ofd_table.get(entry.ofd_ref.0));
            if let Some(ofd) = ofd {
                watch(proc, ofd, None, &mut wait);
            }
        }
        return Some(wait);
    }
    let object = call.args()[0] as i32;
    // The handlers of these say themselves when a caller does not want to wait
    // (`crate::wait_park::note_eagain_final`).
    let queue = match call.nr {
        ext::SYS_MQ_TIMEDSEND | ext::SYS_MQ_TIMEDRECEIVE => {
            unsafe { crate::mqueue::global_mqueue_table() }.wake_source(object as u32)?
        }
        ext::SYS_MSGSND | ext::SYS_MSGRCV => unsafe { crate::ipc::global_ipc_table() }.msg_wake_source(object)?,
        ext::SYS_SEMOP => unsafe { crate::ipc::global_ipc_table() }.sem_wake_source(object)?,
        _ => return wait_for_descriptors(proc, call).or_else(|| wait_for_anything(proc, tid, call)),
    };
    let until = call.until();
    let timed_out = -(if until.is_some() { Errno::ETIMEDOUT } else { Errno::EAGAIN } as i32);
    Some(Wait { sources: alloc::vec![queue], until, timed_out, ..Wait::default() })
}

fn wait_for_descriptors(proc: &Process, call: &Call) -> Option<Wait> {
    if call.must_not_wait() {
        return None;
    }
    let mut wait = Wait::default();
    for (fd, direction) in call.descriptors().into_iter().flatten() {
        let ofd = proc.ofd_table.get(proc.fd_table.get(fd).ok()?.ofd_ref.0)?;
        let nonblocking = match ofd.file_type {
            FileType::PcmPlayback => crate::audio::is_nonblock(ofd.host_handle).unwrap_or(false),
            _ => ofd.status_flags() & O_NONBLOCK != 0,
        };
        if nonblocking {
            return None;
        }
        if Syscall::from_u32(call.nr) == Some(Syscall::Connect) {
            // The connection goes on without the call.
            wait.timed_out = -(Errno::EINPROGRESS as i32);
        }
        watch(proc, ofd, Some(direction), &mut wait);
    }
    (!wait.sources.is_empty()).then_some(wait)
}

/// Add to `wait` what tells that a transfer in `direction` on `ofd` may go on,
/// or that anything about it changed.
fn watch(proc: &Process, ofd: &OpenFileDesc, direction: Option<Direction>, wait: &mut Wait) {
    let index = -(ofd.host_handle + 1);
    let mut sources = [None; 3];
    match ofd.file_type {
        FileType::Pipe if ofd.host_handle < 0 => sources[0] = Some(WakeSource::Pipe(index as u32)),
        FileType::EventFd => sources[0] = Some(WakeSource::EventFd(index as u32)),
        FileType::PcmPlayback => {
            sources[0] = crate::audio::wake_token_for_handle(ofd.host_handle).ok().map(WakeSource::Pipe);
        }
        FileType::Epoll => {
            sources[..2].copy_from_slice(&crate::epoll::wake_sources(index as usize));
        }
        FileType::Socket => {
            let Some(sock) = proc.sockets.get(index as usize) else { return };
            let pipe = |pipe: Option<usize>| pipe.map(|pipe| WakeSource::Pipe(pipe as u32));
            let timeout_us = match direction {
                Some(Direction::Receive) => {
                    sources[0] = pipe(sock.recv_buf_idx);
                    sock.recv_timeout_us
                }
                Some(Direction::Send) => {
                    sources[0] = pipe(sock.send_buf_idx);
                    sock.send_timeout_us
                }
                None => {
                    // Its state matters as well as its data.
                    sources = [pipe(sock.recv_buf_idx), pipe(sock.send_buf_idx), Some(WakeSource::Readiness)];
                    0
                }
            };
            if timeout_us > 0 {
                wait.timeout_ns.get_or_insert((timeout_us as u64).saturating_mul(1000));
            }
            // A datagram's arrival is told to who has shown an interest.
            sock.poll_identity.set(Some(ofd.ofd_id));
            if let (SocketState::Listening, Some(listener)) = (sock.state, sock.accept_wake_idx) {
                sources[0] = Some(WakeSource::Accept(listener));
            }
        }
        _ => {}
    }
    if sources.iter().all(Option::is_none) {
        sources[0] = Some(WakeSource::Readiness);
    }
    for source in sources.into_iter().flatten() {
        if !wait.sources.contains(&source) {
            wait.sources.push(source);
        }
    }
}

/// A call that waits.
#[derive(Debug, PartialEq, Eq)]
pub struct BlockedCall {
    pub call: Call,
    /// The pin on what it acts on, or 0.
    pub token: i64,
    /// The answer once its time is up.
    pub timed_out: i32,
    /// Its time is up: it looks once more.
    pub over: bool,
    /// Whether `SA_RESTART` may make the call again after a caught signal. A
    /// call with a socket timeout would wait its whole timeout once more.
    pub restartable: bool,
    /// What it waits for changed while its process was stopped.
    pub missed: bool,
    /// It waits for nothing and goes on by itself, with so many bytes done.
    pub delivered: i32,
    /// It waits for room for the rest of a write, with so many bytes written.
    pub written: i32,
}

impl BlockedCall {
    /// The answer if a signal or a cancellation ends it.
    pub fn interrupted_value(&self) -> i32 {
        self.done().unwrap_or(-(Errno::EINTR as i32))
    }

    /// The answer if its time is up and it still would block.
    pub fn timed_out_value(&self) -> i32 {
        self.done().unwrap_or(self.timed_out)
    }

    /// The bytes it has transferred, if any: the answer however it ends early.
    fn done(&self) -> Option<i32> {
        Some(self.delivered.max(self.written)).filter(|&bytes| bytes > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wait_park::{Due, Parks, Resume};
    use crate::wait_queue::{WaitKind, WaiterId};
    use alloc::vec;

    const MS: i64 = 1_000_000;

    fn blocked(token: i64) -> BlockedCall {
        let call = Call { nr: Syscall::Read as u32, arguments: Arguments::Buffer([3, 0x1000, 16, 0, 0, 0]) };
        BlockedCall { call, token, timed_out: -(Errno::EAGAIN as i32), over: false, restartable: true, missed: false, delivered: 0, written: 0 }
    }

    fn wait(parks: &mut Parks, pid: u32, source: WakeSource, deadline: Option<i64>, call: BlockedCall) -> u64 {
        parks.park(pid, pid, WaitKind::Poll, vec![source], deadline, Resume::Call(call)).unwrap()
    }

    fn due(parks: &mut Parks, now: Option<i64>, stopped: bool) -> Vec<(WaiterId, u32, u32, BlockedCall)> {
        let dirty = parks.take_dirty_sources();
        let calls = parks.take_due(&dirty, now, &|_| stopped).into_iter();
        calls.map(|(id, pid, tid, due)| match due {
            Due::Call(call) => (id, pid, tid, call),
            Due::Epoll(_) => unreachable!("no epoll waits here"),
        }).collect()
    }

    #[test]
    fn a_call_that_goes_on_has_a_part_of_every_turn_and_ends_with_what_it_has() {
        let mut parks = Parks::new();
        wait(&mut parks, 5, WakeSource::Readiness, None, BlockedCall { delivered: 100, ..blocked(0) });
        parks.go_on_next_turn();
        assert_eq!(parks.next_timeout_ns(7 * MS), Some(0), "nothing to wait for");
        assert!(due(&mut parks, None, false).is_empty(), "not before the host had its turn");
        let (id, _, _, call) = due(&mut parks, Some(7 * MS), false).pop().unwrap();
        parks.keep_call(id, BlockedCall { delivered: 200, ..call });
        assert_eq!(parks.next_timeout_ns(7 * MS), Some(0));
        // A stopped process has no part, and nobody is asked to come back.
        assert!(due(&mut parks, Some(8 * MS), true).is_empty());
        assert_eq!(parks.next_timeout_ns(8 * MS), None);
        let (id, _, _, call) = due(&mut parks, None, false).pop().unwrap();
        parks.keep_call(id, call);
        assert!(parks.cancel_task(5, 5));
        assert_eq!(parks.take_completions().pop().map(|end| end.value), Some(200));
    }

    #[test]
    fn a_write_that_waits_for_more_room_ends_with_what_it_wrote() {
        let mut parks = Parks::new();
        let part = || BlockedCall {
            written: 70_000,
            ..blocked(9)
        };
        assert_eq!(
            (part().interrupted_value(), part().timed_out_value()),
            (70_000, 70_000)
        );
        assert_eq!(blocked(9).timed_out_value(), -(Errno::EAGAIN as i32));
        wait(&mut parks, 5, WakeSource::Pipe(3), None, part());
        assert!(
            due(&mut parks, Some(MS), false).is_empty(),
            "it does not go on by itself"
        );
        parks.note_source_ready(WakeSource::Pipe(3));
        let (id, _, _, call) = due(&mut parks, None, false).pop().unwrap();
        parks.keep_call(
            id,
            BlockedCall {
                written: 80_000,
                ..call
            },
        );
        assert!(parks.cancel_task(5, 5));
        assert_eq!(
            parks.take_completions().pop().map(|end| end.value),
            Some(80_000)
        );
        assert_eq!(parks.take_released_retry_bindings(), vec![(5, 5, 9)]);
    }

    #[test]
    fn a_buffer_is_where_its_call_has_it() {
        let read = |nr, raw| match Call::read(&mut crate::process::test_host::GuestMemoryHost::new(0, 0), 1, 4, nr, &raw) {
            Ok(Call { arguments: Arguments::Buffer(args), .. }) => args,
            other => panic!("{other:?}"),
        };
        let high = 0xf000_0000_u32 as i32 as i64;
        assert_eq!(read(ext::SYS_GETRANDOM, [high, 16, 0, 0, 0, 0])[..3], [0xf000_0000, 16, 0]);
        assert_eq!(read(ext::SYS_GETRANDOM, [high, 0, 0, 0, 0, 0])[..3], [0, 0, 0]);
        assert_eq!(read(Syscall::Read as u32, [3, high, 16, 0, 0, 0])[..3], [3, 0xf000_0000, 16]);
        assert_eq!(read(Syscall::Read as u32, [3, high, 0, 0, 0, 0])[..3], [3, 0, 0]);
    }

    #[test]
    fn a_call_waits_unless_it_or_its_descriptor_says_not_to() {
        use wasm_posix_shared::socket::{AF_INET, SOCK_DGRAM};
        let mut proc = Process::new(1);
        let mut host = crate::process::test_host::GuestMemoryHost::new(0, 0x1000);
        let (reader, writer) = crate::syscalls::sys_pipe(&mut proc).unwrap();
        let socket = crate::syscalls::sys_socket(&mut proc, &mut host, AF_INET, SOCK_DGRAM, 0).unwrap();
        let mut wait = |proc: &Process, nr: u32, raw: [i64; 6]| {
            wait_of(proc, 1, &Call::read(&mut host, 1, 4, nr, &raw).unwrap())
        };
        let read = |fd: i32| (Syscall::Read as u32, [i64::from(fd), 0x100, 8, 0, 0, 0]);
        let recv = |flags: u32| (Syscall::Recvfrom as u32, [i64::from(socket), 0x100, 8, i64::from(flags), 0, 0]);

        let pipe = wait(&proc, read(reader).0, read(reader).1).unwrap();
        assert!(matches!(pipe.sources[..], [WakeSource::Pipe(_)]) && pipe.timeout_ns.is_none());
        let vector = [i64::from(writer), 0, 0, 0, 0, i64::from(RWF_NOWAIT)];
        assert_eq!(wait(&proc, ext::SYS_PWRITEV, vector).unwrap(), pipe, "that is no argument of this call");
        assert_eq!(wait(&proc, ext::SYS_PWRITEV2, vector), None);

        assert_eq!(wait(&proc, recv(MSG_DONTWAIT).0, recv(MSG_DONTWAIT).1), None);
        let datagram = wait(&proc, recv(0).0, recv(0).1).unwrap();
        assert_eq!(&datagram.sources[..], [WakeSource::Readiness]);
        let index = -(proc.ofd_table.get(proc.fd_table.get(socket).unwrap().ofd_ref.0).unwrap().host_handle + 1);
        let mut options = proc.sockets.get_mut(index as usize).unwrap();
        options.recv_timeout_us = 5;
        drop(options);
        assert_eq!(wait(&proc, recv(0).0, recv(0).1).unwrap().timeout_ns, Some(5000));

        for fd in [reader, socket] {
            let index = proc.fd_table.get(fd).unwrap().ofd_ref.0;
            proc.ofd_table.set_status_flags(index, O_NONBLOCK);
            assert_eq!(wait(&proc, read(fd).0, read(fd).1), None);
        }
    }

    #[test]
    fn a_sound_stream_says_itself_whether_a_write_waits() {
        use wasm_posix_shared::flags::O_WRONLY;
        let mut proc = Process::new(1);
        let mut host = crate::process::test_host::GuestMemoryHost::new(0, 0x1000);
        let sound = proc
            .open_descriptor(FileType::PcmPlayback, O_WRONLY, b"/dev/dsp", 0, |_, _| crate::audio::open_stream())
            .unwrap();
        let write = Call::read(&mut host, 1, 4, Syscall::Write as u32, &[i64::from(sound), 0x100, 8, 0, 0, 0]).unwrap();
        assert!(wait_of(&proc, 1, &write).is_some());
        let handle = proc.ofd_table.get(proc.fd_table.get(sound).unwrap().ofd_ref.0).unwrap().host_handle;
        // As SNDCTL_DSP_NONBLOCK does, which leaves the descriptor's flags.
        crate::audio::set_nonblock(handle, true).unwrap();
        assert_eq!(wait_of(&proc, 1, &write), None);
    }

    #[test]
    fn a_copy_waits_for_both_ends() {
        let mut proc = Process::new(1);
        let mut host = crate::process::test_host::GuestMemoryHost::new(0, 0x1000);
        let (from, _) = crate::syscalls::sys_pipe(&mut proc).unwrap();
        let (_, to) = crate::syscalls::sys_pipe(&mut proc).unwrap();
        let pipe = |proc: &Process, fd: i32| {
            let ofd = proc.ofd_table.get(proc.fd_table.get(fd).unwrap().ofd_ref.0).unwrap();
            WakeSource::Pipe((-(ofd.host_handle + 1)) as u32)
        };
        let both = [pipe(&proc, to), pipe(&proc, from)];
        let mut wait = |proc: &Process, nr: u32, raw: [i64; 6]| {
            wait_of(proc, 1, &Call::read(&mut host, 1, 4, nr, &raw).unwrap())
        };
        let (from_word, to_word) = (i64::from(from), i64::from(to));
        for (nr, raw) in [
            (ext::SYS_SENDFILE, [to_word, from_word, 0, 8, 0, 0]),
            (ext::SYS_SPLICE, [from_word, 0, to_word, 0, 8, 0]),
            (ext::SYS_COPY_FILE_RANGE, [from_word, 0, to_word, 0, 8, 0]),
        ] {
            assert_eq!(wait(&proc, nr, raw).unwrap().sources, both, "{nr}");
        }
        let splice = [from_word, 0, to_word, 0, 8, i64::from(SPLICE_F_NONBLOCK)];
        assert_eq!(wait(&proc, ext::SYS_SPLICE, splice), None);
        proc.ofd_table.set_status_flags(proc.fd_table.get(from).unwrap().ofd_ref.0, O_NONBLOCK);
        assert_eq!(wait(&proc, ext::SYS_SENDFILE, [to_word, from_word, 0, 8, 0, 0]), None);
    }

    #[test]
    fn a_poll_waits_for_all_it_asks_about() {
        use wasm_posix_shared::socket::{AF_UNIX, SOCK_STREAM};
        let mut proc = Process::new(1);
        let mut host = crate::process::test_host::GuestMemoryHost::new(0, 0x1000);
        let (reader, _) = crate::syscalls::sys_pipe(&mut proc).unwrap();
        let event = crate::syscalls::sys_eventfd2(&mut proc, 0, 0).unwrap();
        let epoll = crate::syscalls::sys_epoll_create1(&mut proc, 0).unwrap();
        let (left, _) = crate::syscalls::sys_socketpair(&mut proc, &mut host, AF_UNIX, SOCK_STREAM, 0).unwrap();
        let entries: Vec<u8> = [reader, event, epoll, left, reader, -1, 77]
            .iter()
            .flat_map(|fd| [fd.to_le_bytes(), [1, 0, 0, 0]].concat())
            .collect();
        assert!(host.proc_write_bytes(1, 0x100, &entries) >= 0);
        let raw = [0x100, 7, 25, 0, 0, 0];
        let wait = wait_of(&proc, 1, &Call::read(&mut host, 1, 4, Syscall::Poll as u32, &raw).unwrap()).unwrap();
        assert!(matches!(
            wait.sources[..],
            [
                WakeSource::Pipe(_),
                WakeSource::EventFd(_),
                WakeSource::EpollReady(_),
                WakeSource::Pipe(_),
                WakeSource::Pipe(_),
                WakeSource::Readiness,
            ]
        ), "{:?}", wait.sources);
        assert_eq!((wait.timeout_ns, wait.timed_out), (Some(25_000_000), 0));
    }

    #[test]
    fn a_connection_that_takes_too_long_goes_on_without_the_call() {
        use wasm_posix_shared::socket::{AF_INET, SOCK_STREAM};
        let mut proc = Process::new(1);
        let mut host = crate::process::test_host::GuestMemoryHost::new(0, 0x1000);
        let socket = crate::syscalls::sys_socket(&mut proc, &mut host, AF_INET, SOCK_STREAM, 0).unwrap();
        let connect = Call::read(&mut host, 1, 4, Syscall::Connect as u32, &[i64::from(socket), 0x100, 16, 0, 0, 0]);
        let index = -(proc.ofd_table.get(proc.fd_table.get(socket).unwrap().ofd_ref.0).unwrap().host_handle + 1);
        let pipes = crate::net_stream::begin().unwrap();
        {
            let mut socket = proc.sockets.get_mut(index as usize).unwrap();
            (socket.state, socket.host_connection_id) = (SocketState::Connecting, pipes.token);
            (socket.recv_buf_idx, socket.send_buf_idx) = (Some(pipes.incoming), Some(pipes.outgoing));
        }
        let wait = wait_of(&proc, 1, &connect.unwrap()).unwrap();
        assert_eq!(&wait.sources[..], [WakeSource::Pipe(pipes.outgoing as u32)]);
        assert_eq!(wait.timed_out, -(Errno::EINPROGRESS as i32));
    }

    #[test]
    fn a_call_runs_again_only_when_what_it_waits_for_changes() {
        let mut parks = Parks::new();
        let generation = wait(&mut parks, 4, WakeSource::Pipe(7), None, blocked(9));
        parks.note_source_ready(WakeSource::Pipe(8));
        parks.note_source_ready(WakeSource::Readiness);
        assert!(!parks.awaits_settle() && due(&mut parks, Some(MS), false).is_empty(), "other changes");

        parks.note_source_ready(WakeSource::Pipe(7));
        assert!(parks.awaits_settle());
        let (id, _, _, call) = due(&mut parks, None, false).pop().unwrap();
        parks.keep_call(id, call);
        assert!(due(&mut parks, None, false).is_empty(), "nothing changed since");

        parks.note_source_ready(WakeSource::Pipe(7));
        let (id, _, _, call) = due(&mut parks, None, false).pop().unwrap();
        parks.finish_call(id, call, 5, 0);
        assert!(parks.awaits_settle(), "the host does not know the answer yet");
        let done = parks.take_completions();
        assert_eq!((done[0].generation, done[0].value), (generation, 5));
        assert_eq!(parks.take_released_retry_bindings(), vec![(4, 4, 9)]);
    }

    #[test]
    fn a_call_looks_once_more_when_its_time_is_up() {
        let mut parks = Parks::new();
        wait(&mut parks, 4, WakeSource::Pipe(7), Some(5 * MS), blocked(1));
        assert!(due(&mut parks, Some(4 * MS), false).is_empty());
        let (id, _, _, call) = due(&mut parks, Some(5 * MS), false).pop().unwrap();
        assert!(call.over);
        assert!(parks.expire(5 * MS).is_empty() && parks.take_completions().is_empty(), "its caller answers it");
        parks.finish_call(id, call, -(Errno::EAGAIN as i32), 0);
        assert_eq!(parks.take_released_retry_bindings(), vec![(4, 4, 1)]);
    }

    #[test]
    fn a_stopped_process_makes_its_calls_when_it_goes_on() {
        let mut parks = Parks::new();
        wait(&mut parks, 4, WakeSource::Pipe(7), None, blocked(1));
        parks.note_source_ready(WakeSource::Pipe(7));
        assert!(due(&mut parks, None, true).is_empty());
        assert!(!parks.awaits_settle(), "nothing to do until it goes on");
        assert_eq!(due(&mut parks, None, false).len(), 1);
        assert!(due(&mut parks, None, false).is_empty());
    }

    #[test]
    fn a_call_that_is_gone_is_not_put_back() {
        let mut parks = Parks::new();
        wait(&mut parks, 4, WakeSource::Pipe(7), None, blocked(1));
        parks.note_source_ready(WakeSource::Pipe(7));
        let (id, _, _, call) = due(&mut parks, None, false).pop().unwrap();
        parks.retire_process(4);
        parks.keep_call(id, call);
        assert!(parks.is_empty() && parks.take_released_retry_bindings().is_empty());
    }
}
