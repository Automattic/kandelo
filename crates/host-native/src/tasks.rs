//! The guests' threads, as the kernel pump sees them.
//!
//! Each runs on an operating-system thread of its own and has a syscall
//! channel in its program's memory. The kernel decides everything about them
//! (`runtime_core::thread_create`, `runtime_core::thread_slots`); this only
//! starts and ends them, as `host/src/thread-workers.ts` does for JavaScript.

use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, JoinHandle};

use anyhow::{Context, Result, ensure};
use wasm_posix_shared::{ChannelStatus, channel::SYSCALL_OFFSET};
use wasm_posix_shared::process_memory::THREAD_SLOT_CHANNEL_PRIMARY_PAGE;
use wasm_posix_shared::thread_slot_contract::LAUNCH_RECORD_BYTES;
use wasmtime::SharedMemory;

use crate::{GUEST_THREAD_STACK, Guest, PAGE_BYTES, Startup, atomic_status, read, u32_at, u64_at};
use std::sync::atomic::Ordering;

/// What the pump waits for. A number is the id of a guest thread.
pub enum Event {
    Request(u32),
    /// It has left the guest, and cannot touch its memory any more.
    Ended(u32, Result<()>),
    /// Not from a guest thread.
    Link(crate::links::News),
}

/// Where a thread starts.
pub enum Start {
    Main(Startup),
    /// Where its parent forked.
    Forked(crate::forks::Child),
    Thread {
        /// An index into the program's function table.
        function: u32,
        argument: u32,
        stack: u32,
        tls: u32,
        thread_pointer: u32,
    },
}

struct Task {
    pid: u32,
    memory: SharedMemory,
    channel: u64,
    /// The kernel's id of its slot. The main thread has none.
    slot: Option<u32>,
    /// The kernel keeps its request until it can answer.
    waits: bool,
    /// Tells the listener to look at the channel again.
    look: Sender<()>,
    listener: JoinHandle<()>,
    thread: JoinHandle<()>,
}

/// What `kernel_thread_create` says about a new thread.
pub struct Launch {
    pub tid: u32,
    pub slot: u32,
    address: u64,
    tls: u32,
    function: u32,
    argument: u32,
    stack: u32,
    thread_pointer: u32,
}

impl Launch {
    pub fn decode(record: &[u8]) -> Result<Self> {
        ensure!(
            record.len() == LAUNCH_RECORD_BYTES as usize,
            "short thread launch record"
        );
        let field = |index: usize| u64_at(record, index * 8);
        let word = |index: usize| {
            u32::try_from(field(index)).context("thread launch is outside a wasm32 guest")
        };
        Ok(Self {
            slot: word(0)?,
            address: field(1),
            tls: word(3)?,
            tid: word(5)?,
            function: word(6)?,
            argument: word(7)?,
            stack: word(8)?,
            thread_pointer: word(9)?,
        })
    }

    fn channel(&self) -> u64 {
        self.address + (THREAD_SLOT_CHANNEL_PRIMARY_PAGE as usize * PAGE_BYTES) as u64
    }
}

pub struct Tasks {
    events: Receiver<Event>,
    send: Sender<Event>,
    tasks: BTreeMap<u32, Task>,
}

impl Tasks {
    pub fn new() -> Self {
        let (send, events) = channel();
        Self {
            events,
            send,
            tasks: BTreeMap::new(),
        }
    }

    pub fn sender(&self) -> Sender<Event> {
        self.send.clone()
    }

    pub fn events(&self) -> &Receiver<Event> {
        &self.events
    }

    fn task(&self, tid: u32) -> Result<&Task> {
        self.tasks.get(&tid).with_context(|| format!("no guest thread {tid}"))
    }

    /// The process a thread is of.
    pub fn process(&self, tid: u32) -> Result<u32> {
        Ok(self.task(tid)?.pid)
    }

    /// Where a thread has its channel.
    pub fn channel(&self, tid: u32) -> Result<u64> {
        Ok(self.task(tid)?.channel)
    }

    /// Whether any thread of process `pid` is left.
    pub fn any_of(&self, pid: u32) -> bool {
        self.tasks.values().any(|task| task.pid == pid)
    }

    /// Start the thread that `clone` asked for.
    pub fn start_thread(&mut self, pid: u32, guest: &Guest, launch: &Launch) -> Result<()> {
        self.start(
            pid,
            launch.tid,
            guest,
            launch.channel(),
            Some(launch.slot),
            Start::Thread {
                function: launch.function,
                argument: launch.argument,
                stack: launch.stack,
                tls: launch.tls,
                thread_pointer: launch.thread_pointer,
            },
        )
    }

