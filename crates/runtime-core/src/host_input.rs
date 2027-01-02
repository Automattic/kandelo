//! Standard input that the owner of the computer gives to programs.
//!
//! Descriptor 0 of a program that the host started without a terminal is the
//! read end of a pipe. Its write end is here. The pipe is bounded, so input
//! can wait until a program reads: then the request that brought it waits, and
//! those after it wait for their turn.

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};

use wasm_posix_shared::Errno;
use wasm_posix_shared::device_notice_wire::KIND_COMPUTER_REQUEST;

use crate::outside_pipes::{self, Owner};
use crate::pipe::global_pipe_table;
use crate::process_table::ProcessTable;
use crate::wakeup::{WAKE_READABLE, WAKE_WRITABLE};

/// How many parents up a program's input can come from.
const MAX_GENERATIONS: usize = 64;

pub struct HostInput {
    /// Whose input which pipe is: of the program that was started with it, and
    /// of descendants that input was sent to.
    pipes: BTreeMap<u32, usize>,
    /// Requests with input for each pipe, in the order in which they came. The
    /// first is the one that writes.
    waiting: BTreeMap<usize, VecDeque<u32>>,
    /// Programs whose input has ended.
    ended: BTreeSet<u32>,
}

static INPUT: spin::Mutex<HostInput> = spin::Mutex::new(HostInput::new());

pub fn with<R>(f: impl FnOnce(&mut HostInput) -> R) -> R {
    f(&mut INPUT.lock())
}

fn changes(pipe: usize) -> [(usize, u8); 2] {
    [(pipe, WAKE_READABLE), (pipe, WAKE_WRITABLE)]
}

fn has_reader(pipe: usize) -> bool {
    // SAFETY: the kernel is entered by one caller at a time, and nothing
    // called here enters the table again.
    unsafe { global_pipe_table() }.get(pipe).is_some_and(|pipe| pipe.is_read_end_open())
}

impl HostInput {
    const fn new() -> Self {
        Self { pipes: BTreeMap::new(), waiting: BTreeMap::new(), ended: BTreeSet::new() }
    }

    /// Descriptor 0 of `pid` is `pipe` now, whose write end this has.
    pub fn attach(&mut self, table: &ProcessTable, pid: u32, pipe: usize) {
        // Nothing is asked of a program that is no more.
        self.ended.retain(|pid| table.get(*pid).is_some());
        self.ended.remove(&pid);
        self.pipes.insert(pid, pipe);
        self.waiting.insert(pipe, VecDeque::new());
    }

    /// The pipe that `pid` reads its input from: its own, or that of the
    /// nearest parent. A child that inherited descriptor 0 reads its parent's,
    /// also when the parent has ended. `EPIPE` if there is none any more.
    fn pipe_of(&mut self, table: &ProcessTable, pid: u32) -> Result<usize, Errno> {
        let mut at = pid;
        for _ in 0..MAX_GENERATIONS {
            if let Some(pipe) = self.pipes.get(&at).copied() {
                // Its parent may have ended when the next input comes.
                self.pipes.insert(pid, pipe);
                return Ok(pipe);
            }
            if self.ended.contains(&at) {
                break;
            }
            at = table.get(at).ok_or(Errno::EPIPE)?.ppid;
        }
        Err(Errno::EPIPE)
    }

    /// Request `id` brings input for `pid`. Returns the pipe it goes to.
    pub fn begin(&mut self, table: &ProcessTable, id: u32, pid: u32) -> Result<usize, Errno> {
        let pipe = self.pipe_of(table, pid)?;
        self.waiting.entry(pipe).or_default().push_back(id);
        Ok(pipe)
    }

    /// Write the `bytes` of request `id` to `pipe`. Returns how many there was
    /// room for. If not for all, or if it is `EAGAIN` because another request
    /// comes first, a notice for the request follows when it can go on.
    pub fn write(&mut self, id: u32, pipe: usize, bytes: &[u8]) -> Result<usize, Errno> {
        // After its end, the pipe's number may be that of another.
        let waiting = self.waiting.get(&pipe).filter(|waiting| waiting.contains(&id)).ok_or(Errno::EPIPE)?;
        let is_first = waiting.front() == Some(&id);
        if !has_reader(pipe) {
            self.close(pipe);
            return Err(Errno::EPIPE);
        }
        if !is_first {
            return Err(Errno::EAGAIN);
        }
        // This write is no news for the request itself.
        outside_pipes::unwatch(changes(pipe));
        // SAFETY: see `has_reader`.
        let written = match unsafe { global_pipe_table() }.get_mut(pipe) {
            Some(pipe) => pipe.try_write(bytes)?,
            None => return Err(Errno::EPIPE),
        };
        if written < bytes.len() {
            outside_pipes::watch(changes(pipe), Owner::Input(id));
        }
        Ok(written)
    }

    /// Request `id` has nothing more for `pipe`. The input ends with it if
    /// `last`.
    pub fn end(&mut self, id: u32, pipe: usize, last: bool) {
        let Some(waiting) = self.waiting.get_mut(&pipe) else { return };
        let was_first = waiting.front() == Some(&id);
        waiting.retain(|waiting| *waiting != id);
        if last {
            self.close(pipe);
        } else if was_first {
            outside_pipes::unwatch(changes(pipe));
            if let Some(next) = waiting.front() {
                crate::device_notice::push_once(KIND_COMPUTER_REQUEST, *next);
            }
        }
    }

    /// Process `pid` has ended. Its children may still read its input.
    pub fn process_ended(&mut self, pid: u32) {
        if let Some(pipe) = self.pipes.get(&pid).copied()
            && !has_reader(pipe)
        {
            self.close(pipe);
        }
    }

    /// Readers of `pipe` see its end after what is in it. Whatever still waits
    /// to be written has nobody to read it.
    fn close(&mut self, pipe: usize) {
        let Some(waiting) = self.waiting.remove(&pipe) else { return };
        outside_pipes::unwatch(changes(pipe));
        for id in waiting {
            crate::device_notice::push_once(KIND_COMPUTER_REQUEST, id);
        }
        let ended = &mut self.ended;
        self.pipes.retain(|pid, theirs| {
            let stays = *theirs != pipe;
            if !stays {
                ended.insert(*pid);
            }
            stays
        });
        // SAFETY: see `has_reader`.
        let pipes = unsafe { global_pipe_table() };
        if let Some(pipe) = pipes.get_mut(pipe) {
            pipe.close_write_end();
        }
        pipes.free_if_closed(pipe);
    }
}
