//! The guest's threads, as the kernel pump sees them.
//!
//! Each runs on an operating-system thread of its own and has a syscall
//! channel in the guest's memory. The kernel decides everything about them
//! (`runtime_core::thread_create`, `runtime_core::thread_slots`); this only
//! starts and ends them, as `host/src/thread-workers.ts` does for JavaScript.

use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, JoinHandle};

use anyhow::{Context, Result, ensure};
use wasm_posix_shared::ChannelStatus;
use wasm_posix_shared::channel::MIN_CHANNEL_SIZE;
use wasm_posix_shared::process_memory::{
    THREAD_SLOT_CHANNEL_PRIMARY_PAGE, THREAD_SLOT_FORK_SAVE_PAGE,
};
use wasm_posix_shared::thread_slot_contract::LAUNCH_RECORD_BYTES;
use wasmtime::SharedMemory;

use crate::{GUEST_THREAD_STACK, Guest, PAGE_BYTES, Start, atomic_status, u64_at, write};
use std::sync::atomic::Ordering;

/// What a guest thread tells the pump. The number is its thread id.
pub enum Event {
    Request(u32),
    /// It has left the guest, and cannot touch its memory any more.
    Ended(u32, Result<()>),
}

/// A request the kernel keeps until it can be finished.
pub struct Parked {
    pub generation: u64,
    /// The channel's data area, when the answer includes it.
    pub data: Option<Vec<u8>>,
}

struct Task {
    channel: u64,
    /// The kernel's id of its slot. The main thread has none.
    slot: Option<u32>,
    parked: Option<Parked>,
    /// Tells the listener that the request it announced was answered.
    answered: Sender<()>,
    listener: JoinHandle<()>,
    thread: JoinHandle<()>,
}

/// What `kernel_thread_create` says about a new thread.
pub struct Launch {
    pub tid: u32,
    pub slot: u32,
    address: u64,
    length: u64,
    tls: u32,
    tls_length: usize,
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
            length: field(2),
            tls: word(3)?,
            tls_length: field(4) as usize,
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

    /// Clear what the slot's last owner left, as every host has to.
    fn prepare(&self, memory: &SharedMemory) -> Result<()> {
        ensure!(
            self.address + self.length <= memory.data().len() as u64,
            "thread slot has no memory"
        );
        write(memory, self.tls.into(), &vec![0; self.tls_length])?;
        let fork_save = self.address + (THREAD_SLOT_FORK_SAVE_PAGE as usize * PAGE_BYTES) as u64;
        write(memory, fork_save, &vec![0; PAGE_BYTES])?;
        write(memory, self.channel(), &vec![0; MIN_CHANNEL_SIZE])
    }
}

pub struct Tasks {
    guest: Guest,
    events: Receiver<Event>,
    send: Sender<Event>,
    tasks: BTreeMap<u32, Task>,
}

impl Tasks {
    pub fn new(guest: Guest) -> Self {
        let (send, events) = channel();
        Self {
            guest,
            events,
            send,
            tasks: BTreeMap::new(),
        }
    }

    pub fn events(&self) -> &Receiver<Event> {
        &self.events
    }

    pub fn channel(&self, tid: u32) -> Result<u64> {
        Ok(self
            .tasks
            .get(&tid)
            .with_context(|| format!("no guest thread {tid}"))?
            .channel)
    }

    pub fn start_main(&mut self, pid: u32, channel: u64, startup: crate::Startup) -> Result<()> {
        self.start(pid, channel, None, Start::Main(startup))
    }

    /// Start the thread that `clone` asked for.
    pub fn start_thread(&mut self, launch: &Launch) -> Result<()> {
        launch.prepare(&self.guest.memory)?;
        self.start(
            launch.tid,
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

    fn start(&mut self, tid: u32, channel: u64, slot: Option<u32>, start: Start) -> Result<()> {
        let (guest, send) = (self.guest.clone(), self.send.clone());
        let thread = thread::Builder::new()
            .name(format!("guest {tid}"))
            .stack_size(GUEST_THREAD_STACK)
            .spawn(move || {
                let result = guest.run(channel, start);
                let _ = send.send(Event::Ended(tid, result));
            })?;
        let (answered, wait) = std::sync::mpsc::channel();
        let (memory, send) = (self.guest.memory.clone(), self.send.clone());
        let listener = thread::Builder::new()
            .name(format!("channel {tid}"))
            .spawn(move || listen(&memory, channel, tid, &send, &wait))?;
        self.tasks.insert(
            tid,
            Task {
                channel,
                slot,
                parked: None,
                answered,
                listener,
                thread,
            },
        );
        Ok(())
    }

    pub fn park(&mut self, tid: u32, parked: Parked) -> Result<()> {
        self.tasks
            .get_mut(&tid)
            .context("a request without a thread")?
            .parked = Some(parked);
        Ok(())
    }

    /// The request that the kernel has finished now.
    pub fn unpark(&mut self, tid: u32, generation: u64) -> Result<Parked> {
        self.tasks
            .get_mut(&tid)
            .and_then(|task| {
                task.parked
                    .take_if(|parked| parked.generation == generation)
            })
            .context("completion did not match a parked request")
    }

    /// Let the guest see the answer that is in the channel.
    pub fn answer(&self, tid: u32) -> Result<()> {
        let task = self.tasks.get(&tid).context("an answer without a thread")?;
        self.publish(task.channel, ChannelStatus::Complete)?;
        let _ = task.answered.send(());
        Ok(())
    }

    fn publish(&self, channel: u64, status: ChannelStatus) -> Result<()> {
        atomic_status(&self.guest.memory, channel).store(status as u32, Ordering::Release);
        self.guest.memory.atomic_notify(channel, u32::MAX)?;
        Ok(())
    }

    /// Put away a thread that has left the guest. Returns its slot, which
    /// nothing can write to any more.
    pub fn ended(&mut self, tid: u32) -> Result<Option<u32>> {
        let task = self
            .tasks
            .remove(&tid)
            .context("an unknown guest thread ended")?;
        self.publish(task.channel, ChannelStatus::Teardown)?;
        drop(task.answered);
        for thread in [task.thread, task.listener] {
            thread
                .join()
                .map_err(|_| anyhow::anyhow!("guest thread {tid} panicked"))?;
        }
        Ok(task.slot)
    }

    /// The process has ended: make every thread that waits leave the guest.
    pub fn tear_down(&self) -> Result<()> {
        self.tasks
            .values()
            .try_for_each(|task| self.publish(task.channel, ChannelStatus::Teardown))
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }
}

/// Announce every request in `channel`. The guest wakes one waiter when it
/// posts a request, which is this one: the guest itself waits only while a
/// request is pending, and then this waits for the pump's answer.
fn listen(
    memory: &SharedMemory,
    channel: u64,
    tid: u32,
    events: &Sender<Event>,
    answered: &Receiver<()>,
) {
    loop {
        let status = atomic_status(memory, channel).load(Ordering::Acquire);
        if status == ChannelStatus::Teardown as u32 {
            return;
        }
        if status == ChannelStatus::Pending as u32 {
            if events.send(Event::Request(tid)).is_err() || answered.recv().is_err() {
                return;
            }
        } else if memory.atomic_wait32(channel, status, None).is_err() {
            return;
        }
    }
}