    pub fn start(
        &mut self, pid: u32, tid: u32, guest: &Guest, channel: u64, slot: Option<u32>, start: Start,
    ) -> Result<()> {
        let memory = guest.memory.clone();
        let (guest, send) = (guest.clone(), self.send.clone());
        let thread = thread::Builder::new()
            .name(format!("guest {tid}"))
            .stack_size(GUEST_THREAD_STACK)
            .spawn(move || {
                let result = guest.run(channel, start);
                let _ = send.send(Event::Ended(tid, result));
            })?;
        let (look, wait) = std::sync::mpsc::channel();
        let (shared, send) = (memory.clone(), self.send.clone());
        let listener = thread::Builder::new()
            .name(format!("channel {tid}"))
            .spawn(move || listen(&shared, channel, tid, &send, &wait))?;
        self.tasks.insert(
            tid,
            Task {
                pid,
                memory,
                channel,
                slot,
                waits: false,
                look,
                listener,
                thread,
            },
        );
        Ok(())
    }

    /// What every guest thread does now, to tell a hang from a slow machine.
    pub fn describe(&self) -> String {
        let describe = |(tid, task): (&u32, &Task)| {
            let pending = atomic_status(&task.memory, task.channel).load(Ordering::Acquire) == ChannelStatus::Pending as u32;
            let call = read(&task.memory, task.channel + SYSCALL_OFFSET as u64, 4).map_or(0, |bytes| u32_at(&bytes, 0));
            let does = match (task.waits, pending) {
                (true, _) => format!("waits in the kernel in call {call}"),
                (false, true) => format!("has asked for call {call}"),
                (false, false) => format!("runs after call {call}"),
            };
            format!("thread {tid} of process {} {does}", task.pid)
        };
        self.tasks.iter().map(describe).collect::<Vec<_>>().join(", ")
    }

    /// The kernel keeps the request of thread `tid`.
    pub fn waits(&mut self, tid: u32) {
        if let Some(task) = self.tasks.get_mut(&tid) {
            task.waits = true;
        }
    }

    /// The channel of thread `tid` may have a request for the kernel, or gets
    /// one next. The thread can be gone.
    pub fn look_again(&mut self, tid: u32) {
        if let Some(task) = self.tasks.get_mut(&tid) {
            task.waits = false;
            let _ = task.look.send(());
        }
    }

    /// Put away a thread that has left the guest. Returns its slot, which
    /// nothing can write to any more.
    pub fn ended(&mut self, tid: u32) -> Result<Option<u32>> {
        let task = self
            .tasks
            .remove(&tid)
            .context("an unknown guest thread ended")?;
        task.publish(ChannelStatus::Teardown)?;
        drop(task.look);
        for thread in [task.thread, task.listener] {
            thread
                .join()
                .map_err(|_| anyhow::anyhow!("guest thread {tid} panicked"))?;
        }
        Ok(task.slot)
    }

    /// Process `pid` has ended: make every thread that waits leave the guest.
    pub fn tear_down(&self, pid: u32) -> Result<()> {
        self.tasks
            .values()
            .filter(|task| task.pid == pid)
            .try_for_each(|task| task.publish(ChannelStatus::Teardown))
    }
}

impl Task {
    fn publish(&self, status: ChannelStatus) -> Result<()> {
        atomic_status(&self.memory, self.channel).store(status as u32, Ordering::Release);
        self.memory.atomic_notify(self.channel, u32::MAX)?;
        Ok(())
    }
}

/// Announce every request in `channel`. The guest wakes one waiter when it
/// posts a request, which is this one: the guest itself waits only while a
/// request is pending, and then this waits until the pump says to look again.
fn listen(
    memory: &SharedMemory,
    channel: u64,
    tid: u32,
    events: &Sender<Event>,
    look: &Receiver<()>,
) {
    loop {
        let status = atomic_status(memory, channel).load(Ordering::Acquire);
        if status == ChannelStatus::Teardown as u32 {
            return;
        }
        if status == ChannelStatus::Pending as u32 {
            if events.send(Event::Request(tid)).is_err() || look.recv().is_err() {
                return;
            }
        } else if memory.atomic_wait32(channel, status, None).is_err() {
            return;
        }
    }
}
